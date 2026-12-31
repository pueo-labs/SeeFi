//! `seefi`: zero-dependency local-first CLI for SeeFi.

#![forbid(unsafe_code)]

mod bench_cmds;
mod change_query_cmd;
mod queue_cmd;
mod readability_cmd;
mod release_cmd;
mod repo_check;

use std::env;
use std::fs;
use std::io::{self, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::thread;
use std::time::Duration;

use seefi_core::CORE_SCHEMA_VERSION;
use seefi_core::csi::{AbstainReason, MotionVerdict};
use seefi_core::csi_eval::{evaluate_cross_day_suite, format_eval_table, render_csi_eval_svg};
use seefi_core::csi_fixture::generate_synthetic_csi_bank;
use seefi_core::csi_frame::{format_wifi6_csi_row, parse_esp_csi_csv};
use seefi_core::error::printable;
use seefi_core::fixture::{generate_canonical_v1, generate_faults_v1};
use seefi_core::hackrf_sweep::{HackRfSweepImportConfig, import_hackrf_sweep_csv};
use seefi_core::holography::{SPEED_OF_LIGHT_MPS, verify_holography_suite};
use seefi_core::live_csi::{
    CsiStreamLimits, format_csi_bench_receipt_json, ingest_esp_csi_stream, stream_esp_csi,
};
use seefi_core::live_hackrf::{HackRfSweepArgs, LiveSessionOptions, LiveSweepSession};
use seefi_core::localize::{
    DfBearingObservation, run_canonical_localization, solve_bearing_triangulation_2d,
    solve_tdoa_hyperbolic_2d,
};
use seefi_core::palette::PaletteKind;
use seefi_core::provenance::{DetectorMode, GainConfig, SourceKind};
use seefi_core::radar::{CafDisplayStage, RadarFixtureKind, verify_passive_radar_gates};
use seefi_core::render::{
    RenderConfig, ScaleBounds, render_ascii_preview, render_instrument,
    render_instrument_with_flash_margin, render_trace_svg,
};
use seefi_core::replay::{read_paired_replay, write_paired_replay};
use seefi_core::rti::{
    RtiRoomGeometry, RtiSolver, canonical_rti_scatterers, verify_single_reading_cfar_suite,
};
use seefi_core::rti_ingest::{
    MIN_ONLINE_LINK_FRACTION, generate_mock_rti_mesh_lines, ingest_rti_mesh_stream,
};
use seefi_core::rtl_power::import_rtl_power_csv;
use seefi_core::scene_fresnel::{Fresnel3DConfig, render_canonical_fresnel_3d};
use seefi_core::scene_holography::{Holography3DConfig, render_canonical_holography_3d};
use seefi_core::scene_localize::{Localize3DConfig, render_canonical_emitters_3d};
use seefi_core::scene_radar::{Radar3DConfig, render_canonical_radar_3d};
use seefi_core::scene_rti::{Rti3DConfig, render_canonical_rti_3d, render_rti_3d};
use seefi_core::scene_terrain::{Terrain3DConfig, TerrainViewMode, render_terrain_3d};
use seefi_core::sha256::sha256_hex;
use seefi_core::sigmf::{SigmfConfig, import_sigmf};
use seefi_core::spectrum::{
    AcquisitionGap, AppendOutcome, BinSample, GapReason, SpectrumTimeline, SweepRow, TimelineEntry,
};
use seefi_core::summary::WindowSummary;
use seefi_core::tracker::verify_tracker_suite;
use seefi_core::units::{
    CalibrationState, FrequencyRange, Hz, MonotonicNs, TimestampPair, TimestampProvenance,
};
use seefi_core::wifi_scan::{
    WifiBand, parse_walkaround_csv, render_walkaround_floorplan, scan_live_os_wifi,
    solve_walkaround_rss_correlated_2d, verify_wifi_scan_suite, wifi_scan_program,
    wifi_snapshots_to_timeline,
};

fn print_help() {
    println!(
        "seefi {} (pure-Rust 2D + 3D RF physics & Wi-Fi sensing CLI — zero external crates)",
        env!("CARGO_PKG_VERSION")
    );
    println!();
    println!("USAGE:");
    println!("  seefi <COMMAND> [ARGS]");
    println!();
    println!("COMMANDS:");
    println!("  status                                  Print provenance and qualification status");
    println!(
        "  doctor                                  Check local OS, PATH tools, and qualification state"
    );
    println!("  self-check                              Run built-in epistemic invariant checks");
    println!(
        "  repo-check [ROOT]                       Verify docs, math fences, CI, and 0 external crates"
    );
    println!(
        "  verify-release-manifest <MANIFEST> --archive <FILE> --trust-roots <ROOTS> [--target T] [--min-version V] [--legacy]"
    );
    println!(
        "                                          Verify offline release manifest digests, policy, and PQ envelope"
    );
    println!("  verify-sealed-queue [PLAN_JSON] [--rehearsal]");
    println!(
        "                                          Verify unseen motion queue plan and optional 8-gate rehearsal (#23)"
    );
    println!(
        "  score-sealed-queue <PLAN_JSON> --manifest <BATCH_JSON> --data-dir <DIR> [--json] [--out <RECEIPT>]"
    );
    println!(
        "                                          Score checksum-pinned unseen .npz batch with split-leakage guard (#23)"
    );
    println!(
        "  verify-nexmon-pcap [PLAN_JSON]          Verify Nexmon .pcap reader & Brescia Section 5 rehearsal (#7)"
    );
    println!(
        "  readability-study [--score <JSON>]      Verify canonical modality parity or score #3 viewer study"
    );
    println!("  ask-changes [--case-001 | --replay <META_JSON>] [--until-ms <MS>] [--json]");
    println!(
        "                                          Localize waterfall changes in time and frequency (#45)"
    );
    println!(
        "  verify-change-query                     Verify #45 change localization and planted negative controls"
    );
    println!("  generate-fixture <canonical|faults> --out-dir <DIR>");
    println!(
        "                                          Write paired .seefi-meta.json + .seefi-bin fixture"
    );
    println!("  import-hackrf <CSV> --out-dir <DIR> --stem <NAME>");
    println!(
        "                                          Import vendor hackrf_sweep CSV into paired replay"
    );
    println!("  import-rtl-power <CSV> --out-dir <DIR> --stem <NAME>");
    println!(
        "                                          Import an RTL-SDR rtl_power scan into paired replay"
    );
    println!(
        "  import-sigmf <FILE.sigmf-meta> --out-dir <DIR> --stem <NAME> [--fft N] [--sweeps N]"
    );
    println!(
        "                                          Turn a SigMF recording into power sweeps (raw samples are not kept)"
    );
    println!(
        "  summarize <META_JSON>                   Verify SHA-256 and print Swiss-grid summary"
    );
    println!(
        "  preview <META_JSON>                     Print compact ASCII waterfall with explicit gaps"
    );
    println!("  render <META_JSON> --out <PNG|SVG> [--mono] [--rms] [--auto-scale]");
    println!(
        "         [--width W] [--height H] [--freeze-ms MS] [--cursor-mhz MHZ] [--zoom-mhz LO:HI] [--flash-margin-db DB]"
    );
    println!(
        "                                          Render bit-exact headless instrument still"
    );
    println!(
        "  render-3d <terrain|rti|emitters|fresnel|holography|radar> --out <FILE.png> [--meta <META_JSON>]"
    );
    println!(
        "            [--yaw DEG] [--pitch DEG] [--time-s SEC] [--focus-m R] [--fixture rotor|pendulum|dual|null]"
    );
    println!(
        "            [--stage pre-eca|post-eca|post-clean] [--auto-scale] [--calibrated] [--no-contours] [--width W] [--height H] [--mono]"
    );
    println!("                                          Render pure-Rust 3D visualization still");
    println!(
        "  rti-verify                              Verify multi-node through-wall RTI inverse solver"
    );
    println!(
        "  localize-verify                         Verify 3D FTM + 5-el UCA MUSIC + DF LOB + Hyperbolic TDOA"
    );
    println!(
        "  holo-verify                             Verify 6-gate 3D Wi-Fi holography / ASM / TDBP suite"
    );
    println!(
        "  radar-verify                            Verify 6-gate passive bistatic radar / ECA / CLEAN / STFT"
    );
    println!(
        "  track-verify                            Verify 5-gate Kalman / Student-t / Hungarian / RF-SLAM suite"
    );
    println!("  verify [--out-dir <DIR>]                Run full Gate G1 offline acceptance suite");
    println!("  live-hackrf --low-mhz <M> --high-mhz <M> [--bin-hz <W>] [--lna <DB>] [--vga <DB>]");
    println!("              [--max-sweeps <N>] [--record-out <DIR>] [--bin-path <PATH>]");
    println!(
        "                                          Run foreground receive-only hackrf_sweep session"
    );
    println!(
        "  verify-live-adapter                     Verify subprocess adapter, disconnect & stall gaps"
    );
    println!(
        "  csi-verify [--out-dir <DIR>]            Run Track 2 Gate G4 cross-day CSI baseline suite"
    );
    println!(
        "  import-esp-csi <CSV>                    Parse ESP-CSI CSV (scrubbing MACs at boundary)"
    );
    println!(
        "  live-csi [--source-file <PATH|-> | --espectre <URL>] [--max-frames <N>] [--channel <CH>]"
    );
    println!(
        "           [--receipt-out <JSON>]       Stream ESP-CSI or ESPectre V8 (MAC/device_id scrubbed)"
    );
    println!("  watch-motion [--source-file <PATH|-> | --espectre <URL>] [--max-seconds <N>]");
    println!("                                          Live b7-motion-share watch (experimental)");
    println!("  home-test seal --recording <F> --labels <CSV> --out <SEAL> --consent-all-present");
    println!("  home-test score <SEAL> --recording <F> --labels <CSV> --out <RECEIPT>");
    println!(
        "  home-test verify-seal <SEAL> --recording <F> --labels <CSV> | check-receipt <RECEIPT>"
    );
    println!(
        "  verify-csi-stream                       Verify streaming ESP-CSI ingestion & MAC scrubbing"
    );
    println!(
        "  home-wifi [--synthetic] [--watch] [--interval-s <N>] [--iterations <N>] [--json] [--out <PNG>]"
    );
    println!(
        "                                          Plain-English Wi-Fi channel check (beacons only)"
    );
    println!("  wifi-map [<SURVEY_CSV> | --demo] [--room <JSON>] [--out <PNG>] [--json]");
    println!(
        "                                          Room-by-room Wi-Fi dead-zone floorplan mapper"
    );
    println!(
        "  room-demo [--preset ranch-home|apartment|lab-room] --mesh-out <CSV> --room-out <JSON>"
    );
    println!("                                          Export synthetic Front Window RTI demo");
    println!(
        "  room-replay <MESH_CSV> [--room <JSON>] [--out <PNG>] [--at-s <SEC>] [--apng <FILE>] [--json]"
    );
    println!(
        "                                          Replay RTI mesh log as a zone activity timeline"
    );
    println!(
        "  verify-home                             Verify Home Map, Case 002, home-wifi, ESPectre & home-test"
    );
    println!(
        "  live-rti --source-file <PATH|-> [--room <JSON>] [--cal-samples <N>] [--max-packets <N>] [--render-out <PNG>]"
    );
    println!(
        "                                          Stream multi-node ESP32 RTI mesh (masked GP solver)"
    );
    println!(
        "  verify-rti-stream                       Verify live RTI mesh stream & 25% link-drop masking"
    );
    println!("  scan-wifi [--band 2.4|5|6|all] [--show-ssids] [--render-out <PNG>]");
    println!(
        "                                          Zero-hardware live OS Wi-Fi scan (MAC-scrubbed)"
    );
    println!(
        "  verify-wifi-scan                        Verify 3-OS Wi-Fi parsers & walk-around AP solver"
    );
    println!("  walkaround-localize <CSV> [--out <PNG>] [--path-loss-n N] [--d-corr-m M]");
    println!(
        "                                          Localize emitter from x_m,y_m,rssi_dbm CSV (Gudmundson CRLB)"
    );
    println!();
    println!("BENCH QUALIFICATION (owned hardware; see docs/bench-*.md):");
    println!("  live-csi ... --record-out <FILE.seefi-csi> --label <LABEL> [--max-seconds <N>]");
    println!("                                          Also record an amplitude-only CSI session");
    println!("  plan-layout [--room <JSON>] [--compare <JSON>] [--noise-db <DB>] [--suggest]");
    println!("                                          Predict what a sensor layout can see");
    println!("  watch-motion --source-file <PATH|-> [--max-seconds <N>]");
    println!(
        "                                          Report motion on a CSI link, no calibration (experimental)"
    );
    println!("  csi-freeze --primary <DETECTOR> --out <FILE.seefi-freeze> <QUIET_SESSION>...");
    println!(
        "                                          Freeze the four detectors on Day-1 sessions"
    );
    println!("  csi-qualify --frozen <FILE> --manifest <CSV> [--report-out <TXT>]");
    println!(
        "                                          Score blind holdout sessions (file,onset_ms)"
    );
    println!("  hackrf-cw <META_JSON> --cw-mhz <F>      Check frequency against a known CW source");
    println!("  hackrf-linearity <STEPS_CSV> --cw-mhz <F>");
    println!(
        "                                          Fit level against input_db,meta_json steps"
    );
    println!("  hackrf-disconnect <META_JSON>           Confirm an unplug was recorded as a gap");
    println!(
        "  rti-soak --source-file <PATH|-> [--room <JSON>] [--cycle-hz <F>] [--cal-samples <N>]"
    );
    println!("                                          Audit a still-room mesh log");
    println!(
        "  rti-accuracy --source-file <PATH|-> --truth <CSV> [--room <JSON>] [--cal-samples <N>]"
    );
    println!("  rti-accuracy --simulate-noise-db <DB>");
    println!("                                          Audit position error and ring coverage");
    println!("  array-phase --source-file <PATH|-> [--recal-min <MIN>]");
    println!(
        "                                          Audit channel phase drift (unix_ms,phase0,...)"
    );
    println!("  kraken-fix <LOG_CSV>... [--freq-hz <HZ>] [--sigma-deg <DEG>]");
    println!("                                          Triangulate KrakenSDR bearing logs");
    println!("  render-capture <META_JSON> --out <PNG> [--from-ms N] [--to-ms N] [--frames N]");
    println!("                 [--hold-ms N] [--cursor-mhz F] [--width W] [--height H]");
    println!("                                          Render a short animated PNG of a replay");
    println!(
        "  case [--out <PNG>]                      Who killed movie night? A mystery on 2.4 GHz"
    );
    println!("  field-rti <DATASET_DIR> [--metric rss|first-path] [--average <N>]");
    println!("  field-people <DATASET_DIR> [--metric rss|first-path] [--average <N>]");
    println!("                 [--readings <N>] [--only <NAME_START>]");
    println!("  field-csi <DATASET_DIR>");
    println!(
        "                                          Test on published recordings of real people"
    );
    println!("  field-ranging <DATASET_DIR> [--folder <NAME>] [--offset-m <M>] [--files]");
    println!("                                          Test Bluetooth ranging on published tones");
    println!("  verify-bench-tools                      Rehearse these tools on synthetic input");
    println!();
    println!("  --help | --version                      Show help or version");
}

fn print_status() {
    println!("SeeFi CLI");
    println!("  version:            {}", env!("CARGO_PKG_VERSION"));
    println!("  schema:             {CORE_SCHEMA_VERSION}");
    println!("  external_crates:    0 (seefi-core + seefi-cli)");
    println!("  python_required:    no (zero Python)");
    println!(
        "  track1_spectrum:    ready (synthetic fixtures, paired replay, hackrf_sweep CSV/live, PNG/SVG)"
    );
    println!(
        "  spatial_3d_modes:   ready (Modes 2-7: Terrain, RTI, FTM+MUSIC, Fresnel EM, Holography, Passive Radar)"
    );
    println!(
        "  desktop_ui:         ready (seefi-ui 7-mode clickable workstation, winit + softbuffer)"
    );
    println!(
        "  live_wifi_scan:     ready (zero-hardware 3-OS Wi-Fi scanner & walk-around AP localizer)"
    );
    println!(
        "  live_rti_mesh:      ready (streaming ESP32 RTI CSV/NDJSON ingestor + masked A_OO GP solver)"
    );
    println!(
        "  live_sdr_adapter:   ready (receive-only hackrf_sweep pipe; Windows HackRF Pro r1.2 smoke-tested)"
    );
    println!(
        "  csi_offline_gate:   ready (Gate G4: 4 frozen non-ML baselines, Garwood/Clopper-Pearson CI)"
    );
    println!(
        "  bench_tools:        ready (CSI record/freeze/qualify, HackRF CW/linearity, RTI soak/accuracy, array phase, KrakenSDR fix)"
    );
    println!(
        "  hardware_bench:     Gate G3 CW-calibrated & ESP32 CSI/RTI physical lab qualification open"
    );
}

fn print_doctor() {
    let has_tool = |name: &str| -> bool {
        Command::new(name)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok()
    };
    let has_hackrf_sweep = Command::new("hackrf_sweep")
        .arg("-h")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok();
    let has_seefi_ui = has_tool("seefi-ui");
    let wifi_tool_name = if cfg!(target_os = "windows") {
        "netsh"
    } else if cfg!(target_os = "macos") {
        "system_profiler"
    } else {
        "nmcli"
    };
    let has_wifi_tool = Command::new(wifi_scan_program())
        .arg(if cfg!(target_os = "windows") {
            "/?"
        } else {
            "--help"
        })
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok();

    println!("SEEFI ENVIRONMENT DOCTOR");
    println!("================================================================");
    println!(
        "  os / arch           {} / {}",
        env::consts::OS,
        env::consts::ARCH
    );
    println!(
        "  seefi version       {} (schema {CORE_SCHEMA_VERSION})",
        env!("CARGO_PKG_VERSION")
    );
    println!("  core_external_deps  0 (pure Rust std)");
    println!("  python_required     no (zero Python)");
    println!(
        "  seefi-ui on PATH    {}",
        if has_seefi_ui {
            "found"
        } else {
            "not on PATH (optional desktop viewer)"
        }
    );
    println!(
        "  os wifi scanner     {} ({})",
        wifi_tool_name,
        if has_wifi_tool {
            "ready (`seefi scan-wifi`, $0 extra hardware)"
        } else {
            "not found on PATH"
        }
    );
    println!(
        "  hackrf_sweep PATH   {}",
        if has_hackrf_sweep {
            "found (receive-only live ready)"
        } else {
            "not found (use --bin-path <PATH> or offline/Wi-Fi modes)"
        }
    );
    println!(
        "  live_hw_qualified   partial (HackRF Pro r1.2 smoke verified; CW & ESP32 lab benches open)"
    );
    println!("================================================================");
}

fn run_self_check() -> Result<(), String> {
    let range = FrequencyRange::try_new(Hz::from_mhz(2_400), Hz::from_mhz(2_420))
        .map_err(|e| format!("range validation failed: {e}"))?;
    let cal = CalibrationState::Uncalibrated;
    let mut timeline = SpectrumTimeline::new(SourceKind::Synthetic, cal.clone());

    let bins = vec![
        BinSample::try_value(-85.0).map_err(|e| e.to_string())?,
        BinSample::try_value(-40.0).map_err(|e| e.to_string())?,
        BinSample::Missing,
        BinSample::try_value(-84.5).map_err(|e| e.to_string())?,
    ];
    let row = SweepRow::try_new(
        TimestampPair {
            monotonic: MonotonicNs::from_ms(100),
            wall_utc: None,
            provenance: TimestampProvenance::SyntheticDeterministic,
        },
        range,
        Hz::from_mhz(5),
        &cal,
        None,
        bins.clone(),
    )
    .map_err(|e| format!("sweep construction failed: {e}"))?;

    if timeline
        .push_sweep(row)
        .map_err(|e| format!("timeline append failed: {e}"))?
        != AppendOutcome::Appended
    {
        return Err("expected initial sweep to append cleanly".to_owned());
    }

    let gap = AcquisitionGap::try_new(
        MonotonicNs::from_ms(100),
        MonotonicNs::from_ms(250),
        GapReason::IntentionalFixture,
    )
    .map_err(|e| format!("gap construction failed: {e}"))?;
    timeline.push_gap(gap);

    let peak = DetectorMode::PositivePeak.reduce(&bins);
    if peak != BinSample::Value(-40.0) {
        return Err("positive-peak reduction invariant failed".to_owned());
    }

    let verdict = MotionVerdict::Abstain(AbstainReason::InsufficientPacketRate);
    if !verdict.is_unavailable() {
        return Err("tri-state abstention invariant failed".to_owned());
    }

    println!(
        "PASS: epistemic invariants verified (source={}, unit={}, entries={}, gap={}ms, verdict={})",
        timeline.source().badge(),
        timeline.calibration().power_unit().display_label(),
        timeline.entries().len(),
        gap.duration_ns() / 1_000_000,
        verdict.display_label(),
    );
    Ok(())
}

fn cmd_generate_fixture(args: &[String]) -> Result<(), String> {
    let kind = args
        .first()
        .map(String::as_str)
        .ok_or_else(|| "missing fixture name: expected 'canonical' or 'faults'".to_owned())?;
    let out_dir = parse_flag_value(&args[1..], "--out-dir")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));

    let (stem, tl) = match kind {
        "canonical" => {
            let (_, tl) = generate_canonical_v1().map_err(|e| e.to_string())?;
            ("seefi_canonical_v1", tl)
        }
        "faults" => {
            let (_, tl) = generate_faults_v1().map_err(|e| e.to_string())?;
            ("seefi_faults_v1", tl)
        }
        other => {
            return Err(format!(
                "unknown fixture '{other}' (expected 'canonical' or 'faults')"
            ));
        }
    };

    let paths = write_paired_replay(&out_dir, stem, &tl).map_err(|e| e.to_string())?;
    println!("wrote {}", paths.meta_path.display());
    println!(
        "wrote {} (sha256={})",
        paths.bin_path.display(),
        paths.data_sha256
    );
    Ok(())
}

