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

#[test]
fn cli_verifies_release_manifest_legacy_and_refuses_unlinked_strict_pq() {
    use seefi_core::release_manifest::{
        MLDSA87_PUBLIC_KEY_BYTES, MLDSA87_SIGNATURE_BYTES, RELEASE_MANIFEST_SCHEMA,
        RELEASE_SIGNING_PURPOSE, TRUST_ROOTS_SCHEMA,
    };
    use seefi_core::sha256::{bytes_to_hex, sha256_hex};
    use seefi_core::sha512::{sha384_hex, sha512_hex};

    let tmp = env::temp_dir().join(format!("seefi-release-manifest-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    let archive_path = tmp.join("seefi-linux-x86_64.tar.gz");
    let archive_bytes = b"synthetic-seefi-cli-release-archive";
    fs::write(&archive_path, archive_bytes).unwrap();

    let roots_path = tmp.join("trust-roots.json");
    let roots_json = format!(
        r#"{{"schema":"{TRUST_ROOTS_SCHEMA}","policy_version":1,"keys":[{{"key_id":"root-pq-1","purpose":"{RELEASE_SIGNING_PURPOSE}","algorithm":"ml-dsa-87","state":"active","public_key_hex":"{}"}}]}}"#,
        bytes_to_hex(&vec![0x11u8; MLDSA87_PUBLIC_KEY_BYTES])
    );
    fs::write(&roots_path, roots_json).unwrap();

    // 1. Unsigned legacy manifest: refused in strict mode, passes with honest label in --legacy mode.
    let legacy_manifest = tmp.join("legacy.json");
    let legacy_json = format!(
        r#"{{"schema":"{RELEASE_MANIFEST_SCHEMA}","package_name":"seefi","version":"0.15.2","target":"linux-x86_64","archive_name":"seefi-linux-x86_64.tar.gz","archive_bytes":{},"source_repo":"pueo-labs/SeeFi","source_commit":"{}","signing_policy":"legacy-sha256-attestation","created_utc":"2026-12-28T00:00:00Z","expires_utc":"2027-06-28T00:00:00Z","digests":{{"sha256":"{}"}}}}"#,
        archive_bytes.len(),
        "a".repeat(40),
        sha256_hex(archive_bytes)
    );
    fs::write(&legacy_manifest, legacy_json).unwrap();

    let strict_unsigned = seefi_cmd()
        .args(["verify-release-manifest"])
        .arg(&legacy_manifest)
        .args(["--archive"])
        .arg(&archive_path)
        .args(["--trust-roots"])
        .arg(&roots_path)
        .args(["--target", "linux-x86_64", "--min-version", "0.15.1"])
        .output()
        .unwrap();
    assert!(!strict_unsigned.status.success());

    let legacy_out = seefi_cmd()
        .args(["verify-release-manifest"])
        .arg(&legacy_manifest)
        .args(["--archive"])
        .arg(&archive_path)
        .args(["--trust-roots"])
        .arg(&roots_path)
        .args([
            "--target",
            "linux-x86_64",
            "--min-version",
            "0.15.1",
            "--legacy",
        ])
        .output()
        .unwrap();
    assert!(
        legacy_out.status.success(),
        "{}",
        String::from_utf8_lossy(&legacy_out.stderr)
    );
    let legacy_ok = String::from_utf8_lossy(&legacy_out.stdout);
    assert!(
        legacy_ok.contains("trust=legacy-digest-only-unauthenticated"),
        "{legacy_ok}"
    );

    // 2. Valid ML-DSA-87 envelope + SHA-384/512 digests: fails closed honestly on unlinked PQ backend.
    let pq_manifest = tmp.join("pq.json");
    let pq_json = format!(
        r#"{{"schema":"{RELEASE_MANIFEST_SCHEMA}","package_name":"seefi","version":"0.15.2","target":"linux-x86_64","archive_name":"seefi-linux-x86_64.tar.gz","archive_bytes":{},"source_repo":"pueo-labs/SeeFi","source_commit":"{}","signing_policy":"cnsa-2.0-pq-v1","created_utc":"2026-12-28T00:00:00Z","expires_utc":"2027-06-28T00:00:00Z","digests":{{"sha256":"{}","sha384":"{}","sha512":"{}"}},"signatures":[{{"key_id":"root-pq-1","algorithm":"ml-dsa-87","sig_hex":"{}"}}]}}"#,
        archive_bytes.len(),
        "a".repeat(40),
        sha256_hex(archive_bytes),
        sha384_hex(archive_bytes),
        sha512_hex(archive_bytes),
        bytes_to_hex(&vec![0x5Au8; MLDSA87_SIGNATURE_BYTES])
    );
    fs::write(&pq_manifest, pq_json).unwrap();

    let strict_pq = seefi_cmd()
        .args(["verify-release-manifest"])
        .arg(&pq_manifest)
        .args(["--archive"])
        .arg(&archive_path)
        .args(["--trust-roots"])
        .arg(&roots_path)
        .args(["--target", "linux-x86_64", "--min-version", "0.15.1"])
        .output()
        .unwrap();
    assert!(!strict_pq.status.success());
    let stderr = String::from_utf8_lossy(&strict_pq.stderr);
    assert!(stderr.contains("CryptoBackendUnavailable"), "{stderr}");

    // 3. Anti-rollback refuses 0.15.2 when --min-version is 0.15.3 even in --legacy mode.
    let rollback = seefi_cmd()
        .args(["verify-release-manifest"])
        .arg(&legacy_manifest)
        .args(["--archive"])
        .arg(&archive_path)
        .args(["--trust-roots"])
        .arg(&roots_path)
        .args(["--min-version", "0.15.3", "--legacy"])
        .output()
        .unwrap();
    assert!(!rollback.status.success());
    let rb_err = String::from_utf8_lossy(&rollback.stderr);
    assert!(rb_err.contains("VersionRollback"), "{rb_err}");

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn cli_verifies_sealed_motion_queue_plan_offline() {
    let plan_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/sealed-motion-queue.json");
    let out = seefi_cmd()
        .arg("verify-sealed-queue")
        .arg(&plan_path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("issue=#23"), "{stdout}");
    assert!(stdout.contains("ready=0/4"), "{stdout}");
    assert!(stdout.contains("decision=NO-GO"), "{stdout}");
    assert!(stdout.contains("unseen_opened=false"), "{stdout}");
    assert!(stdout.contains("brescia_retained=true"), "{stdout}");

    // Tampered plan that disables Brescia retention must fail closed.
    let tmp = env::temp_dir().join(format!("seefi-sealed-queue-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    let bad_plan = tmp.join("bad-queue.json");
    let raw = fs::read_to_string(&plan_path).unwrap();
    let tampered = raw.replace(
        "\"brescia_rule_retained\": true",
        "\"brescia_rule_retained\": false",
    );
    fs::write(&bad_plan, tampered).unwrap();

    let bad_out = seefi_cmd()
        .arg("verify-sealed-queue")
        .arg(&bad_plan)
        .output()
        .unwrap();
    assert!(!bad_out.status.success());
    let stderr = String::from_utf8_lossy(&bad_out.stderr);
    assert!(stderr.contains("brescia_rule_retained=true"), "{stderr}");

    // Full 8-gate offline synthetic rehearsal via --rehearsal (never opens unseen data).
    let reh = seefi_cmd()
        .arg("verify-sealed-queue")
        .arg(&plan_path)
        .arg("--rehearsal")
        .output()
        .unwrap();
    assert!(
        reh.status.success(),
        "{}",
        String::from_utf8_lossy(&reh.stderr)
    );
    let reh_out = String::from_utf8_lossy(&reh.stdout);
    assert!(reh_out.contains("8/8 gates passed"), "{reh_out}");
    assert!(reh_out.contains("SYNTHETIC REHEARSAL"), "{reh_out}");
    assert!(reh_out.contains("Delta (motion-empty):"), "{reh_out}");
    assert!(
        reh_out.contains("A quiet result (no change detected) never means the room is empty."),
        "{reh_out}"
    );

    // End-to-end score-sealed-queue CLI on synthetic cleared plan + batch manifest + negative controls.
    use seefi_core::sealed_queue::SealedMotionQueuePlan;
    use seefi_core::sealed_queue_batch::{build_batch_manifest_json, synth_rehearsal_npz};
    use seefi_core::sha256::sha256_hex;

    let cleared_raw = raw
        .replace("pending_author_confirmation", "cleared_cc_by_4_0")
        .replace("blocked_on_data_terms", "ready");
    let cleared_plan_path = tmp.join("cleared-plan.json");
    fs::write(&cleared_plan_path, &cleared_raw).unwrap();
    let cleared_plan = SealedMotionQueuePlan::parse_json(&cleared_raw).unwrap();

    let data_dir = tmp.join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let empty_bytes = synth_rehearsal_npz(600, 16, false, 50_000, 0x7101);
    let motion_bytes = synth_rehearsal_npz(600, 16, true, 50_000, 0x7102);
    let design_bytes = synth_rehearsal_npz(600, 16, true, 50_000, 0x7103);
    fs::write(data_dir.join("empty.npz"), &empty_bytes).unwrap();
    fs::write(data_dir.join("motion.npz"), &motion_bytes).unwrap();
    fs::write(data_dir.join("leaked.npz"), &design_bytes).unwrap();

    let h_empty = sha256_hex(&empty_bytes);
    let h_motion = sha256_hex(&motion_bytes);
    let h_design = sha256_hex(&design_bytes);

    let batch_path = tmp.join("batch.json");
    fs::write(
        &batch_path,
        build_batch_manifest_json(
            &cleared_plan.plan_sha256,
            "espectre-corpus",
            &[&h_design],
            &[
                ("empty.npz", &h_empty, "empty"),
                ("motion.npz", &h_motion, "motion"),
            ],
        ),
    )
    .unwrap();
    let receipt_path = tmp.join("receipt.json");
    let score_ok = seefi_cmd()
        .arg("score-sealed-queue")
        .arg(&cleared_plan_path)
        .args(["--manifest"])
        .arg(&batch_path)
        .args(["--data-dir"])
        .arg(&data_dir)
        .args(["--out"])
        .arg(&receipt_path)
        .args(["--json", "--rehearsal"])
        .output()
        .unwrap();
    assert!(
        score_ok.status.success(),
        "{}",
        String::from_utf8_lossy(&score_ok.stderr)
    );
    let score_json = String::from_utf8_lossy(&score_ok.stdout);
    assert!(score_json.contains("\"verdict\":\"PASS\""), "{score_json}");
    assert!(
        score_json.contains("\"separated_above_zero\":true"),
        "{score_json}"
    );
    assert!(receipt_path.exists());

    // Refuses overwriting existing receipt file.
    let overwrite = seefi_cmd()
        .arg("score-sealed-queue")
        .arg(&cleared_plan_path)
        .args(["--manifest"])
        .arg(&batch_path)
        .args(["--data-dir"])
        .arg(&data_dir)
        .args(["--out"])
        .arg(&receipt_path)
        .arg("--rehearsal")
        .output()
        .unwrap();
    assert!(!overwrite.status.success());

    // Negative control: leaked design-recording SHA-256 fails closed via CLI.
    let leak_batch = tmp.join("leak-batch.json");
    fs::write(
        &leak_batch,
        build_batch_manifest_json(
            &cleared_plan.plan_sha256,
            "espectre-corpus",
            &[&h_design],
            &[
                ("empty.npz", &h_empty, "empty"),
                ("leaked.npz", &h_design, "motion"),
            ],
        ),
    )
    .unwrap();
    let leak_out = seefi_cmd()
        .arg("score-sealed-queue")
        .arg(&cleared_plan_path)
        .args(["--manifest"])
        .arg(&leak_batch)
        .args(["--data-dir"])
        .arg(&data_dir)
        .arg("--rehearsal")
        .output()
        .unwrap();
    assert!(!leak_out.status.success());
    assert!(
        String::from_utf8_lossy(&leak_out.stderr).contains("design-data leakage"),
        "{}",
        String::from_utf8_lossy(&leak_out.stderr)
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn cli_verify_nexmon_pcap_runs_synthetic_rehearsal_and_negative_controls() {
    let plan_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/sealed-motion-queue.json");
    let out = seefi_cmd()
        .arg("verify-nexmon-pcap")
        .arg(&plan_path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("SYNTHETIC REHEARSAL"), "{stdout}");
    assert!(stdout.contains("b7-motion-share"), "{stdout}");
    assert!(stdout.contains("b1-espectre-mvs"), "{stdout}");
    assert!(stdout.contains("b4-cusum-glrt"), "{stdout}");
    assert!(
        stdout.contains("A quiet result (no change detected) never means the room is empty."),
        "{stdout}"
    );
}

#[test]
fn cli_runs_readability_study_parity_and_scores_offline_json() {
    let parity = seefi_cmd().arg("readability-study").output().unwrap();
    assert!(
        parity.status.success(),
        "{}",
        String::from_utf8_lossy(&parity.stderr)
    );
    let stdout = String::from_utf8_lossy(&parity.stdout);
    assert!(
        stdout.contains("PASS: canonical modality parity verified"),
        "{stdout}"
    );
    assert!(stdout.contains("human_trial_completed=false"), "{stdout}");
    assert!(stdout.contains("mono_800x600"), "{stdout}");

    let tmp = env::temp_dir().join(format!("seefi-readability-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    let json_path = tmp.join("study.json");
    fs::write(
        &json_path,
        r#"{"schema":"seefi.readability-study.v1","fixture_id":"seefi_canonical_v1","participants":[]}"#,
    )
    .unwrap();

    let scored = seefi_cmd()
        .args(["readability-study", "--score"])
        .arg(&json_path)
        .output()
        .unwrap();
    assert!(
        scored.status.success(),
        "{}",
        String::from_utf8_lossy(&scored.stderr)
    );
    let score_out = String::from_utf8_lossy(&scored.stdout);
    assert!(score_out.contains("decision=not_yet_run"), "{score_out}");
    assert!(
        score_out.contains("proves_live_sensor=false"),
        "{score_out}"
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn cli_render_opt_in_flash_margin_reports_duration_honestly_and_rejects_bad_threshold() {
    let tmp = env::temp_dir().join(format!("seefi-flash-margin-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();

    let generated = seefi_cmd()
        .args(["generate-fixture", "canonical", "--out-dir"])
        .arg(&tmp)
        .output()
        .unwrap();
    assert!(
        generated.status.success(),
        "{}",
        String::from_utf8_lossy(&generated.stderr)
    );

    let meta = tmp.join("seefi_canonical_v1.seefi-meta.json");
    let plain_png = tmp.join("plain.png");
    let quiet_margin_png = tmp.join("quiet_margin.png");
    let active_margin_png = tmp.join("active_margin.png");

    let plain = seefi_cmd()
        .arg("render")
        .arg(&meta)
        .args(["--out"])
        .arg(&plain_png)
        .args(["--width", "640", "--height", "420"])
        .output()
        .unwrap();
    assert!(
        plain.status.success(),
        "{}",
        String::from_utf8_lossy(&plain.stderr)
    );
    let plain_out = String::from_utf8_lossy(&plain.stdout);
    assert!(!plain_out.contains("flash-margin:"), "{plain_out}");

    // Negative control: threshold above every signal in canonical fixture emits 0 events and identical PNG.
    let quiet = seefi_cmd()
        .arg("render")
        .arg(&meta)
        .args(["--out"])
        .arg(&quiet_margin_png)
        .args([
            "--width",
            "640",
            "--height",
            "420",
            "--flash-margin-db",
            "-10",
        ])
        .output()
        .unwrap();
    assert!(
        quiet.status.success(),
        "{}",
        String::from_utf8_lossy(&quiet.stderr)
    );
    let quiet_out = String::from_utf8_lossy(&quiet.stdout);
    assert!(quiet_out.contains("flash-margin:"), "{quiet_out}");
    assert!(quiet_out.contains("events=0"), "{quiet_out}");
    assert_eq!(
        fs::read(&plain_png).unwrap(),
        fs::read(&quiet_margin_png).unwrap(),
        "0-event flash margin must leave rendered PNG byte-for-byte identical"
    );

    // Active threshold locates events with explicit row-span duration honesty.
    let active = seefi_cmd()
        .arg("render")
        .arg(&meta)
        .args(["--out"])
        .arg(&active_margin_png)
        .args([
            "--width",
            "640",
            "--height",
            "420",
            "--flash-margin-db",
            "-55",
        ])
        .output()
        .unwrap();
    assert!(
        active.status.success(),
        "{}",
        String::from_utf8_lossy(&active.stderr)
    );
    let active_out = String::from_utf8_lossy(&active.stdout);
    assert!(active_out.contains("flash-margin:"), "{active_out}");
    assert!(active_out.contains("row_span="), "{active_out}");
    assert!(active_out.contains("dBFS (uncal)"), "{active_out}");

    // Negative control: non-finite threshold fails closed.
    let bad = seefi_cmd()
        .arg("render")
        .arg(&meta)
        .args(["--out"])
        .arg(&quiet_margin_png)
        .args(["--flash-margin-db", "NaN"])
        .output()
        .unwrap();
    assert!(!bad.status.success(), "NaN threshold must fail closed");

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn cli_ask_changes_and_verify_change_query_localize_movie_night_and_replay_fixtures() {
    // 1. Full built-in #45 verification suite + planted negative controls.
    let ver = seefi_cmd().arg("verify-change-query").output().unwrap();
    assert!(
        ver.status.success(),
        "verify-change-query failed: {}",
        String::from_utf8_lossy(&ver.stderr)
    );
    let ver_out = String::from_utf8_lossy(&ver.stdout);
    assert!(ver_out.contains("8/8 gates passed (PASS)"), "{ver_out}");

    // 2. Scene-capped Case 001 query must never leak future scenes or device names.
    let capped = seefi_cmd()
        .args(["ask-changes", "--case-001", "--until-ms", "84000"])
        .output()
        .unwrap();
    assert!(
        capped.status.success(),
        "{}",
        String::from_utf8_lossy(&capped.stderr)
    );
    let capped_out = String::from_utf8_lossy(&capped.stdout);
    assert!(capped_out.contains("SYNTHETIC"));
    assert!(capped_out.contains("dBFS (uncal)"));
    assert!(capped_out.contains("0.0 to 84.0 s"));
    assert!(!capped_out.to_ascii_lowercase().contains("microwave"));
    assert!(!capped_out.to_ascii_lowercase().contains("router"));

    // 3. Full Case 001 JSON output exposes localized changes and the explicit 130..144 s gap.
    let full_json = seefi_cmd()
        .args(["ask-changes", "--case-001", "--json"])
        .output()
        .unwrap();
    assert!(
        full_json.status.success(),
        "{}",
        String::from_utf8_lossy(&full_json.stderr)
    );
    let json_text = String::from_utf8_lossy(&full_json.stdout);
    assert!(json_text.contains("\"status\":\"changes_detected\""));
    assert!(json_text.contains("\"at_ms\":92000"));
    assert!(json_text.contains("\"kind\":\"explicit_gap\",\"start_ms\":130000,\"end_ms\":144000"));

    // 4. Replay file input via --replay <META_JSON> on generated canonical fixture.
    let tmp = env::temp_dir().join(format!("seefi-change-query-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    let gen_out = seefi_cmd()
        .args(["generate-fixture", "canonical", "--out-dir"])
        .arg(&tmp)
        .output()
        .unwrap();
    assert!(gen_out.status.success());
    let meta = tmp.join("seefi_canonical_v1.seefi-meta.json");
    let replay_out = seefi_cmd()
        .args(["ask-changes", "--replay"])
        .arg(&meta)
        .output()
        .unwrap();
    assert!(
        replay_out.status.success(),
        "{}",
        String::from_utf8_lossy(&replay_out.stderr)
    );
    let replay_text = String::from_utf8_lossy(&replay_out.stdout);
    assert!(replay_text.contains("SYNTHETIC"));
    assert!(replay_text.contains("Explicit gap"));

    // 5. Negative control: invalid --delta-db fails closed.
    let bad_delta = seefi_cmd()
        .args(["ask-changes", "--case-001", "--delta-db", "-5"])
        .output()
        .unwrap();
    assert!(!bad_delta.status.success());

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn cli_rti_verify_reports_synthetic_single_reading_cfar_and_empty_room_stress() {
    let out = seefi_cmd().arg("rti-verify").output().unwrap();
    assert!(
        out.status.success(),
        "`seefi rti-verify` failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("PASS: RTI through-wall solver verified"));
    assert!(stdout.contains("source=SYNTHETIC"));
    assert!(stdout.contains("null_false_alarms=0"));
    assert!(stdout.contains("cfar_z="));
    assert!(stdout.contains("single_reading_recall_uwb="));
    assert!(stdout.contains("empty_stress="));
}
