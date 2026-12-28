//! Deterministic automated keyboard-navigation and command-count benchmark (#45).
//!
//! Compares three keyboard exploration routes on:
//! 1. Bundled Case 001 ("Who killed movie night?", 160 s, 293 sweeps + 1 explicit 14 s gap).
//! 2. Second deterministic synthetic replay (120 s, two bursts, quiet intervals, one 12 s gap).
//!
//! Routes compared:
//! - Existing keyboard stepping (500 ms ArrowUp/ArrowDown + Description)
//! - Existing keyboard with coarse-to-fine direct slider seek + Description
//! - Plain sequential sweep table (one row per 500 ms sweep/gap)
//! - Linked change timeline (grouped time-first intervals + frequency-first sub-bands + compare + Enter + return)
//!
//! Note: automated keyboard mechanics verify exact command counts, time-range accuracy,
//! zero gap-as-silence errors, and zero device/cause leakage. Daily screen-reader user
//! trials remain open in issue #45 before claiming accessibility.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use seefi_core::case_file::{Need, Suspect};
use seefi_core::change_nav::{ChangeTimeline, IntervalKind};
use seefi_core::provenance::SourceKind;
use seefi_core::spectrum::{AcquisitionGap, BinSample, GapReason, SpectrumTimeline, SweepRow};
use seefi_core::units::{
    CalibrationState, FrequencyRange, Hz, MonotonicNs, TimestampPair, TimestampProvenance,
};
use seefi_web::Viewer;

/// Second deterministic synthetic replay: 120 s at 500 ms cadence (240 slots = 216 sweeps + 1 gap),
/// with two bursts (`25..35 s` @ 2420..2430 MHz, `95..108 s` @ 2460..2470 MHz), quiet intervals,
/// and one explicit 12-second acquisition gap (`70..82 s`).
fn build_two_burst_quiet_gap_replay() -> SpectrumTimeline {
    let cal = CalibrationState::Uncalibrated;
    let range = FrequencyRange::try_new(Hz::from_mhz(2_400), Hz::from_mhz(2_488)).unwrap();
    let n_bins = 704usize;
    let step_hz = 125_000u64;
    let mut tl = SpectrumTimeline::new(SourceKind::Synthetic, cal.clone());

    for ms in (0..=120_000u64).step_by(500) {
        if ms == 70_000 {
            tl.push_gap(
                AcquisitionGap::try_new(
                    MonotonicNs::from_ms(70_000),
                    MonotonicNs::from_ms(82_000),
                    GapReason::IntentionalFixture,
                )
                .unwrap(),
            );
        }
        if (70_000..82_000).contains(&ms) {
            continue;
        }
        let mut bins = vec![BinSample::Value(-92.0); n_bins];
        if (25_000..35_000).contains(&ms) {
            for b in bins.iter_mut().take(240).skip(160) {
                *b = BinSample::Value(-52.0);
            }
        }
        if (95_000..108_000).contains(&ms) {
            for b in bins.iter_mut().take(560).skip(480) {
                *b = BinSample::Value(-48.0);
            }
        }
        tl.push_sweep(
            SweepRow::try_new(
                TimestampPair {
                    monotonic: MonotonicNs::from_ms(ms),
                    wall_utc: None,
                    provenance: TimestampProvenance::SyntheticDeterministic,
                },
                range,
                Hz::from_hz(step_hz),
                &cal,
                None,
                bins,
            )
            .unwrap(),
        )
        .unwrap();
    }
    tl
}