fn cmd_import_hackrf(args: &[String]) -> Result<(), String> {
    let csv_path = args
        .first()
        .map(PathBuf::from)
        .ok_or_else(|| "missing input CSV path".to_owned())?;
    let out_dir = parse_flag_value(&args[1..], "--out-dir")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let stem = parse_flag_value(&args[1..], "--stem").unwrap_or("hackrf_import");

    let text = fs::read_to_string(&csv_path)
        .map_err(|e| format!("failed to read {}: {e}", csv_path.display()))?;
    let (tl, stats) = import_hackrf_sweep_csv(&text, HackRfSweepImportConfig::default())
        .map_err(|e| e.to_string())?;
    let paths = write_paired_replay(&out_dir, stem, &tl).map_err(|e| e.to_string())?;

    println!(
        "imported {} sweeps ({} csv rows, {} skipped, {} stall gaps) -> {} (sha256={})",
        stats.sweeps_assembled,
        stats.csv_records_parsed,
        stats.malformed_lines_skipped,
        stats.stall_gaps_inserted,
        paths.meta_path.display(),
        paths.data_sha256
    );
    Ok(())
}

/// The input path, output folder and output name shared by the recording importers.
fn import_args<'a>(
    args: &'a [String],
    stem: &'a str,
) -> Result<(PathBuf, PathBuf, &'a str), String> {
    let input = args.first().ok_or("missing input path")?;
    let out = parse_flag_value(&args[1..], "--out-dir").unwrap_or(".");
    let stem = parse_flag_value(&args[1..], "--stem").unwrap_or(stem);
    Ok((PathBuf::from(input), PathBuf::from(out), stem))
}

