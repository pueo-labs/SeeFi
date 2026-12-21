//! End-to-end integration tests exercising the compiled `seefi` binary across all subcommands.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::env;
use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn seefi_cmd() -> Command {
    Command::new(env!("CARGO_BIN_EXE_seefi"))
}

#[test]
fn cli_help_version_status_doctor_and_self_check() {
    for flag in ["--help", "--version", "status", "doctor", "self-check"] {
        let out = seefi_cmd().arg(flag).output().unwrap();
        assert!(
            out.status.success(),
            "`seefi {flag}` failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn cli_unknown_command_returns_exit_code_2() {
    let out = seefi_cmd().arg("nonexistent-subcommand").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn cli_end_to_end_fixture_summarize_preview_render_and_import() {
    let tmp = env::temp_dir().join(format!("seefi-int-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();

    // 1. generate-fixture canonical
    let gen_out = seefi_cmd()
        .args(["generate-fixture", "canonical", "--out-dir"])
        .arg(&tmp)
        .output()
        .unwrap();
    assert!(gen_out.status.success());
    let meta = tmp.join("seefi_canonical_v1.seefi-meta.json");
    assert!(meta.is_file());

    // 2. summarize
    let sum = seefi_cmd().arg("summarize").arg(&meta).output().unwrap();
    assert!(sum.status.success());
    let sum_text = String::from_utf8_lossy(&sum.stdout);
    assert!(sum_text.contains("SYNTHETIC"));
    assert!(sum_text.contains("dBFS (uncal)"));
    assert!(sum_text.contains("FIXTURE GAP"));

    // 3. preview
    let prev = seefi_cmd().arg("preview").arg(&meta).output().unwrap();
    assert!(prev.status.success());
    assert!(String::from_utf8_lossy(&prev.stdout).contains("GAP"));

    // 4. render PNG + SVG
    let png_out = tmp.join("test-render.png");
    let svg_out = tmp.join("test-render.svg");
    let ren_png = seefi_cmd()
        .arg("render")
        .arg(&meta)
        .args(["--out"])
        .arg(&png_out)
        .args([
            "--width",
            "800",
            "--height",
            "600",
            "--freeze-ms",
            "12000",
            "--mono",
        ])
        .output()
        .unwrap();
    assert!(ren_png.status.success());
    let png_bytes = fs::read(&png_out).unwrap();
    assert_eq!(&png_bytes[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);

    let ren_svg = seefi_cmd()
        .arg("render")
        .arg(&meta)
        .args(["--out"])
        .arg(&svg_out)
        .output()
        .unwrap();
    assert!(ren_svg.status.success());
    assert!(fs::read_to_string(&svg_out).unwrap().starts_with("<svg "));

    // 5. import-hackrf CSV
    let csv_in = tmp.join("sample_hackrf.csv");
    fs::write(
        &csv_in,
        "2026-12-15, 10:00:00.000000, 2400000000, 2405000000, 1000000.00, 20, -85.0, -84.0, -40.0, -82.0, -81.0\n",
    )
    .unwrap();
    let imp = seefi_cmd()
        .arg("import-hackrf")
        .arg(&csv_in)
        .arg("--out-dir")
        .arg(&tmp)
        .args(["--stem", "hrf"])
        .output()
        .unwrap();
    assert!(imp.status.success());
    assert!(tmp.join("hrf.seefi-meta.json").is_file());

    // Recordings from other tools
    let rtl = tmp.join("scan.csv");
    fs::write(
        &rtl,
        "2026-12-21, 10:00:00, 100000000, 100004000, 1000.00, 9, -1, -2, -3, -4, -4\n",
    )
    .unwrap();
    let sig = tmp.join("rec.sigmf-meta");
    fs::write(
        &sig,
        r#"{"global":{"core:datatype":"cu8","core:sample_rate":1000000},"captures":[{"core:sample_start":0,"core:frequency":100000000}]}"#,
    )
    .unwrap();
    fs::write(tmp.join("rec.sigmf-data"), vec![127u8; 8192]).unwrap();
    for (cmd, input) in [("import-rtl-power", &rtl), ("import-sigmf", &sig)] {
        let out = seefi_cmd()
            .arg(cmd)
            .arg(input)
            .arg("--out-dir")
            .arg(&tmp)
            .args(["--stem", cmd])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(tmp.join(format!("{cmd}.seefi-meta.json")).is_file());
    }

    // 6. Animated capture
    let anim = tmp.join("capture.png");
    let cap = seefi_cmd()
        .arg("render-capture")
        .arg(&meta)
        .arg("--out")
        .arg(&anim)
        .args(["--frames", "2", "--width", "640", "--height", "400"])
        .output()
        .unwrap();
    assert!(
        cap.status.success(),
        "{}",
        String::from_utf8_lossy(&cap.stderr)
    );
    assert_eq!(&fs::read(&anim).unwrap()[37..41], b"acTL");

    let _ = fs::remove_dir_all(&tmp);
}

/// The gates are independent processes, so run them together.
#[test]
fn cli_verification_gates_pass() {
    let gates = [
        "verify",
        "verify-live-adapter",
        "csi-verify",
        "verify-csi-stream",
        "rti-verify",
        "localize-verify",
        "holo-verify",
        "radar-verify",
        "track-verify",
        "verify-rti-stream",
        "verify-wifi-scan",
        "verify-bench-tools",
    ];
    let running = gates.map(|gate| {
        let child = seefi_cmd()
            .arg(gate)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        (gate, child)
    });
    for (gate, child) in running {
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "`seefi {gate}` failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn cli_renders_every_3d_mode() {
    let tmp = env::temp_dir().join(format!("seefi-int-3d-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    for mode in [
        "terrain",
        "rti",
        "emitters",
        "fresnel",
        "holography",
        "radar",
    ] {
        let out_3d = tmp.join(format!("test-{mode}.png"));
        let res = seefi_cmd()
            .args(["render-3d", mode, "--out"])
            .arg(&out_3d)
            .args(["--width", "640", "--height", "400"])
            .output()
            .unwrap();
        assert!(
            res.status.success(),
            "`seefi render-3d {mode}` failed: {}",
            String::from_utf8_lossy(&res.stderr)
        );
        let bytes = fs::read(&out_3d).unwrap();
        assert_eq!(&bytes[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
    }

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn cli_localizes_a_walkaround_survey() {
    let tmp = env::temp_dir().join(format!("seefi-int-walk-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    let walk_csv = tmp.join("walk.csv");
    fs::write(
        &walk_csv,
        "x_m,y_m,rssi_dbm\n-2.0,-1.6,-55.0\n0.0,-1.7,-51.0\n2.1,-1.4,-52.0\n-1.8,0.2,-50.0\n0.2,0.4,-45.5\n2.2,0.6,-46.0\n",
    )
    .unwrap();
    let walk_png = tmp.join("walk.png");
    let walk_res = seefi_cmd()
        .arg("walkaround-localize")
        .arg(&walk_csv)
        .arg("--out")
        .arg(&walk_png)
        .output()
        .unwrap();
    assert!(
        walk_res.status.success(),
        "`seefi walkaround-localize` failed: {}",
        String::from_utf8_lossy(&walk_res.stderr)
    );
    let walk_bytes = fs::read(&walk_png).unwrap();
    assert_eq!(&walk_bytes[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);

    let _ = fs::remove_dir_all(&tmp);
}

/// A still link as ESP32-C5 firmware prints it: 16 subcarriers at 200 Hz with receiver noise.
fn still_link_log(frames: u32, mut seed: u32) -> String {
    let mut log = String::from("I (300) csi_recv: boot\n");
    for n in 0..frames {
        let iq: Vec<String> = (0..32)
            .map(|k: i32| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (40 + k % 7 + (seed >> 30) as i32).to_string()
            })
            .collect();
        // Start just before the 32-bit clock wraps.
        let ts = (u32::MAX - 100_000).wrapping_add(n * 5_000);
        log.push_str(&format!(
            "CSI_DATA,{n},AA:BB:CC:DD:EE:FF,-44,11,-96,2,18,36,{ts},47,1,32,0,\"[{}]\"\n",
            iq.join(",")
        ));
    }
    log
}

#[test]
fn cli_records_freezes_and_scores_csi_without_keeping_macs_or_overclaiming() {
    let tmp = env::temp_dir().join(format!("seefi-int-csi-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    let ok = |out: Output| {
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let record = |name: &str, label: &str, seed: u32| {
        let log = tmp.join(format!("{name}.csv"));
        fs::write(&log, still_link_log(600, seed)).unwrap();
        seefi_cmd()
            .args(["live-csi", "--session-id", name, "--label", label])
            .args(["--max-seconds", "60", "--source-file"])
            .arg(&log)
            .arg("--record-out")
            .arg(tmp.join(format!("{name}.seefi-csi")))
            .output()
            .unwrap()
    };
    let receipt = ok(record("day1", "quiet-empty", 1));
    assert!(receipt.contains("\"source\": \"REPLAY\""), "{receipt}");
    assert!(
        receipt.contains("\"effective_rate_hz\": 200.00"),
        "{receipt}"
    );
    assert!(receipt.contains("\"clock_resets\": 0"), "{receipt}");
    // Evidence is never overwritten, and labels are checked.
    assert!(!record("day1", "quiet-empty", 1).status.success());
    assert!(!record("other", "empty-room", 1).status.success());
    ok(record("day2", "quiet-empty", 2));
    let bytes = fs::read(tmp.join("day1.seefi-csi")).unwrap();
    assert!(!bytes.windows(8).any(|w| w == b"AA:BB:CC"));

    let frozen = tmp.join("day1.seefi-freeze");
    let freeze = |path: &Path| {
        seefi_cmd()
            .args(["csi-freeze", "--primary", "b4-cusum-glrt", "--out"])
            .arg(path)
            .arg(tmp.join("day1.seefi-csi"))
            .output()
            .unwrap()
    };
    ok(freeze(&frozen));
    assert!(!freeze(&frozen).status.success());

    let qualify = |session: &str| {
        let manifest = tmp.join("holdout.csv");
        fs::write(&manifest, format!("file,onset_ms\n{session}.seefi-csi,\n")).unwrap();
        seefi_cmd()
            .arg("csi-qualify")
            .arg("--frozen")
            .arg(&frozen)
            .arg("--manifest")
            .arg(&manifest)
            .output()
            .unwrap()
    };
    let report = ok(qualify("day2"));
    assert_eq!(report.matches("REHEARSAL ONLY").count(), 4, "{report}");
    assert!(report.contains("false alarms   0 in"), "{report}");
    assert!(!qualify("day1").status.success(), "leakage must be refused");

    let _ = fs::remove_dir_all(&tmp);
}