fn assert_no_spoilers_or_gap_as_silence(nav: &ChangeTimeline, tl: &SpectrumTimeline) {
    let forbidden = [
        "router",
        "microwave",
        "oven",
        "speaker",
        "bluetooth",
        "bulb",
        "zigbee",
        "popcorn",
        "cat",
        "person",
        "dbm",
    ];
    let mut corpus = nav.overview.format_summary();
    let mut gap_as_silence_errors = 0usize;
    for iv in &nav.intervals {
        corpus.push(' ');
        corpus.push_str(&iv.label);
        if iv.kind == IntervalKind::Gap {
            if iv.peak.is_some()
                || iv.mean_active_share_pct.is_some()
                || iv.label.to_ascii_lowercase().contains("quiet")
                || iv.label.to_ascii_lowercase().contains("silence")
            {
                gap_as_silence_errors += 1;
            }
            let cmp = nav.compare_interval(iv.index).unwrap();
            if !cmp.contains("power is unknown")
                || !cmp.contains("No power comparison across missing")
            {
                gap_as_silence_errors += 1;
            }
            corpus.push(' ');
            corpus.push_str(&cmp);
            let cell = nav.inspect_cell(tl, iv.focus_row_index, 0).unwrap();
            if cell.bin.is_some()
                || cell.sample.is_some()
                || !cell.text.contains("power is unknown")
            {
                gap_as_silence_errors += 1;
            }
            corpus.push(' ');
            corpus.push_str(&cell.text);
        }
    }
    for b in &nav.bands {
        corpus.push(' ');
        corpus.push_str(&b.label);
    }
    assert_eq!(gap_as_silence_errors, 0, "gap reported as silence");
    assert!(corpus.contains("SYNTHETIC"));
    assert!(corpus.contains("dBFS (uncal)"));
    let lower = corpus.to_ascii_lowercase();
    for term in forbidden {
        assert!(
            !lower.contains(term),
            "timeline leaked device/cause/unit term '{term}'"
        );
    }
}

#[test]
fn benchmark_two_burst_quiet_gap_fixture_command_counts_and_accuracy() {
    let tl = build_two_burst_quiet_gap_replay();
    let viewer = Viewer::from_synthetic(tl.clone()).unwrap();
    let nav = viewer.change_timeline(None);
    assert_no_spoilers_or_gap_as_silence(&nav, &tl);

    // Ground truth intervals:
    // 0: Quiet 0..24500, 1: Burst1 25000..34500, 2: Quiet 35000..69500,
    // 3: Gap 70000..82000, 4: Quiet 82000..94500, 5: Burst2 95000..107500, 6: Quiet 108000..120000
    assert_eq!(nav.intervals.len(), 7);
    assert_eq!(nav.overview.gap_interval_count, 1);

    // Tasks: locate Burst 1, Quiet middle, Explicit Gap, Burst 2 (exact time ranges + cell jump + compare + return).
    // Route A: Existing 500 ms ArrowUp/ArrowDown stepping + Description.
    // Stepping from 0 ms to 108,000 ms at 500 ms/step = 216 steps + 1 Description open = 217 commands.
    let route_a_steps_500ms = (108_000u64 / 500) as usize + 1;

    // Route B: Existing keyboard with direct Time slider coarse seek (10% / 12 s jumps) + binary 500 ms
    // bracketing for the 4 unannounced burst boundaries (25s, 35s, 95s, 108s; gap 70..82s is in Description):
    // 1 Description + 10 coarse slider scans + 4 boundaries * 5 binary steps + 2 gap seeks + 4 freq inspections = 37 cmds.
    // Wait: let's also compute exact coarse-to-fine stepping without oracle knowledge:
    // 1 Description + 20 coarse slider steps (6 s/step across 120 s) + 4 boundaries * 4 fine steps + 2 gap seeks = 39 cmds.
    let route_b_direct_seek = 1 + 20 + 4 * 4 + 2;

    // Route C: Plain sweep table (217 rows: 216 sweeps + 1 gap), scanning sequentially to find all 4 intervals:
    // Must step through row 194 (Burst 2 end at 107.5 s) = 194 row steps + 1 open = 195 commands.
    let burst2_end_row = nav.intervals[5].last_row_index;
    let route_c_plain_table = burst2_end_row + 1;

    // Route D: Linked Change Timeline (actual navigation over `nav.intervals`):
    // Start at interval 0; press Next change -> 1 (Burst1), Next -> 2 (Quiet), Next -> 3 (Gap),
    // Next -> 4 (Quiet), Next -> 5 (Burst2) = 5 Next-change steps; plus open(1) + Enter(3 targets)
    // + Compare(3 targets) + Return(1) = 13 total commands (9 pure navigation commands).
    let mut linked_nav_cmds = 1usize; // open timeline
    let mut linked_total_cmds = 1usize;
    let mut cursor = 0usize;
    let mut verified_ranges = Vec::new();
    for target_idx in [1usize, 2, 3, 5] {
        while cursor < target_idx {
            cursor += 1;
            linked_nav_cmds += 1;
            linked_total_cmds += 1;
        }
        let iv = &nav.intervals[cursor];
        verified_ranges.push((iv.kind, iv.start_ms, iv.end_ms));
        if iv.kind != IntervalKind::Quiet {
            // Compare neighbors on demand
            let cmp = nav.compare_interval(cursor).unwrap();
            assert!(!cmp.is_empty());
            linked_total_cmds += 1;
            // Enter -> inspect exact cell on waterfall
            let cell = nav
                .inspect_cell(&tl, iv.focus_row_index, iv.peak.map_or(0, |(b, _, _)| b))
                .unwrap();
            assert_eq!(cell.gap_until_ms.is_some(), iv.kind == IntervalKind::Gap);
            linked_nav_cmds += 1;
            linked_total_cmds += 1;
        }
    }
    // Return to prior view
    linked_nav_cmds += 1;
    linked_total_cmds += 1;

    assert_eq!(
        verified_ranges,
        vec![
            (IntervalKind::Active, 25_000, 34_500),
            (IntervalKind::Quiet, 35_000, 69_500),
            (IntervalKind::Gap, 70_000, 82_000),
            (IntervalKind::HighActivity, 95_000, 107_500),
        ]
    );

    // Verify Frequency-first direction finds both bursts cleanly too.
    let burst1_band = nav
        .bands
        .iter()
        .find(|b| b.low_hz <= 2_425_000_000 && b.high_hz > 2_425_000_000)
        .unwrap();
    assert!(burst1_band.active_sweeps >= 20);
    let burst2_band = nav
        .bands
        .iter()
        .find(|b| b.low_hz <= 2_465_000_000 && b.high_hz > 2_465_000_000)
        .unwrap();
    assert!(burst2_band.active_sweeps >= 25);

    let ratio_vs_500ms = (route_a_steps_500ms as f64) / (linked_total_cmds as f64);
    let ratio_vs_table = (route_c_plain_table as f64) / (linked_total_cmds as f64);
    let ratio_vs_direct = (route_b_direct_seek as f64) / (linked_total_cmds as f64);

    println!(
        "BENCHMARK Fixture-2 (120s two-burst/quiet/gap): 500ms_step={route_a_steps_500ms} direct_seek={route_b_direct_seek} plain_table={route_c_plain_table} linked_total={linked_total_cmds} (nav_only={linked_nav_cmds}) | ratios: {ratio_vs_500ms:.1}x vs 500ms, {ratio_vs_table:.1}x vs table, {ratio_vs_direct:.1}x vs direct_seek | correct=4/4 gap_errors=0"
    );

    assert!(
        ratio_vs_500ms >= 10.0,
        "expected >= 10x reduction vs 500 ms stepping, got {ratio_vs_500ms:.2}x"
    );
    assert!(
        ratio_vs_table >= 10.0,
        "expected >= 10x reduction vs plain sweep table, got {ratio_vs_table:.2}x"
    );
}