fn cmd_import_rtl_power(args: &[String]) -> Result<(), String> {
    let (csv, out_dir, stem) = import_args(args, "rtl_power_import")?;
    let text =
        fs::read_to_string(&csv).map_err(|e| format!("failed to read {}: {e}", csv.display()))?;
    let (tl, s) = import_rtl_power_csv(&text).map_err(|e| e.to_string())?;
    let paths = write_paired_replay(&out_dir, stem, &tl).map_err(|e| e.to_string())?;
    println!(
        "imported {} sweeps ({} rows, {} skipped, {} gaps) -> {} (sha256={})",
        s.sweeps,
        s.rows,
        s.skipped_lines,
        s.gaps,
        paths.meta_path.display(),
        paths.data_sha256
    );
    println!("levels are relative: rtl_power prints 'dBm' without a calibration");
    Ok(())
}

fn cmd_import_sigmf(args: &[String]) -> Result<(), String> {
    let (meta, out_dir, stem) = import_args(args, "sigmf_import")?;
    let mut config = SigmfConfig::default();
    for (flag, slot) in [("--fft", &mut config.fft), ("--sweeps", &mut config.sweeps)] {
        if let Some(v) = parse_flag_value(&args[1..], flag) {
            *slot = v
                .parse()
                .map_err(|_| format!("{flag} needs a whole number"))?;
        }
    }
    if meta.extension().is_none_or(|e| e != "sigmf-meta") {
        return Err("expected a .sigmf-meta file with its .sigmf-data file beside it".to_owned());
    }
    let data = meta.with_extension("sigmf-data");
    let read_err = |p: &Path, e: std::io::Error| format!("failed to read {}: {e}", p.display());
    let text = fs::read_to_string(&meta).map_err(|e| read_err(&meta, e))?;
    let file = fs::File::open(&data).map_err(|e| read_err(&data, e))?;
    let len = file.metadata().map_err(|e| read_err(&data, e))?.len();
    let (tl, s) = import_sigmf(&text, std::io::BufReader::new(file), len, config)
        .map_err(|e| e.to_string())?;
    let paths = write_paired_replay(&out_dir, stem, &tl).map_err(|e| e.to_string())?;
    println!(
        "imported {} sweeps ({} samples, {} unused, {} gaps) -> {} (sha256={})",
        s.sweeps,
        s.samples,
        s.unused_samples,
        s.gaps,
        paths.meta_path.display(),
        paths.data_sha256
    );
    if s.full_scale_samples > 0 {
        println!(
            "warning: {} samples are at full scale, so the receiver may have been overloaded",
            s.full_scale_samples
        );
    }
    Ok(())
}

fn cmd_summarize(args: &[String]) -> Result<(), String> {
    let meta = args
        .first()
        .map(PathBuf::from)
        .ok_or_else(|| "missing .seefi-meta.json path".to_owned())?;
    let tl = read_paired_replay(&meta).map_err(|e| e.to_string())?;
    let summary = WindowSummary::from_timeline(&tl);
    print!("{}", summary.format_tabular());
    Ok(())
}

fn cmd_preview(args: &[String]) -> Result<(), String> {
    let meta = args
        .first()
        .map(PathBuf::from)
        .ok_or_else(|| "missing .seefi-meta.json path".to_owned())?;
    let tl = read_paired_replay(&meta).map_err(|e| e.to_string())?;
    print!(
        "{}",
        render_ascii_preview(&tl, 64, 24, ScaleBounds::default())
    );
    Ok(())
}

fn cmd_render(args: &[String]) -> Result<(), String> {
    let meta = args
        .first()
        .map(PathBuf::from)
        .ok_or_else(|| "missing .seefi-meta.json path".to_owned())?;
    let flags = &args[1..];
    let out_path = parse_flag_value(flags, "--out")
        .map(PathBuf::from)
        .ok_or_else(|| "missing --out <FILE.png|FILE.svg>".to_owned())?;

    let mut cfg = RenderConfig::default();
    if flags.iter().any(|f| f == "--mono") {
        cfg.palette = PaletteKind::Mono;
    }
    if flags.iter().any(|f| f == "--rms") {
        cfg.detector = DetectorMode::LinearRms;
    }
    if flags.iter().any(|f| f == "--help-overlay") {
        cfg.show_help_overlay = true;
    }
    if let Some(zoom_str) = parse_flag_value(flags, "--zoom-mhz") {
        let (lo_s, hi_s) = zoom_str
            .split_once(':')
            .ok_or_else(|| format!("invalid --zoom-mhz '{zoom_str}' (expected LOW:HIGH)"))?;
        let lo = lo_s
            .parse::<f64>()
            .map_err(|_| format!("invalid --zoom-mhz low '{lo_s}'"))?;
        let hi = hi_s
            .parse::<f64>()
            .map_err(|_| format!("invalid --zoom-mhz high '{hi_s}'"))?;
        if !lo.is_finite() || !hi.is_finite() || lo <= 0.0 || hi <= lo {
            return Err(format!("invalid --zoom-mhz bounds '{zoom_str}'"));
        }
        cfg.freq_view = Some(
            FrequencyRange::try_new(
                Hz::from_hz((lo * 1_000_000.0).round() as u64),
                Hz::from_hz((hi * 1_000_000.0).round() as u64),
            )
            .map_err(|e| e.to_string())?,
        );
    }
    if flags.iter().any(|f| f == "--auto-scale") {
        cfg.scale.locked = false;
    }
    if let Some(w_str) = parse_flag_value(flags, "--width") {
        cfg.width = w_str
            .parse::<u32>()
            .map_err(|_| format!("invalid --width '{w_str}'"))?;
    }
    if let Some(h_str) = parse_flag_value(flags, "--height") {
        cfg.height = h_str
            .parse::<u32>()
            .map_err(|_| format!("invalid --height '{h_str}'"))?;
    }
    if let Some(ms_str) = parse_flag_value(flags, "--freeze-ms") {
        cfg.freeze_at_ms = Some(
            ms_str
                .parse::<u64>()
                .map_err(|_| format!("invalid --freeze-ms '{ms_str}'"))?,
        );
    }
    if let Some(mhz_str) = parse_flag_value(flags, "--cursor-mhz") {
        let mhz = mhz_str
            .parse::<f64>()
            .map_err(|_| format!("invalid --cursor-mhz '{mhz_str}'"))?;
        if !mhz.is_finite() || mhz <= 0.0 {
            return Err(format!("invalid --cursor-mhz '{mhz_str}'"));
        }
        cfg.cursor_freq_hz = Some((mhz * 1_000_000.0).round() as u64);
    }
    if let Some(db_str) = parse_flag_value(flags, "--flash-margin-db") {
        let db = db_str
            .parse::<f32>()
            .map_err(|_| format!("invalid --flash-margin-db '{db_str}'"))?;
        if !db.is_finite() {
            return Err(format!("invalid --flash-margin-db '{db_str}'"));
        }
        cfg.flash_margin_threshold_db = Some(db);
    }

    let tl = read_paired_replay(&meta).map_err(|e| e.to_string())?;
    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }

    let is_svg = out_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"));

    if is_svg {
        let svg = render_trace_svg(&tl, cfg).map_err(|e| e.to_string())?;
        let digest = sha256_hex(svg.as_bytes());
        fs::write(&out_path, svg.as_bytes()).map_err(|e| e.to_string())?;
        println!("rendered {} (svg, sha256={digest})", out_path.display());
    } else {
        let (fb, flash_summary) =
            render_instrument_with_flash_margin(&tl, cfg).map_err(|e| e.to_string())?;
        let png = fb.to_png_bytes();
        let digest = sha256_hex(&png);
        fs::write(&out_path, &png).map_err(|e| e.to_string())?;
        println!(
            "rendered {} ({}x{} png, {} bytes, sha256={digest})",
            out_path.display(),
            fb.width,
            fb.height,
            png.len()
        );
        if let Some(summary) = flash_summary {
            let unit = summary.calibration.power_unit();
            let row_ms = (summary.row_span_ns as f64) / 1_000_000.0;
            println!(
                "flash-margin: threshold={:.1} {} rows={} row_span={row_ms:.1} ms events={} truncated={} cells=(measured={}, missing={}, clipped={})",
                summary.threshold_db,
                unit.display_label(),
                summary.row_count,
                summary.total_events(),
                summary.total_truncated_events(),
                summary.total_measured_cells(),
                summary.total_missing_cells(),
                summary.total_clipped_cells(),
            );
            for row in &summary.rows {
                for ev in &row.events {
                    println!(
                        "  row {:>4}: {}",
                        row.row_index,
                        ev.format_inspection_readout(unit, &summary.calibration)
                    );
                }
            }
        }
    }
    Ok(())
}

