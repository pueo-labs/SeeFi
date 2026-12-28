//! Exercise the browser state transitions on the native test runner. The JS
//! smoke test additionally checks the packaged Wasm memory boundary.

use super::*;

fn text() -> String {
    PAGE.with_borrow(|p| p.text.clone())
}

fn input(bytes: &[u8]) {
    assert!(!seefi_input(bytes.len()).is_null());
    PAGE.with_borrow_mut(|p| p.input.copy_from_slice(bytes));
}

fn file(name: &str, body: &str) {
    input(format!("{name}{body}").as_bytes());
    assert_eq!(seefi_add_file(name.len()), 1);
}

fn ok(result: u32) {
    assert_eq!(result, 1, "{}", text());
}

#[test]
fn navigation_preserves_zoom_and_skips_a_gap_without_a_power_value() {
    ok(seefi_case_start());
    ok(seefi_describe());
    assert!(text().contains("SYNTHETIC"));
    assert_eq!(seefi_start_ms(), 0.0);
    assert_eq!(seefi_end_ms(), 160000.0);
    assert_eq!(seefi_case_until_ms(), 84000.0);
    seefi_seek(30000.0);
    seefi_zoom(0.5, 0.5);
    seefi_pan(0.1);
    seefi_cursor(400.0, 800);
    let view = || PAGE.with_borrow(|p| p.viewer.as_ref().map(|v| (v.view, v.cursor_hz)));
    let before = view();
    ok(seefi_case_cell(3, 1, 0));
    assert_ne!(view(), before);
    assert_eq!(seefi_case_return(), 30000.0);
    assert_eq!(view(), before);
    seefi_reset();
    seefi_orbit(1.0, 1.0, 1.0);
    ok(seefi_draw(1, 800, 600, 0));
    assert!(!seefi_image().is_null());
    assert_eq!(seefi_case_tap(-1.0, -1.0, 800, 600), 0);
    assert_eq!(seefi_case_press(0), 2);
    assert_eq!(seefi_case_cell(3, 500, 1), 2);
    for _ in 0..3 {
        assert_eq!(seefi_case_press(0), 2);
        assert_eq!(seefi_case_give_up(), 2);
    }
    assert_eq!(seefi_case_press(0), 2);
    assert_eq!(seefi_case_press(0), 1);
    assert_eq!(seefi_case_press(1), 2);
    ok(seefi_case_rows());
    assert_eq!(seefi_text_len(), text().len());
    assert!(!seefi_text().is_null());
    let i = text()
        .lines()
        .position(|s| s.contains("Gap from"))
        .unwrap_or(usize::MAX);
    assert_eq!(i, 260);
    ok(seefi_case_cell(i as u32, 0, 0));
    assert!(text().contains("Power is unknown"));
    assert_eq!(seefi_case_cell(i as u32, 0, 1), 2);
    assert_eq!(seefi_case_return(), -1.0);
}

#[test]
fn linked_change_timeline_exports_round_trip_and_preserve_gaps() {
    ok(seefi_example());
    ok(seefi_nav_timeline_json());
    assert!(text().contains("\"intervals\":["));
    assert!(text().contains("\"bands\":["));
    assert!(text().contains("\"gap_intervals\":1"));
    assert!(seefi_nav_find_interval(10_500.0) >= 0);

    ok(seefi_case_start());
    ok(seefi_nav_timeline_json());
    // Scene 0 stops at 84,000 ms so the later 130..144 s gap must not leak.
    assert!(text().contains("\"gap_intervals\":0"));
    assert!(!text().to_ascii_lowercase().contains("microwave"));
    seefi_seek(30_000.0);
    let idx = seefi_nav_find_interval(30_000.0);
    assert!(idx >= 0);
    ok(seefi_nav_compare(idx as u32));
    assert!(text().contains("SYNTHETIC"));
    assert!(text().contains("dBFS (uncal)"));
    ok(seefi_nav_jump(2, 0, 0));
    assert_eq!(seefi_nav_return(), 30_000.0);
    assert_eq!(seefi_nav_return(), -1.0);
}

#[test]
fn opening_a_file_only_replaces_the_case_on_success() {
    ok(seefi_case_start());
    input(b"a");
    assert_eq!(seefi_add_file(2), 0);
    file("broken.csv", "bad");
    assert_eq!(seefi_open(), 0);
    ok(seefi_case_rows());
    let line = |n| {
        format!(
            "2026-01-01, 12:00:0{n}, 100000000, 100500000, 100000.00, 20, -30, -31, -32, -33, -34\n"
        )
    };
    file("fixture.csv", &(line(0) + &line(5)));
    ok(seefi_open());
    assert!(text().contains("REPLAY"));
    assert_eq!(seefi_case_rows(), 0);
    assert_eq!(seefi_case_press(0), 0);
    assert_eq!(seefi_case_until_ms(), 0.0);
    ok(seefi_draw(0, 800, 600, 1));
    ok(seefi_reference_digest());
    assert!(text().starts_with("a24a9399b71f2513"));
}