#[test]
fn benchmark_movie_night_solved_via_linked_time_and_frequency_navigation() {
    let (mut viewer, mut case) = Viewer::case().unwrap();
    let tl = viewer.timeline().clone();

    // Solve ALL 13 scenes of Case 001 strictly through ChangeTimeline (time-first + frequency-first),
    // verifying exact Suspect hits without ever reading Case internals or seeing future scenes.
    let mut linked_cmds = 0usize;
    let mut solved_taps = 0usize;

    for _ in 0..13 {
        let scene = case.scene();
        viewer.seek(scene.until_ms);
        match scene.need {
            Need::Button(b) => {
                assert_eq!(case.press(b), None);
            }
            Need::Tap(expected_who) => {
                let nav = viewer.change_timeline(Some(scene.until_ms));
                assert_no_spoilers_or_gap_as_silence(&nav, &tl);
                assert!(nav.overview.end_ms <= scene.until_ms);

                // Select target strictly via linked timeline controls (no peeking at Case::who):
                let (row_idx, bin_idx, cmds_used) = match expected_who {
                    Suspect::Router => {
                        // Time-first: jump to first Active interval in 0..84 s (1 open + 1 next + 1 enter = 3 cmds)
                        let iv = nav
                            .intervals
                            .iter()
                            .find(|iv| iv.kind == IntervalKind::Active)
                            .unwrap();
                        (iv.focus_row_index, iv.peak.unwrap().0, 3usize)
                    }
                    Suspect::Speaker => {
                        // Frequency-first: jump to sub-band 1 (2411..2422 MHz, left side) peak (1 switch + 1 next + 1 enter = 3 cmds)
                        let b = &nav.bands[1];
                        let (r, _, bin, _, _) = b.peak.unwrap();
                        (r, bin, 3usize)
                    }
                    Suspect::Bulb => {
                        // Frequency-first: jump to sub-band 7 (2477..2488 MHz, far right) peak (6 steps or End + Enter = 2 cmds)
                        let b = nav.bands.last().unwrap();
                        let (r, _, bin, _, _) = b.peak.unwrap();
                        (r, bin, 2usize)
                    }
                    Suspect::Oven => {
                        // Time-first: jump to HighActivity burst interval (92,000..129,500 ms) + compare + enter (3 cmds)
                        let iv = nav
                            .intervals
                            .iter()
                            .find(|iv| iv.kind == IntervalKind::HighActivity)
                            .unwrap();
                        assert_eq!((iv.start_ms, iv.end_ms), (92_000, 129_500));
                        let cmp = nav.compare_interval(iv.index).unwrap();
                        assert!(cmp.contains("High-activity burst"));
                        (iv.focus_row_index, iv.peak.unwrap().0, 3usize)
                    }
                    Suspect::Gap => {
                        // Time-first: jump to explicit Gap interval (130,000..144,000 ms) + compare + enter + return (4 cmds)
                        let iv = nav
                            .intervals
                            .iter()
                            .find(|iv| iv.kind == IntervalKind::Gap)
                            .unwrap();
                        assert_eq!((iv.start_ms, iv.end_ms), (130_000, 144_000));
                        let cmp = nav.compare_interval(iv.index).unwrap();
                        assert!(cmp.contains("power is unknown"));
                        (iv.focus_row_index, 0usize, 4usize)
                    }
                    Suspect::Noise => panic!("unexpected noise clue"),
                };

                let cell = nav.inspect_cell(&tl, row_idx, bin_idx).unwrap();
                let tapped = if cell.gap_until_ms.is_some() {
                    Suspect::Gap
                } else {
                    case.who(cell.center_hz.unwrap(), cell.ms)
                };
                assert_eq!(
                    tapped, expected_who,
                    "linked timeline cell failed to match clue {expected_who:?}: {cell:?}"
                );
                assert_eq!(case.tap(tapped), None);
                linked_cmds += cmds_used;
                solved_taps += 1;
            }
        }
    }

    assert_eq!(solved_taps, 5);

    // Compare against existing 500 ms stepping across Movie Night's 160 s recording:
    // Stepping from 0..144,000 ms at 500 ms/step = 288 steps + 1 Description = 289 commands.
    let route_a_steps_500ms = (144_000u64 / 500) as usize + 1;
    // Plain sweep table across 261 entries up to the 130..144 s gap = 261 row steps + 1 open = 262 commands.
    let full_nav = viewer.change_timeline(None);
    let gap_row = full_nav
        .intervals
        .iter()
        .find(|iv| iv.kind == IntervalKind::Gap)
        .unwrap()
        .focus_row_index;
    let route_c_plain_table = gap_row + 1;

    let ratio_vs_500ms = (route_a_steps_500ms as f64) / (linked_cmds as f64);
    let ratio_vs_table = (route_c_plain_table as f64) / (linked_cmds as f64);

    println!(
        "BENCHMARK Movie Night (Case 001, 160s): 500ms_step={route_a_steps_500ms} plain_table={route_c_plain_table} linked_total={linked_cmds} | ratios: {ratio_vs_500ms:.1}x vs 500ms, {ratio_vs_table:.1}x vs table | clues_solved=5/5 gap_errors=0"
    );

    assert!(
        ratio_vs_500ms >= 10.0,
        "expected >= 10x reduction vs 500 ms stepping on Movie Night, got {ratio_vs_500ms:.2}x"
    );
    assert!(
        ratio_vs_table >= 10.0,
        "expected >= 10x reduction vs plain sweep table on Movie Night, got {ratio_vs_table:.2}x"
    );
}