fn cmd_render_3d(args: &[String]) -> Result<(), String> {
    let mode = args.first().map(String::as_str).ok_or_else(|| {
        "missing 3D mode (expected 'terrain', 'rti', 'emitters', 'fresnel', or 'holography')"
            .to_owned()
    })?;
    let flags = &args[1..];
    let out_path = parse_flag_value(flags, "--out")
        .map(PathBuf::from)
        .ok_or_else(|| "missing --out <FILE.png>".to_owned())?;

    let palette = if flags.iter().any(|f| f == "--mono") {
        PaletteKind::Mono
    } else {
        PaletteKind::RadioLight
    };
    let width = parse_flag_value(flags, "--width")
        .map(|s| {
            s.parse::<u32>()
                .map_err(|_| format!("invalid --width '{s}'"))
        })
        .transpose()?
        .unwrap_or(1440);
    let height = parse_flag_value(flags, "--height")
        .map(|s| {
            s.parse::<u32>()
                .map_err(|_| format!("invalid --height '{s}'"))
        })
        .transpose()?
        .unwrap_or(860);
    let parse_finite_f32 = |flag: &str| -> Result<Option<f32>, String> {
        parse_flag_value(flags, flag)
            .map(|s| {
                let v = s
                    .parse::<f32>()
                    .map_err(|_| format!("invalid {flag} '{s}'"))?;
                if !v.is_finite() {
                    return Err(format!("{flag} must be finite, got '{s}'"));
                }
                Ok(v)
            })
            .transpose()
    };
    let yaw_opt = parse_finite_f32("--yaw")?;
    let pitch_opt = parse_finite_f32("--pitch")?;
    let time_sec = parse_finite_f32("--time-s")?.unwrap_or(0.0);
    let focus_m = parse_finite_f32("--focus-m")?.unwrap_or(2.00);
    let auto_scale = flags.iter().any(|f| f == "--auto-scale");

    let fb = match mode {
        "terrain" => {
            let tl = if let Some(meta) = parse_flag_value(flags, "--meta") {
                read_paired_replay(&PathBuf::from(meta)).map_err(|e| e.to_string())?
            } else {
                generate_canonical_v1().map_err(|e| e.to_string())?.1
            };
            let mut cfg = Terrain3DConfig {
                width,
                height,
                palette,
                ..Terrain3DConfig::default()
            };
            if flags.iter().any(|f| f == "--calibrated") {
                cfg.view_mode = TerrainViewMode::Calibrated;
            }
            if flags.iter().any(|f| f == "--no-contours") {
                cfg.show_contours = false;
            }
            if auto_scale {
                cfg.scale.locked = false;
            }
            if let Some(y) = yaw_opt {
                cfg.camera.yaw_deg = y;
            }
            if let Some(p) = pitch_opt {
                cfg.camera.pitch_deg = p;
            }
            render_terrain_3d(&tl, cfg).map_err(|e| e.to_string())?
        }
        "rti" => {
            let mut cfg = Rti3DConfig {
                width,
                height,
                palette,
                time_sec,
                ..Rti3DConfig::default()
            };
            if let Some(y) = yaw_opt {
                cfg.camera.yaw_deg = y;
            }
            if let Some(p) = pitch_opt {
                cfg.camera.pitch_deg = p;
            }
            render_canonical_rti_3d(cfg).map_err(|e| e.to_string())?.1
        }
        "emitters" => {
            let mut cfg = Localize3DConfig {
                width,
                height,
                palette,
                time_sec,
                ..Localize3DConfig::default()
            };
            if let Some(y) = yaw_opt {
                cfg.camera.yaw_deg = y;
            }
            if let Some(p) = pitch_opt {
                cfg.camera.pitch_deg = p;
            }
            render_canonical_emitters_3d(cfg)
                .map_err(|e| e.to_string())?
                .1
        }
        "fresnel" => {
            let mut cfg = Fresnel3DConfig {
                width,
                height,
                palette,
                time_sec,
                ..Fresnel3DConfig::default()
            };
            if let Some(y) = yaw_opt {
                cfg.camera.yaw_deg = y;
            }
            if let Some(p) = pitch_opt {
                cfg.camera.pitch_deg = p;
            }
            render_canonical_fresnel_3d(cfg).map_err(|e| e.to_string())?
        }
        "holography" | "holo" => {
            let mut cfg = Holography3DConfig {
                width,
                height,
                palette,
                focus_range_m: focus_m,
                time_sec,
                ..Holography3DConfig::default()
            };
            if let Some(y) = yaw_opt {
                cfg.camera.yaw_deg = y;
            }
            if let Some(p) = pitch_opt {
                cfg.camera.pitch_deg = p;
            }
            render_canonical_holography_3d(cfg)
                .map_err(|e| e.to_string())?
                .1
        }
        "radar" | "passive-radar" => {
            let fixture = match parse_flag_value(args, "--fixture").unwrap_or("rotor") {
                "rotor" | "twin-blade" => RadarFixtureKind::TwinBladeRotor,
                "pendulum" | "carriage" => RadarFixtureKind::CarriagePendulum,
                "dual" | "contrast" => RadarFixtureKind::DualTargetContrast,
                "null" | "h0" => RadarFixtureKind::NullSceneH0,
                other => {
                    return Err(format!(
                        "unknown --fixture '{other}' (expected rotor, pendulum, dual, or null)"
                    ));
                }
            };
            let caf_stage = match parse_flag_value(args, "--stage").unwrap_or("post-clean") {
                "pre-eca" | "raw" => CafDisplayStage::PreEca,
                "post-eca" | "eca" => CafDisplayStage::PostEca,
                "post-clean" | "clean" => CafDisplayStage::PostClean,
                other => {
                    return Err(format!(
                        "unknown --stage '{other}' (expected pre-eca, post-eca, or post-clean)"
                    ));
                }
            };
            let mut cfg = Radar3DConfig {
                width,
                height,
                palette,
                fixture,
                caf_stage,
                time_sec,
                ..Radar3DConfig::default()
            };
            if let Some(y) = yaw_opt {
                cfg.camera.yaw_deg = y;
            }
            if let Some(p) = pitch_opt {
                cfg.camera.pitch_deg = p;
            }
            render_canonical_radar_3d(cfg).map_err(|e| e.to_string())?.1
        }
        other => {
            return Err(format!(
                "unknown 3D mode '{other}' (expected 'terrain', 'rti', 'emitters', 'fresnel', 'holography', or 'radar')"
            ));
        }
    };

    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let png = fb.to_png_bytes();
    let digest = sha256_hex(&png);
    fs::write(&out_path, &png).map_err(|e| e.to_string())?;
    println!(
        "rendered 3D {} -> {} ({}x{} png, {} bytes, sha256={digest})",
        mode,
        out_path.display(),
        fb.width,
        fb.height,
        png.len()
    );
    Ok(())
}

fn run_rti_verify() -> Result<(), String> {
    let solver = RtiSolver::build_default(RtiRoomGeometry::default()).map_err(|e| e.to_string())?;
    let targets = canonical_rti_scatterers(0.0);
    let deltas = solver.simulate_link_deltas(&targets, 0.16, 0x5EEF_1010);
    let recon = solver
        .reconstruct(SourceKind::Synthetic, &deltas)
        .map_err(|e| e.to_string())?;
    if recon.hotspots.len() < 2 {
        return Err(format!(
            "expected >= 2 reconstructed hotspots, got {}",
            recon.hotspots.len()
        ));
    }
    let mut worst_err = 0.0_f32;
    for t in &targets {
        let best = recon
            .hotspots
            .iter()
            .map(|h| (h.x_m - t.x_m).hypot(h.y_m - t.y_m))
            .fold(f32::INFINITY, f32::min);
        worst_err = worst_err.max(best);
    }
    if worst_err >= 0.45 {
        return Err(format!(
            "RTI worst target localization error {worst_err:.3} m >= 0.45 m"
        ));
    }
    let null_deltas = solver.simulate_link_deltas(&[], 0.16, 0x5EEF_0000);
    let null_recon = solver
        .reconstruct(SourceKind::Synthetic, &null_deltas)
        .map_err(|e| e.to_string())?;
    if !null_recon.hotspots.is_empty() {
        return Err(format!(
            "null room produced {} false hotspots",
            null_recon.hotspots.len()
        ));
    }
    let cfar = verify_single_reading_cfar_suite().map_err(|e| e.to_string())?;
    if cfar.uwb_cfar_recall <= cfar.uwb_legacy_recall
        || cfar.mesh12_cfar_recall <= cfar.mesh12_legacy_recall
    {
        return Err(format!(
            "single-reading CFAR did not improve recall (uwb {:.1}%->{:.1}%, mesh12 {:.1}%->{:.1}%)",
            cfar.uwb_legacy_recall * 100.0,
            cfar.uwb_cfar_recall * 100.0,
            cfar.mesh12_legacy_recall * 100.0,
            cfar.mesh12_cfar_recall * 100.0,
        ));
    }
    if !cfar.empty_room_gate_passed() {
        return Err(format!(
            "single-reading CFAR exceeded <=1% empty-room false-hotspot cap (n={}: gauss={}, hetero={}, quant={}, heavy_tail={})",
            cfar.empty_trials_per_regime,
            cfar.empty_gaussian_alarms,
            cfar.empty_hetero_alarms,
            cfar.empty_quantized_alarms,
            cfar.empty_heavy_tail_alarms,
        ));
    }
    println!(
        "PASS: RTI through-wall solver verified (source=SYNTHETIC, nodes={}, links={}, wall_links={}, hotspots={}, max_err={:.3}m, null_false_alarms=0, cfar_z={:.2}/{:.2}, single_reading_recall_uwb={:.1}%->{:.1}%, mesh12={:.1}%->{:.1}%, empty_stress={}/{}/{}/{} of {})",
        solver.nodes.len(),
        solver.links.len(),
        solver.links.iter().filter(|l| l.crosses_wall).count(),
        recon.hotspots.len(),
        worst_err,
        cfar.uwb_z_threshold,
        cfar.mesh12_z_threshold,
        cfar.uwb_legacy_recall * 100.0,
        cfar.uwb_cfar_recall * 100.0,
        cfar.mesh12_legacy_recall * 100.0,
        cfar.mesh12_cfar_recall * 100.0,
        cfar.empty_gaussian_alarms,
        cfar.empty_hetero_alarms,
        cfar.empty_quantized_alarms,
        cfar.empty_heavy_tail_alarms,
        cfar.empty_trials_per_regime,
    );
    Ok(())
}

fn run_localize_verify() -> Result<(), String> {
    let frame = run_canonical_localization(0.0, 0.14).map_err(|e| e.to_string())?;
    let mut worst_pos_err = 0.0_f32;
    for em in &frame.emitters {
        let err = em.true_error_m.unwrap_or(f32::INFINITY);
        worst_pos_err = worst_pos_err.max(err);
    }
    if worst_pos_err >= 0.45 {
        return Err(format!(
            "3D FTM worst emitter error {worst_pos_err:.3} m >= 0.45 m"
        ));
    }
    let mut worst_aoa_err = 0.0_f32;
    for em in frame.emitters.iter().take(2) {
        let best = frame
            .music
            .peak_bearings_deg
            .iter()
            .map(|&p| {
                let d = (p - em.uca_bearing_deg).abs();
                d.min(360.0 - d)
            })
            .fold(f32::INFINITY, f32::min);
        worst_aoa_err = worst_aoa_err.max(best);
    }
    if worst_aoa_err >= 5.0 {
        return Err(format!(
            "5-el KrakenSDR UCA MUSIC AoA worst bearing error {worst_aoa_err:.2} deg >= 5.0 deg"
        ));
    }

    // 2. Multi-Station Passive DF Bearing Triangulation (3 DF stations around 200 m block)
    let df_true = [35.0_f64, 48.0_f64];
    let df_stations = [[-80.0, -40.0], [110.0, -35.0], [-25.0, 125.0]];
    let df_errs = [0.8_f64, -1.1_f64, 0.6_f64];
    let df_obs: Vec<DfBearingObservation> = df_stations
        .iter()
        .zip(df_errs)
        .map(|(&st, e_deg)| DfBearingObservation {
            station_xy_m: st,
            bearing_rad: (df_true[1] - st[1]).atan2(df_true[0] - st[0]) + e_deg.to_radians(),
            sigma_rad: 1.5_f64.to_radians(),
        })
        .collect();
    let df_fix = solve_bearing_triangulation_2d(&df_obs).map_err(|e| e.to_string())?;
    let df_err = (df_fix.est_xy_m[0] - df_true[0]).hypot(df_fix.est_xy_m[1] - df_true[1]);
    if df_err >= 3.5 || df_fix.ellipse_major_m <= df_err {
        return Err(format!(
            "DF triangulation failed bounds (err={df_err:.2} m, 95% major={:.2} m)",
            df_fix.ellipse_major_m
        ));
    }

    // 3. Synchronized 4-Station Passive Hyperbolic TDOA Geolocation
    let rx_net = [[-10.0, -10.0], [10.0, -10.0], [10.0, 10.0], [-10.0, 10.0]];
    let tx_tdoa = [2.4_f64, -1.8_f64];
    let d0 = (tx_tdoa[0] - rx_net[0][0]).hypot(tx_tdoa[1] - rx_net[0][1]);
    let m_to_ns = 1e9 / SPEED_OF_LIGHT_MPS;
    let jitter_ns = [0.35_f64, -0.45_f64, 0.25_f64];
    let tdoa_ns: Vec<f64> = (1..4)
        .map(|i| {
            let di = (tx_tdoa[0] - rx_net[i][0]).hypot(tx_tdoa[1] - rx_net[i][1]);
            (di - d0) * m_to_ns + jitter_ns[i - 1]
        })
        .collect();
    let tdoa_fix = solve_tdoa_hyperbolic_2d(&rx_net, &tdoa_ns, 0.6).map_err(|e| e.to_string())?;
    let tdoa_err = (tdoa_fix.est_xy_m[0] - tx_tdoa[0]).hypot(tdoa_fix.est_xy_m[1] - tx_tdoa[1]);
    if tdoa_err >= 0.35 || tdoa_fix.ellipse_major_m <= tdoa_err {
        return Err(format!(
            "Hyperbolic TDOA failed bounds (err={tdoa_err:.3} m, 95% major={:.3} m)",
            tdoa_fix.ellipse_major_m
        ));
    }

    println!(
        "PASS: 3D FTM + {}-el KrakenSDR UCA MUSIC + Passive DF Triangulation + Hyperbolic TDOA verified (ftm_max={:.3}m, aoa_max={:.2}deg, df_err={:.2}m/95%={:.2}m, tdoa_err={:.3}m/95%={:.3}m)",
        frame.music.num_elements,
        worst_pos_err,
        worst_aoa_err,
        df_err,
        df_fix.ellipse_major_m,
        tdoa_err,
        tdoa_fix.ellipse_major_m,
    );
    Ok(())
}