#[test]
fn home_clues_and_spectrum_clues_keep_independent_clocks() {
    ok(seefi_case_start());
    seefi_seek(48000.0);
    ok(seefi_home_open_case());
    assert!(seefi_home_end_ms() > seefi_home_start_ms());
    assert_eq!(seefi_home_case_press(0), 2);
    seefi_home_seek(seefi_home_case_at_ms());
    assert_eq!(seefi_home_case_tap(-1.0, -1.0, 800, 600), 0);
    assert_eq!(seefi_home_case_give_up(), 2);
    ok(seefi_home_events_json());
    assert!(text().contains("Front Window"));
    seefi_home_set_transparent(1);
    ok(seefi_home_draw(800, 600, 0));
    ok(seefi_case_cell(1, 0, 0));
    assert_eq!(seefi_case_return(), 48000.0);
    ok(seefi_home_open_preset(1));
    assert_eq!(seefi_home_case_press(0), 0);
    assert_eq!(seefi_home_case_at_ms(), 0.0);
}

#[test]
fn synthetic_map_edits_round_trip_and_reject_invalid_selections() {
    ok(seefi_home_open_preset(0));
    assert_eq!(seefi_home_set_dims(f32::NAN, 6.0), 0);
    ok(seefi_home_set_dims(8.0, 6.0));
    ok(seefi_home_toggle_coverage(1));
    ok(seefi_home_draw(800, 600, 1));
    assert_eq!(seefi_home_hit_node_px(-1.0, -1.0, 800, 600), -1);
    assert_eq!(seefi_home_remove_selected_node(), 0);
    ok(seefi_home_add_node_px(400.0, 300.0, 800, 600));
    let id = seefi_home_hit_node_px(400.0, 300.0, 800, 600);
    assert!(id >= 0);
    seefi_home_move_node_px(id as u32, 340.0, 310.0, 800, 600);
    assert_eq!(seefi_home_hit_node_px(340.0, 310.0, 800, 600), id);
    ok(seefi_home_remove_selected_node());
    ok(seefi_home_add_wall_px(250.0, 220.0, 500.0, 220.0, 800, 600));
    ok(seefi_home_undo_wall());
    input(b"Reading room");
    ok(seefi_home_add_zone_px(
        260.0, 240.0, 420.0, 380.0, 800, 600, 0,
    ));
    ok(seefi_home_export_json());
    assert!(text().contains("Reading room"));
    ok(seefi_home_undo_zone());
    input(b"Table|0.2|0.2|1.2|1.2|0");
    ok(seefi_home_add_zone());
    ok(seefi_home_dims_json());
    let dims = text();
    ok(seefi_home_calibrate_scale_px(
        200.0, 300.0, 400.0, 300.0, 5.0, 800, 600,
    ));
    ok(seefi_home_dims_json());
    assert_ne!(text(), dims);
    ok(seefi_home_export_json());
    let json = text();
    ok(seefi_home_open_preset(2));
    file("room.json", &json);
    ok(seefi_home_open_files());
    ok(seefi_home_export_json());
    assert!(text().contains("Table"));
    assert!(!text().contains("Reading room"));
}

#[test]
fn studio_replay_replaces_events_and_exports_only_simulated_paths() {
    ok(seefi_home_open_busy_evening());
    ok(seefi_home_toggle_links(0));
    ok(seefi_home_draw(800, 600, 0));
    ok(seefi_home_toggle_links(1));
    ok(seefi_home_set_dims(2.0, 2.0));
    ok(seefi_home_auto_ring(4));
    ok(seefi_home_suggest_node());
    assert!(text().contains("coverage"));
    ok(seefi_home_hover_info(400.0, 300.0, 800, 600));
    assert!(text().contains("m · "));
    ok(seefi_home_open_busy_evening());
    ok(seefi_home_load_sample_walkby());
    ok(seefi_home_zone_summary_json());
    assert!(text().contains("visits"));
    input(b"800,600;240,260;400,300;540,340");
    ok(seefi_home_simulate_walkby(1.3, 1));
    ok(seefi_home_export_sim_csv());
    let single = text();
    assert!(single.contains("ts_ms,tx_id,rx_id,rssi_dbm"));
    input(b"800,600\n1.5,0.0,1;240,260;400,300;540,340\n0.9,2.0,0;560,260;400,320;260,340");
    ok(seefi_home_simulate_multi_walkby());
    assert!(text().contains("2 path"));
    ok(seefi_home_export_sim_csv());
    assert_ne!(single, text());
}