fn run_holo_verify() -> Result<(), String> {
    let r = verify_holography_suite().map_err(|e| e.to_string())?;
    println!(
        "PASS: 6-gate 3D Wi-Fi holography verified (G1 phase_rmse={:.5}rad unref={:.3}, G2 dip={:.1}dB/sub={}pk, G3 asm_tdbp_diff={:.4}m/{:.4}m fwhm_rel={:.2}%, G4 alias_err={:.2}deg, G5 H0={:.1}dB, G6 slab_shift={:+.3}m comp_err={:.3}m strehl={:.2}x)",
        r.gate1_phase_rmse_rad,
        r.gate1_unref_coherence,
        r.gate2_resolved_dip_db,
        r.gate2_subrayleigh_peaks,
        r.gate3_peak_diff_24_m,
        r.gate3_peak_diff_58_m,
        r.gate3_fwhm_rel_diff * 100.0,
        r.gate4_grating_angle_err_deg,
        r.gate5_null_peak_to_mean_db,
        r.gate6_free_space_shift_m,
        r.gate6_compensated_err_m,
        r.gate6_strehl_gain,
    );
    Ok(())
}

fn run_radar_verify() -> Result<(), String> {
    let report = verify_passive_radar_gates().map_err(|e| e.to_string())?;
    for gate in &report.gates {
        let status = if gate.passed { "PASS" } else { "FAIL" };
        println!("  [{status}] {} — {}", gate.name, gate.detail);
    }
    if !report.all_passed() {
        return Err("one or more passive radar verification gates failed".to_owned());
    }
    println!(
        "PASS: 6-gate passive bistatic Wi-Fi radar verified ({}/{} gates PASS)",
        report.gates.len(),
        report.gates.len()
    );
    Ok(())
}

fn run_track_verify() -> Result<(), String> {
    let report = verify_tracker_suite().map_err(|e| e.to_string())?;
    for gate in &report.gates {
        let status = if gate.passed { "PASS" } else { "FAIL" };
        println!("  [{status}] {} — {}", gate.name, gate.detail);
    }
    if !report.all_passed() {
        return Err("one or more tracker / RF-SLAM verification gates failed".to_owned());
    }
    println!(
        "PASS: 5-gate Kalman / Student-t / Hungarian / RF-SLAM suite verified ({}/{} gates PASS)",
        report.gates.len(),
        report.gates.len()
    );
    Ok(())
}

fn cmd_walkaround_localize(args: &[String]) -> Result<(), String> {
    let csv_path = args
        .first()
        .ok_or_else(|| "missing <CSV> path for `walkaround-localize`".to_owned())?;
    let path_loss_n = parse_flag_value(args, "--path-loss-n")
        .map(|v| {
            v.parse::<f32>()
                .ok()
                .filter(|x| x.is_finite() && *x > 1.0 && *x <= 6.0)
                .ok_or_else(|| "invalid --path-loss-n (expected 1.0 < n <= 6.0)".to_owned())
        })
        .transpose()?
        .unwrap_or(3.0);
    let d_corr_m = parse_flag_value(args, "--d-corr-m")
        .map(|v| {
            v.parse::<f32>()
                .ok()
                .filter(|x| x.is_finite() && *x > 0.05)
                .ok_or_else(|| "invalid --d-corr-m (expected > 0.05 m)".to_owned())
        })
        .transpose()?
        .unwrap_or(1.5);
    let sigma_shadow = parse_flag_value(args, "--sigma-db")
        .map(|v| {
            v.parse::<f32>()
                .ok()
                .filter(|x| x.is_finite() && *x >= 0.5)
                .ok_or_else(|| "invalid --sigma-db (expected >= 0.5 dB)".to_owned())
        })
        .transpose()?
        .unwrap_or(2.5);
    let palette = if args.iter().any(|a| a == "--mono") {
        PaletteKind::Mono
    } else {
        PaletteKind::RadioLight
    };
    let out_png = parse_flag_value(args, "--out").map(PathBuf::from);

    let text =
        fs::read_to_string(csv_path).map_err(|e| format!("failed to read '{csv_path}': {e}"))?;
    let stops = parse_walkaround_csv(&text).map_err(|e| e.to_string())?;
    let loc = solve_walkaround_rss_correlated_2d(&stops, path_loss_n, sigma_shadow, 0.5, d_corr_m)
        .map_err(|e| e.to_string())?;

    println!("SEEFI WALK-AROUND RSSI LOCALIZATION (GUDMUNDSON CORRELATED FISHER CRLB)");
    println!("  stops:              {}", loc.num_stops);
    println!("  path_loss_n:        {path_loss_n:.2}");
    println!("  d_corr_shadow_m:    {d_corr_m:.2} m");
    println!(
        "  estimated_pos_xy:   ({:.3}, {:.3}) m",
        loc.est_x_m, loc.est_y_m
    );
    println!("  estimated_p0_1m:    {:.2} dBm (uncal)", loc.est_p0_dbm);
    println!("  residual_rms:       {:.2} dB", loc.residual_rms_db);
    println!(
        "  fisher_95_ellipse:  {:.2} m x {:.2} m @ {:.1} deg",
        loc.ellipse_major_m, loc.ellipse_minor_m, loc.ellipse_angle_deg
    );

    if let Some(out_path) = out_png {
        let fb = render_walkaround_floorplan(&stops, &loc, d_corr_m, 1080, 760, palette)
            .map_err(|e| e.to_string())?;
        if let Some(parent) = out_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let png = fb.to_png_bytes();
        let sha = sha256_hex(&png);
        fs::write(&out_path, &png).map_err(|e| e.to_string())?;
        println!(
            "  floorplan_png:      {} ({}x{}, {} bytes, sha256={sha})",
            out_path.display(),
            fb.width,
            fb.height,
            png.len()
        );
    }
    Ok(())
}

/// Full Gate G1 offline acceptance suite (Phase 1 exit gate).
fn run_gate_g1_verify(out_dir_opt: Option<&Path>) -> Result<(), String> {
    let cleanup_dir: Option<PathBuf>;
    let work_dir = match out_dir_opt {
        Some(dir) => {
            cleanup_dir = None;
            dir.to_path_buf()
        }
        None => {
            let tmp = env::temp_dir().join(format!("seefi-gate-g1-{}", std::process::id()));
            cleanup_dir = Some(tmp.clone());
            tmp
        }
    };
    fs::create_dir_all(&work_dir).map_err(|e| e.to_string())?;

    let result = (|| -> Result<(), String> {
        // 1. Canonical fixture generation, paired write + SHA-256 read round-trip.
        let (spec, canonical_tl) = generate_canonical_v1().map_err(|e| e.to_string())?;
        let canonical_paths = write_paired_replay(&work_dir, "seefi_canonical_v1", &canonical_tl)
            .map_err(|e| e.to_string())?;
        let reloaded = read_paired_replay(&canonical_paths.meta_path).map_err(|e| e.to_string())?;
        if reloaded != canonical_tl {
            return Err("canonical paired replay round-trip mismatch".to_owned());
        }

        // 2. Analytical ground-truth recovery (hop, weak track, gap).
        let summary = WindowSummary::from_timeline(&reloaded);
        if summary.gaps.len() != 1
            || summary.gaps[0].start_ms != spec.gap_start_ms
            || summary.gaps[0].end_ms != spec.gap_end_ms
        {
            return Err("canonical gap ground-truth recovery failed".to_owned());
        }
        if summary.hops.len() != 1 || summary.hops[0].at_ms != spec.hop_time_ms {
            return Err("canonical frequency-hop timestamp recovery failed".to_owned());
        }
        if summary.hops[0].from_freq.as_hz().abs_diff(spec.hop_from_hz) > spec.bin_width_hz
            || summary.hops[0].to_freq.as_hz().abs_diff(spec.hop_to_hz) > spec.bin_width_hz
        {
            return Err("canonical frequency-hop frequency recovery failed".to_owned());
        }
        let weak_ok = summary
            .peaks
            .iter()
            .any(|p| p.freq.as_hz().abs_diff(spec.weak_signal_hz) <= spec.bin_width_hz);
        if !weak_ok {
            return Err("canonical weak +5 dB track recovery failed".to_owned());
        }

        // 3. Fault fixture verification (quarantine, clipping, missing bins, gain step, disconnect gap).
        let (fault_expected, faults_tl) = generate_faults_v1().map_err(|e| e.to_string())?;
        let fault_paths = write_paired_replay(&work_dir, "seefi_faults_v1", &faults_tl)
            .map_err(|e| e.to_string())?;
        let faults_reloaded =
            read_paired_replay(&fault_paths.meta_path).map_err(|e| e.to_string())?;
        let fault_summary = WindowSummary::from_timeline(&faults_reloaded);
        if fault_summary.quarantined_non_monotonic != fault_expected.expected_quarantined
            || fault_summary.clipped_bins != u64::from(fault_expected.expected_clipped_bins)
            || fault_summary.missing_bins != u64::from(fault_expected.expected_missing_bins)
            || fault_summary.gain_change_events != u64::from(fault_expected.expected_gain_changes)
            || fault_summary.gaps.len() != fault_expected.expected_gaps as usize
        {
            return Err("fault fixture summary assertions failed".to_owned());
        }

        // 4. Hardened hackrf_sweep interleaved + drift + drop CSV round-trip.
        let hackrf_sample = "\
2026-12-15, 10:00:00.000000, 2400000000, 2405000000, 1000000.00, 20, -85.0, -84.0, -83.0, -82.0, -81.0
2026-12-15, 10:00:00.000000, 2410000000, 2415000000, 1000000.00, 20, -75.0, -74.0, -40.0, -72.0, -71.0
2026-12-15, 10:00:00.040000, 2405000000, 2410000000, 1000000.00, 20, -80.0, -79.0, -78.0, -77.0, -76.0
2026-12-15, 10:00:00.040000, 2415000000, 2420000000, 1000000.00, 20, -70.0, -69.0, -68.0, -67.0, -66.0
2026-12-15, 10:00:00.200000, 2400000000, 2405000000, 1000000.00, 20, -86.0, -85.0, -84.0, -83.0, -82.0
2026-12-15, 10:00:03.500000, 2400000000, 2405000000, 1000000.00, 20, -85.0, -84.0, -83.0, -82.0, -81.0
";
        let (hrf_tl, hrf_stats) =
            import_hackrf_sweep_csv(hackrf_sample, HackRfSweepImportConfig::default())
                .map_err(|e| e.to_string())?;
        if hrf_stats.sweeps_assembled != 3 || hrf_stats.stall_gaps_inserted != 1 {
            return Err("hackrf_sweep importer sweep/stall count mismatch".to_owned());
        }
        let hrf_has_missing = hrf_tl.entries().iter().any(|e| match e {
            TimelineEntry::Sweep(r) => r.quality().missing_bins > 0,
            TimelineEntry::Gap(_) => false,
        });
        if !hrf_has_missing {
            return Err(
                "hackrf_sweep importer failed to preserve dropped bins as Missing".to_owned(),
            );
        }

        // 5. Headless golden stills (hero, paused-hop-gap, 800x600 compact, monochrome, SVG) + determinism check.
        let stills = [
            (
                "hero.png",
                RenderConfig {
                    width: 1440,
                    height: 860,
                    palette: PaletteKind::RadioLight,
                    cursor_freq_hz: Some(spec.steady_carrier_hz),
                    ..RenderConfig::default()
                },
            ),
            (
                "paused-hop-gap.png",
                RenderConfig {
                    width: 1440,
                    height: 860,
                    palette: PaletteKind::RadioLight,
                    freeze_at_ms: Some(12_000),
                    cursor_freq_hz: Some(spec.hop_to_hz),
                    ..RenderConfig::default()
                },
            ),
            (
                "compact-800x600.png",
                RenderConfig {
                    width: 800,
                    height: 600,
                    palette: PaletteKind::RadioLight,
                    freeze_at_ms: Some(12_000),
                    cursor_freq_hz: Some(spec.weak_signal_hz),
                    ..RenderConfig::default()
                },
            ),
            (
                "high-contrast-mono.png",
                RenderConfig {
                    width: 800,
                    height: 600,
                    palette: PaletteKind::Mono,
                    freeze_at_ms: Some(12_000),
                    cursor_freq_hz: Some(spec.hop_to_hz),
                    ..RenderConfig::default()
                },
            ),
        ];

        let mut digests = Vec::new();
        for (name, cfg) in stills {
            let png_a = render_instrument(&reloaded, cfg)
                .map_err(|e| e.to_string())?
                .to_png_bytes();
            let png_b = render_instrument(&reloaded, cfg)
                .map_err(|e| e.to_string())?
                .to_png_bytes();
            let sha_a = sha256_hex(&png_a);
            let sha_b = sha256_hex(&png_b);
            if sha_a != sha_b {
                return Err(format!("non-deterministic PNG render for {name}"));
            }
            fs::write(work_dir.join(name), &png_a).map_err(|e| e.to_string())?;
            digests.push((name, sha_a));
        }

        let svg =
            render_trace_svg(&reloaded, RenderConfig::default()).map_err(|e| e.to_string())?;
        let svg_sha = sha256_hex(svg.as_bytes());
        fs::write(work_dir.join("trace.svg"), svg.as_bytes()).map_err(|e| e.to_string())?;
        fs::write(
            work_dir.join("summary.txt"),
            summary.format_tabular().as_bytes(),
        )
        .map_err(|e| e.to_string())?;

        println!(
            "PASS: Gate G1 verified (canonical_sha256={}, hop={}ms, gaps={}, stills={}, svg_sha256={})",
            &canonical_paths.data_sha256[..12],
            summary.hops[0].at_ms,
            summary.gaps.len(),
            digests.len(),
            &svg_sha[..12],
        );
        for (name, sha) in digests {
            println!("  still {:24} sha256={}", name, &sha[..16]);
        }
        Ok(())
    })();

    if let Some(tmp) = cleanup_dir {
        let _ = fs::remove_dir_all(tmp);
    }
    result
}

fn cmd_live_hackrf(args: &[String]) -> Result<(), String> {
    let low_mhz = parse_flag_value(args, "--low-mhz")
        .unwrap_or("2400")
        .parse::<u32>()
        .map_err(|_| "invalid --low-mhz".to_owned())?;
    let high_mhz = parse_flag_value(args, "--high-mhz")
        .unwrap_or("2480")
        .parse::<u32>()
        .map_err(|_| "invalid --high-mhz".to_owned())?;
    let bin_width_hz = parse_flag_value(args, "--bin-hz")
        .unwrap_or("500000")
        .parse::<u32>()
        .map_err(|_| "invalid --bin-hz".to_owned())?;
    let lna_db = parse_flag_value(args, "--lna")
        .unwrap_or("16")
        .parse::<u8>()
        .map_err(|_| "invalid --lna".to_owned())?;
    let vga_db = parse_flag_value(args, "--vga")
        .unwrap_or("20")
        .parse::<u8>()
        .map_err(|_| "invalid --vga".to_owned())?;
    let max_sweeps = parse_flag_value(args, "--max-sweeps")
        .unwrap_or("20")
        .parse::<usize>()
        .map_err(|_| "invalid --max-sweeps".to_owned())?;
    let bin_path = parse_flag_value(args, "--bin-path").unwrap_or("hackrf_sweep");
    let record_out = parse_flag_value(args, "--record-out").map(PathBuf::from);
    let rf_amp_enabled = args.iter().any(|a| a == "--amp");

    let sweep_args = HackRfSweepArgs {
        low_mhz,
        high_mhz,
        bin_width_hz,
        gain: GainConfig {
            rf_amp_enabled,
            lna_db,
            vga_db,
        },
        serial: parse_flag_value(args, "--serial").map(str::to_owned),
        sweep_limit: Some(max_sweeps as u32),
    };

    eprintln!(
        "LIVE RECEIVE-ONLY SESSION: {bin_path} ({low_mhz}..{high_mhz} MHz, bin {bin_width_hz} Hz, LNA {lna_db} dB, VGA {vga_db} dB, ephemeral unless --record-out)"
    );
    let session =
        LiveSweepSession::spawn_hackrf_sweep(bin_path, &sweep_args, LiveSessionOptions::default())
            .map_err(|e| e.to_string())?;
    let (tl, stats) = session
        .collect_bounded(max_sweeps, Duration::from_secs(2), Duration::from_secs(30))
        .map_err(|e| e.to_string())?;

    let summary = WindowSummary::from_timeline(&tl);
    print!("{}", summary.format_tabular());
    eprintln!(
        "LIVE SUMMARY: sweeps={} stall_gaps={} disconnect_gaps={} backpressure_gaps={} abnormal_exit={}",
        stats.sweeps_collected,
        stats.stall_gaps,
        stats.disconnect_gaps,
        stats.backpressure_gaps,
        stats.ended_abnormally
    );

    if let Some(dir) = record_out {
        let paths =
            write_paired_replay(&dir, "hackrf_live_bench", &tl).map_err(|e| e.to_string())?;
        eprintln!(
            "recorded aggregate-only receipt: {} (sha256={})",
            paths.meta_path.display(),
            paths.data_sha256
        );
    }
    Ok(())
}

/// Pure-Rust hidden subprocess fixture emitter used by `verify-live-adapter` in 3-OS CI.
fn cmd_mock_hackrf(mode: &str) -> ExitCode {
    let emit_sweep = |sec: &str, peak: f32, include_second_half: bool| {
        let mut out = io::stdout().lock();
        let _ = writeln!(
            out,
            "2026-12-15, 10:00:{sec}, 2400000000, 2405000000, 1000000.00, 20, -88.0, -87.5, -88.2, -87.9, -88.1"
        );
        let _ = writeln!(
            out,
            "2026-12-15, 10:00:{sec}, 2410000000, 2415000000, 1000000.00, 20, -87.0, -86.5, {peak:.1}, -86.8, -87.2"
        );
        if include_second_half {
            let _ = writeln!(
                out,
                "2026-12-15, 10:00:{sec}, 2405000000, 2410000000, 1000000.00, 20, -87.8, -88.0, -87.6, -87.9, -88.1"
            );
            let _ = writeln!(
                out,
                "2026-12-15, 10:00:{sec}, 2415000000, 2420000000, 1000000.00, 20, -88.2, -88.0, -87.9, -88.1, -88.3"
            );
        }
        let _ = out.flush();
    };

    match mode {
        "normal" => {
            emit_sweep("00.000000", -42.0, true);
            thread::sleep(Duration::from_millis(20));
            emit_sweep("00.050000", -42.5, false); // dropped quarter-bands -> Missing
            thread::sleep(Duration::from_millis(20));
            emit_sweep("00.100000", -41.8, true);
            ExitCode::SUCCESS
        }
        "disconnect" => {
            emit_sweep("00.000000", -43.0, true);
            thread::sleep(Duration::from_millis(20));
            emit_sweep("00.050000", -43.2, true);
            // Simulate sudden USB disconnect / non-zero hackrf_sweep exit.
            ExitCode::from(1)
        }
        "stall" => {
            emit_sweep("00.000000", -44.0, true);
            thread::sleep(Duration::from_millis(350));
            emit_sweep("00.350000", -44.1, true);
            ExitCode::SUCCESS
        }
        _ => ExitCode::from(2),
    }
}

/// Cross-platform pure-Rust verification of the process-isolated live `hackrf_sweep` adapter.
fn run_verify_live_adapter() -> Result<(), String> {
    let exe = env::current_exe().map_err(|e| format!("failed to locate current exe: {e}"))?;

    // 1. Normal interleaved stream with dropped quarter-bands -> Missing bins + LIVE provenance.
    let mut cmd_norm = Command::new(&exe);
    cmd_norm.args(["__mock-hackrf", "normal"]);
    let sess_norm = LiveSweepSession::spawn_command(cmd_norm, LiveSessionOptions::default())
        .map_err(|e| e.to_string())?;
    let (tl_norm, stats_norm) = sess_norm
        .collect_bounded(10, Duration::from_secs(2), Duration::from_secs(5))
        .map_err(|e| e.to_string())?;
    if tl_norm.source() != SourceKind::Live || stats_norm.sweeps_collected != 3 {
        return Err(format!(
            "normal live mock expected 3 LIVE sweeps, got {} ({:?})",
            stats_norm.sweeps_collected,
            tl_norm.source()
        ));
    }
    let saw_missing = tl_norm.entries().iter().any(|e| match e {
        TimelineEntry::Sweep(r) => r.quality().missing_bins > 0,
        TimelineEntry::Gap(_) => false,
    });
    if !saw_missing {
        return Err("live adapter failed to preserve dropped sub-bands as Missing".to_owned());
    }

    // Verify aggregate-only paired receipt round-trip of LIVE session.
    let tmp = env::temp_dir().join(format!("seefi-live-verify-{}", std::process::id()));
    let paths = write_paired_replay(&tmp, "live_mock", &tl_norm).map_err(|e| e.to_string())?;
    let reloaded = read_paired_replay(&paths.meta_path).map_err(|e| e.to_string())?;
    let _ = fs::remove_dir_all(&tmp);
    if reloaded.source() != SourceKind::Live || reloaded != tl_norm {
        return Err("LIVE paired replay receipt round-trip mismatch".to_owned());
    }

    // 2. Sudden USB disconnect / non-zero exit must emit an explicit DeviceDisconnect gap band.
    let mut cmd_disc = Command::new(&exe);
    cmd_disc.args(["__mock-hackrf", "disconnect"]);
    let sess_disc = LiveSweepSession::spawn_command(cmd_disc, LiveSessionOptions::default())
        .map_err(|e| e.to_string())?;
    let (tl_disc, stats_disc) = sess_disc
        .collect_bounded(10, Duration::from_secs(2), Duration::from_secs(5))
        .map_err(|e| e.to_string())?;
    let has_disc_gap = tl_disc
        .entries()
        .iter()
        .any(|e| matches!(e, TimelineEntry::Gap(g) if g.reason() == GapReason::DeviceDisconnect));
    if stats_disc.sweeps_collected < 1 || !has_disc_gap {
        return Err(
            "live adapter failed to emit explicit DeviceDisconnect gap on child failure".to_owned(),
        );
    }

    // 3. Mid-stream stall must emit an explicit StalledStream gap band without blocking forever.
    let mut cmd_stall = Command::new(&exe);
    cmd_stall.args(["__mock-hackrf", "stall"]);
    let sess_stall = LiveSweepSession::spawn_command(cmd_stall, LiveSessionOptions::default())
        .map_err(|e| e.to_string())?;
    let (tl_stall, stats_stall) = sess_stall
        .collect_bounded(10, Duration::from_millis(120), Duration::from_secs(5))
        .map_err(|e| e.to_string())?;
    let has_stall_gap = tl_stall
        .entries()
        .iter()
        .any(|e| matches!(e, TimelineEntry::Gap(g) if g.reason() == GapReason::StalledStream));
    if stats_stall.stall_gaps == 0 || !has_stall_gap {
        return Err(
            "live adapter failed to emit explicit StalledStream gap on pipe stall".to_owned(),
        );
    }

    println!(
        "PASS: Gate G3 software adapter verified (normal={} sweeps, disconnect_gaps={}, stall_gaps={}, receipt_sha256={})",
        stats_norm.sweeps_collected,
        stats_disc.disconnect_gaps,
        stats_stall.stall_gaps,
        &paths.data_sha256[..12],
    );
    Ok(())
}

/// Run Track 2 Gate G4 offline cross-day CSI baseline verification suite.
fn run_gate_g4_csi_verify(out_dir_opt: Option<&Path>) -> Result<(), String> {
    let bank = generate_synthetic_csi_bank().map_err(|e| e.to_string())?;
    let reports = evaluate_cross_day_suite(&bank.day1_calibration, &bank.day2_holdout)
        .map_err(|e| e.to_string())?;

    let table = format_eval_table(&reports);
    print!("{table}");

    for rep in &reports {
        if rep.false_alarm_events > 0 {
            return Err(format!(
                "{} emitted {} false alarm(s) on synthetic H0 controls",
                rep.kind.id(),
                rep.false_alarm_events
            ));
        }
        if rep.radial_misses > 0 {
            return Err(format!(
                "{} missed {} Day-2 radial cylinder motion session(s)",
                rep.kind.id(),
                rep.radial_misses
            ));
        }
        if rep.abstain_packet_rate == 0 || rep.abstain_baseline_drift == 0 {
            return Err(format!(
                "{} failed mandatory abstention gates (packet_rate={}, drift={})",
                rep.kind.id(),
                rep.abstain_packet_rate,
                rep.abstain_baseline_drift
            ));
        }
    }

    let svg = render_csi_eval_svg(&reports);
    let svg_sha = sha256_hex(svg.as_bytes());
    if let Some(dir) = out_dir_opt {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        fs::write(dir.join("csi-baselines-eval.svg"), svg.as_bytes()).map_err(|e| e.to_string())?;
        fs::write(dir.join("csi-eval-table.txt"), table.as_bytes()).map_err(|e| e.to_string())?;
    }

    println!(
        "PASS: Gate G4 verified (4 frozen non-ML baselines, 0 H0 FA, 0 radial misses, packet-drop & layout-drift abstentions verified, svg_sha256={})",
        &svg_sha[..12]
    );
    Ok(())
}

fn cmd_import_esp_csi(args: &[String]) -> Result<(), String> {
    let path = args
        .first()
        .map(PathBuf::from)
        .ok_or_else(|| "missing ESP-CSI CSV path".to_owned())?;
    let text =
        fs::read_to_string(&path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let (frames, stats) = parse_esp_csi_csv(&text, SourceKind::Replay, 36);
    println!(
        "parsed {} ESP-CSI frames ({} lines skipped, {} MAC tokens scrubbed at boundary, {} subcarriers/frame)",
        stats.frames_parsed,
        stats.lines_skipped,
        stats.macs_scrubbed,
        frames.first().map_or(0, |f| f.subcarriers().len())
    );
    Ok(())
}

fn cmd_live_csi(args: &[String]) -> Result<(), String> {
    if let Some(url) = parse_flag_value(args, "--espectre") {
        use seefi_core::espectre::{
            ESPECTRE_PAUSE_NOTICE, open_espectre_http_stream, stream_espectre_frames,
        };
        let max_frames = bench_cmds::flag(args, "--max-frames")?.unwrap_or(200);
        let session_id: String = parse_flag_value(args, "--session-id")
            .unwrap_or("espectre-live-session")
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            .take(64)
            .collect();
        eprintln!("{ESPECTRE_PAUSE_NOTICE}");
        let stream = open_espectre_http_stream(url, std::time::Duration::from_secs(10))
            .map_err(|e| e.to_string())?;
        let mut subcarriers = 0usize;
        let summary = stream_espectre_frames(stream, max_frames, |f, _| {
            subcarriers = f.subcarriers().len();
            Ok(())
        })
        .map_err(|e| e.to_string())?;
        let json = format!(
            "{{\n  \"session_id\": \"{}\",\n  \"source\": \"LIVE\",\n  \"transport\": \"espectre-http-v8\",\n  \"frames_read\": {},\n  \"subcarriers_per_frame\": {},\n  \"sequence_gaps\": {},\n  \"missing_records\": {},\n  \"device_dropped_total\": {},\n  \"device_backpressured_total\": {},\n  \"device_id_retained\": false,\n  \"mac_addresses_retained\": false\n}}\n",
            session_id,
            summary.frames_read,
            subcarriers,
            summary.sequence_gaps,
            summary.missing_records,
            summary.device_dropped_total,
            summary.device_backpressured_total,
        );
        if let Some(path) = parse_flag_value(args, "--receipt-out").map(PathBuf::from) {
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            fs::write(&path, json.as_bytes()).map_err(|e| e.to_string())?;
            eprintln!("wrote aggregate ESPectre CSI receipt: {}", path.display());
        }
        print!("{json}");
        return Ok(());
    }
    let source_spec = parse_flag_value(args, "--source-file").unwrap_or("-");
    let max_seconds = bench_cmds::flag(args, "--max-seconds")?;
    let limits = CsiStreamLimits {
        // A time limit alone should not also stop at the short default frame count.
        max_frames: bench_cmds::flag(args, "--max-frames")?.unwrap_or(if max_seconds.is_some() {
            usize::MAX
        } else {
            200
        }),
        max_seconds,
    };
    let channel = bench_cmds::flag(args, "--channel")?.unwrap_or(36);
    let receipt_out = parse_flag_value(args, "--receipt-out").map(PathBuf::from);
    let session_id = parse_flag_value(args, "--session-id").unwrap_or("csi-live-session");

    let (reader, source) = bench_cmds::open_stream(source_spec)?;
    let summary = match parse_flag_value(args, "--record-out") {
        Some(out) => {
            let label = parse_flag_value(args, "--label")
                .ok_or_else(|| "--record-out needs --label".to_owned())?;
            let out = Path::new(out);
            bench_cmds::record_csi(reader, source, channel, limits, session_id, label, out)?
        }
        None => stream_esp_csi(reader, source, channel, limits, |_| Ok(()))
            .map_err(|e| e.to_string())?,
    };

    let json = format_csi_bench_receipt_json(session_id, source, &summary);
    if let Some(path) = receipt_out {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::write(&path, json.as_bytes()).map_err(|e| e.to_string())?;
        eprintln!("wrote aggregate CSI receipt: {}", path.display());
    }
    print!("{json}");
    Ok(())
}

fn cmd_mock_esp_csi() -> ExitCode {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "I (50) esp-csi: channel=36 bw=20MHz rate=200Hz");
    for seq in 1u64..=10 {
        let ts_us = 1_000_000 + seq as u32 * 5_000;
        let iq: Vec<i16> = (1..=16).collect();
        let _ = writeln!(out, "{}", format_wifi6_csi_row(seq, ts_us, 18, 2, &iq));
    }
    let _ = out.flush();
    ExitCode::SUCCESS
}

fn run_verify_csi_stream() -> Result<(), String> {
    let exe = env::current_exe().map_err(|e| format!("failed to locate current exe: {e}"))?;
    let mut child = Command::new(&exe)
        .arg("__mock-esp-csi")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("failed to spawn __mock-esp-csi: {e}"))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "mock esp-csi stdout unavailable".to_owned())?;
    let (frames, summary) = ingest_esp_csi_stream(BufReader::new(stdout), SourceKind::Live, 36, 50)
        .map_err(|e| e.to_string())?;
    let _ = child.wait();

    if frames.len() != 10 || summary.macs_scrubbed != 10 {
        return Err(format!(
            "expected 10 CSI frames & 10 scrubbed MACs, got {} / {}",
            frames.len(),
            summary.macs_scrubbed
        ));
    }
    let json = format_csi_bench_receipt_json("ci-mock-esp-csi", SourceKind::Live, &summary);
    if json.contains("AA:BB:CC") || !json.contains("\"mac_addresses_retained\": false") {
        return Err("CSI bench receipt privacy invariant failed".to_owned());
    }
    println!(
        "PASS: Wave 6 streaming ESP-CSI ingestor verified (frames={}, macs_scrubbed={}, subcarriers={}, sha256={})",
        summary.frames_ingested,
        summary.macs_scrubbed,
        summary.subcarriers_per_frame,
        &summary.aggregate_sha256[..12],
    );
    Ok(())
}

fn cmd_live_rti(args: &[String]) -> Result<(), String> {
    let source_spec = parse_flag_value(args, "--source-file").unwrap_or("-");
    let max_packets = parse_flag_value(args, "--max-packets")
        .map(|s| {
            s.parse::<usize>()
                .map_err(|_| format!("invalid --max-packets '{s}'"))
        })
        .transpose()?;
    let cal_samples = parse_flag_value(args, "--cal-samples")
        .unwrap_or("5")
        .parse::<usize>()
        .map_err(|_| "invalid --cal-samples".to_owned())?;
    let render_out = parse_flag_value(args, "--render-out").map(PathBuf::from);

    let solver = bench_cmds::solver_for(args)?;
    let (reader, source) = bench_cmds::open_stream(source_spec)?;
    let summary = ingest_rti_mesh_stream(
        reader,
        solver.clone(),
        source,
        max_packets,
        cal_samples,
        2500,
    )
    .map_err(|e| e.to_string())?;

    println!(
        "LIVE RTI MESH SUMMARY (source={}, packets={}, malformed={}, calibrated={}/{}, frames={})",
        summary.source.badge(),
        summary.packets_parsed,
        summary.malformed_lines,
        summary.calibrated_links,
        summary.total_links,
        summary.frames_reconstructed,
    );
    if let Some(recon) = &summary.last_reconstruction {
        if (recon.online_links as f64) < MIN_ONLINE_LINK_FRACTION * solver.links.len() as f64 {
            println!("  status: unavailable (too few links online to describe the room)");
        }
        println!(
            "  online_links: {}/{}  max_atten: {:.2} dB/m  hotspots: {}",
            recon.online_links,
            solver.links.len(),
            recon.max_value,
            recon.hotspots.len(),
        );
        for (i, hs) in recon.hotspots.iter().enumerate() {
            println!(
                "  hotspot #{}: ({:+.2}, {:+.2}) m  +/-{:.2} m  loss={:.2} dB  behind_wall={}",
                i + 1,
                hs.x_m,
                hs.y_m,
                hs.uncertainty_radius_m,
                hs.peak_attenuation,
                hs.behind_wall,
            );
        }
        if let Some(out_path) = render_out {
            let fb =
                render_rti_3d(&solver, recon, Rti3DConfig::default()).map_err(|e| e.to_string())?;
            if let Some(parent) = out_path.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let png = fb.to_png_bytes();
            let digest = sha256_hex(&png);
            fs::write(&out_path, &png).map_err(|e| e.to_string())?;
            println!(
                "  rendered 3D RTI frame -> {} ({} bytes, sha256={})",
                out_path.display(),
                png.len(),
                &digest[..12],
            );
        }
    } else {
        println!("  status: calibrating quiet-room baseline (need more packets)");
    }
    Ok(())
}

fn cmd_mock_rti_mesh() -> ExitCode {
    match generate_mock_rti_mesh_lines(0.25) {
        Ok(lines) => {
            let mut out = io::stdout().lock();
            for line in lines {
                let _ = writeln!(out, "{line}");
            }
            let _ = out.flush();
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_verify_rti_stream() -> Result<(), String> {
    let exe = env::current_exe().map_err(|e| format!("failed to locate current exe: {e}"))?;
    let mut child = Command::new(&exe)
        .arg("__mock-rti-mesh")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("failed to spawn __mock-rti-mesh: {e}"))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "mock rti mesh stdout unavailable".to_owned())?;
    let solver = RtiSolver::build_default(RtiRoomGeometry::default()).map_err(|e| e.to_string())?;
    let summary = ingest_rti_mesh_stream(
        BufReader::new(stdout),
        solver.clone(),
        SourceKind::Live,
        None,
        5,
        2500,
    )
    .map_err(|e| e.to_string())?;
    let _ = child.wait();

    let recon = summary
        .last_reconstruction
        .ok_or_else(|| "RTI stream did not produce a reconstruction frame".to_owned())?;
    if recon.online_links >= solver.links.len() {
        return Err(
            "expected masked link dropout (< 66 online links) in verification stream".to_owned(),
        );
    }
    let targets = canonical_rti_scatterers(0.0);
    let mut worst_err = 0.0_f32;
    for t in &targets {
        let err = recon
            .hotspots
            .iter()
            .map(|h| (h.x_m - t.x_m).hypot(h.y_m - t.y_m))
            .fold(f32::INFINITY, f32::min);
        worst_err = worst_err.max(err);
    }
    if worst_err >= 0.45 {
        return Err(format!(
            "masked live RTI error {worst_err:.3} m >= 0.45 m under link dropout"
        ));
    }
    println!(
        "PASS: Live multi-node RTI mesh ingestor verified (packets={}, calibrated={}/{}, masked_online={}/{}, hotspots={}, max_err={:.3}m)",
        summary.packets_parsed,
        summary.calibrated_links,
        summary.total_links,
        recon.online_links,
        solver.links.len(),
        recon.hotspots.len(),
        worst_err,
    );
    Ok(())
}

fn cmd_scan_wifi(args: &[String]) -> Result<(), String> {
    let band_filter = parse_flag_value(args, "--band").unwrap_or("all");
    let show_ssids = args.iter().any(|a| a == "--show-ssids");
    let render_out = parse_flag_value(args, "--render-out").map(PathBuf::from);

    // Ephemeral session salt derived from host monotonic/process state (never persisted)
    let salt = (std::process::id() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0x5EEF_1234, |d| d.as_nanos() as u64);

    let (backend, mut obs) = scan_live_os_wifi(salt, show_ssids).map_err(|e| e.to_string())?;
    obs.retain(|o| match band_filter {
        "2.4" | "24" => o.band == WifiBand::Band24Ghz,
        "5" => o.band == WifiBand::Band5Ghz,
        "6" => o.band == WifiBand::Band6Ghz,
        _ => true,
    });
    obs.sort_by(|a, b| b.rssi_dbm.total_cmp(&a.rssi_dbm));

    println!("SEEFI LIVE OS WI-FI SCAN ({backend} · UNCALIBRATED RSSI · MAC-SCRUBBED)");
    println!("========================================================================");
    println!(
        "  {:<8} {:<8} {:>5} {:>9} {:>10}  {}",
        "ANON_ID",
        "BAND",
        "CH",
        "FREQ",
        "RSSI",
        if show_ssids {
            "SSID (OPT-IN)"
        } else {
            "PRIVACY"
        }
    );
    for o in &obs {
        let priv_col = o
            .ssid_opt
            .as_deref()
            .map_or_else(|| "[scrubbed]".to_owned(), printable);
        println!(
            "  {:<8} {:<8} {:>5} {:>5} MHz {:>6.1} dBm  {}",
            o.anon_id,
            o.band.label(),
            o.channel,
            o.center_mhz,
            o.rssi_dbm,
            priv_col,
        );
    }
    println!("========================================================================");
    println!(
        "  observed {} active emitter(s) (0 external hardware required)",
        obs.len()
    );

    if let Some(out_path) = render_out {
        let render_band = match band_filter {
            "5" => WifiBand::Band5Ghz,
            "6" => WifiBand::Band6Ghz,
            _ => {
                if obs.iter().any(|o| o.band == WifiBand::Band24Ghz) || obs.is_empty() {
                    WifiBand::Band24Ghz
                } else {
                    WifiBand::Band5Ghz
                }
            }
        };
        let snaps = vec![obs];
        let tl = wifi_snapshots_to_timeline(SourceKind::Live, render_band, &snaps, 250)
            .map_err(|e| e.to_string())?;
        let fb = render_instrument(&tl, RenderConfig::default()).map_err(|e| e.to_string())?;
        if let Some(parent) = out_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let png = fb.to_png_bytes();
        let digest = sha256_hex(&png);
        fs::write(&out_path, &png).map_err(|e| e.to_string())?;
        println!(
            "  rendered single {} Wi-Fi scan-list snapshot (approximate levels, not a spectrum or time history) -> {} ({} bytes, sha256={})",
            render_band.label(),
            out_path.display(),
            png.len(),
            &digest[..12],
        );
    }
    Ok(())
}

fn run_verify_wifi_scan() -> Result<(), String> {
    let r = verify_wifi_scan_suite().map_err(|e| e.to_string())?;
    println!(
        "PASS: 3-OS Wi-Fi scanner & walk-around AP localizer verified (win={}, linux={}, macos={}, sweeps={}, walkaround_err={:.3}m, crlb_95={:.2}m)",
        r.win_parsed,
        r.linux_parsed,
        r.macos_parsed,
        r.timeline_sweeps,
        r.walkaround_err_m,
        r.walkaround_crlb_major_m,
    );
    Ok(())
}

fn parse_flag_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == flag {
            return iter.next().map(String::as_str);
        }
    }
    None
}

fn exit_with(prefix: &str, result: Result<(), String>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{prefix}: {}", printable(&err));
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("--help" | "-h" | "help") => {
            print_help();
            ExitCode::SUCCESS
        }
        Some("--version" | "-V" | "version") => {
            println!(
                "seefi {} (schema {})",
                env!("CARGO_PKG_VERSION"),
                CORE_SCHEMA_VERSION
            );
            ExitCode::SUCCESS
        }
        Some("status") => {
            print_status();
            ExitCode::SUCCESS
        }
        Some("doctor") => {
            print_doctor();
            ExitCode::SUCCESS
        }
        Some("self-check") => match run_self_check() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("FAIL: {err}");
                ExitCode::FAILURE
            }
        },
        Some("repo-check") => {
            let root = args
                .get(1)
                .map(PathBuf::from)
                .unwrap_or_else(|| env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
            match repo_check::run_repo_check(&root) {
                Ok(msg) => {
                    println!("{msg}");
                    ExitCode::SUCCESS
                }
                Err(errs) => {
                    eprintln!("FAIL: repo-check found {} issue(s):", errs.len());
                    for err in errs {
                        eprintln!("  - {err}");
                    }
                    ExitCode::FAILURE
                }
            }
        }
        Some("generate-fixture") => match cmd_generate_fixture(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        },
        Some("import-hackrf") => match cmd_import_hackrf(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        },
        Some("import-rtl-power") => match cmd_import_rtl_power(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        },
        Some("import-sigmf") => match cmd_import_sigmf(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        },
        Some("summarize") => match cmd_summarize(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        },
        Some("preview") => match cmd_preview(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        },
        Some("render") => match cmd_render(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        },
        Some("render-3d") => match cmd_render_3d(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        },
        Some("rti-verify") => match run_rti_verify() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("FAIL: {err}");
                ExitCode::FAILURE
            }
        },
        Some("localize-verify") => match run_localize_verify() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("FAIL: {err}");
                ExitCode::FAILURE
            }
        },
        Some("holo-verify") | Some("holography-verify") => match run_holo_verify() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("FAIL: {err}");
                ExitCode::FAILURE
            }
        },
        Some("radar-verify") => match run_radar_verify() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("FAIL: {err}");
                ExitCode::FAILURE
            }
        },
        Some("track-verify") => match run_track_verify() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("FAIL: {err}");
                ExitCode::FAILURE
            }
        },
        Some("verify") => {
            let out_dir = parse_flag_value(&args[1..], "--out-dir").map(PathBuf::from);
            match run_gate_g1_verify(out_dir.as_deref()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("FAIL: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        Some("live-hackrf") => match cmd_live_hackrf(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        },
        Some("verify-live-adapter") => match run_verify_live_adapter() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("FAIL: {err}");
                ExitCode::FAILURE
            }
        },
        Some("csi-verify") => {
            let out_dir = parse_flag_value(&args[1..], "--out-dir").map(PathBuf::from);
            match run_gate_g4_csi_verify(out_dir.as_deref()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("FAIL: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        Some("import-esp-csi") => match cmd_import_esp_csi(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        },
        Some("live-csi") => match cmd_live_csi(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        },
        Some("verify-csi-stream") => match run_verify_csi_stream() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("FAIL: {err}");
                ExitCode::FAILURE
            }
        },
        Some("live-rti") => match cmd_live_rti(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        },
        Some("verify-rti-stream") => match run_verify_rti_stream() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("FAIL: {err}");
                ExitCode::FAILURE
            }
        },
        Some("scan-wifi") => match cmd_scan_wifi(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        },
        Some("verify-wifi-scan") => match run_verify_wifi_scan() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("FAIL: {err}");
                ExitCode::FAILURE
            }
        },
        Some("walkaround-localize") => match cmd_walkaround_localize(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        },
        Some("csi-freeze") => exit_with("error", bench_cmds::cmd_csi_freeze(&args[1..])),
        Some("csi-qualify") => exit_with("error", bench_cmds::cmd_csi_qualify(&args[1..])),
        Some("hackrf-cw") => exit_with("error", bench_cmds::cmd_hackrf_cw(&args[1..])),
        Some("hackrf-linearity") => {
            exit_with("error", bench_cmds::cmd_hackrf_linearity(&args[1..]))
        }
        Some("hackrf-disconnect") => {
            exit_with("error", bench_cmds::cmd_hackrf_disconnect(&args[1..]))
        }
        Some("rti-soak") => exit_with("error", bench_cmds::cmd_rti_soak(&args[1..])),
        Some("rti-accuracy") => exit_with("error", bench_cmds::cmd_rti_accuracy(&args[1..])),
        Some("array-phase") => exit_with("error", bench_cmds::cmd_array_phase(&args[1..])),
        Some("case") => exit_with("error", bench_cmds::cmd_case(&args[1..])),
        Some("plan-layout") => exit_with("error", bench_cmds::cmd_plan_layout(&args[1..])),
        Some("watch-motion") => exit_with("error", bench_cmds::cmd_watch_motion(&args[1..])),
        Some("home-test") => exit_with("error", bench_cmds::cmd_home_test(&args[1..])),
        Some("home-wifi") => exit_with("error", bench_cmds::cmd_home_wifi(&args[1..])),
        Some("wifi-map") => exit_with("error", bench_cmds::cmd_wifi_map(&args[1..])),
        Some("room-demo") => exit_with("error", bench_cmds::cmd_room_demo(&args[1..])),
        Some("room-replay") => exit_with("error", bench_cmds::cmd_room_replay(&args[1..])),
        Some("verify-home") => exit_with("FAIL", bench_cmds::run_verify_home()),
        Some("field-csi") => exit_with("error", bench_cmds::cmd_field_csi(&args[1..])),
        Some("field-people") => exit_with("error", bench_cmds::cmd_field_people(&args[1..])),
        Some("field-ranging") => exit_with("error", bench_cmds::cmd_field_ranging(&args[1..])),
        Some("field-rti") => exit_with("error", bench_cmds::cmd_field_rti(&args[1..])),
        Some("kraken-fix") => exit_with("error", bench_cmds::cmd_kraken_fix(&args[1..])),
        Some("render-capture") => exit_with("error", bench_cmds::cmd_render_capture(&args[1..])),
        Some("verify-bench-tools") => exit_with("FAIL", bench_cmds::run_verify_bench_tools()),
        Some("verify-release-manifest") => exit_with(
            "error",
            release_cmd::cmd_verify_release_manifest(&args[1..]),
        ),
        Some("verify-sealed-queue") => {
            exit_with("error", queue_cmd::cmd_verify_sealed_queue(&args[1..]))
        }
        Some("score-sealed-queue") => {
            exit_with("error", queue_cmd::cmd_score_sealed_queue(&args[1..]))
        }
        Some("verify-nexmon-pcap") => {
            exit_with("error", queue_cmd::cmd_verify_nexmon_pcap(&args[1..]))
        }
        Some("readability-study") => {
            exit_with("error", readability_cmd::cmd_readability_study(&args[1..]))
        }
        Some("ask-changes") => exit_with("error", change_query_cmd::cmd_ask_changes(&args[1..])),
        Some("verify-change-query") => exit_with(
            "FAIL",
            change_query_cmd::cmd_verify_change_query(&args[1..]),
        ),
        Some("__mock-rti-mesh") => cmd_mock_rti_mesh(),
        Some("__mock-esp-csi") => cmd_mock_esp_csi(),
        Some("__mock-hackrf") => cmd_mock_hackrf(args.get(1).map_or("", String::as_str)),
        Some(other) => {
            eprintln!("error: unknown command '{other}' (run `seefi --help`)");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::{run_gate_g1_verify, run_self_check};

    #[test]
    fn cli_self_check_succeeds() {
        assert!(run_self_check().is_ok());
    }

    #[test]
    fn cli_gate_g1_verify_succeeds() {
        assert!(run_gate_g1_verify(None).is_ok());
    }
}
