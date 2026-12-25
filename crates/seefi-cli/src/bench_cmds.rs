//! Bench qualification commands: record evidence, then report on it.
//!
//! Each command exits 0 when it produced its report. The verdict is in the report text, because
//! "unqualified" is a valid measurement, not a tool failure.

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Read as _};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use seefi_core::array_phase::audit_phase_csv;
use seefi_core::case_file::Case;
use seefi_core::case_home::{
    HomeCase, export_multi_walkby_csv, generate_front_window_mesh_csv,
    sample_dual_walkby_for_floorplan,
};
use seefi_core::csi::MotionVerdict;
use seefi_core::csi_bench::{
    CsiFreeze, CsiQualifier, CsiSessionHeader, CsiSessionWriter, PrimaryDetector,
    QualificationStatus, RecordedCsiSession, format_qualification, freeze_baselines,
    freeze_primary, parse_holdout_manifest, parse_session_label, read_csi_session,
};
use seefi_core::csi_detectors::{BaselineKind, WindowVerdict};
use seefi_core::csi_fixture::generate_synthetic_csi_bank;
use seefi_core::csi_frame::CsiSession;
use seefi_core::error::CoreError;
use seefi_core::espectre::{
    ESPECTRE_PAUSE_NOTICE, open_espectre_http_stream, stream_espectre_frames,
};
use seefi_core::field_csi::{
    Block, DETECTORS, DetectorSet, Tallies, Tally, parse_3do, parse_blocks, split_in_half,
};
use seefi_core::field_people::{Dataset, PeopleTest, parse_positions_cm};
use seefi_core::field_rti::{FieldConfig, FieldRti, parse_link_frames, parse_scenes};
use seefi_core::fixture::generate_canonical_v1;
use seefi_core::hackrf_bench::{measure_cw, measure_disconnect, measure_linearity};
use seefi_core::home_map::{
    HomeMapRenderConfig, HomePreset, activity_events_to_json, extract_activity_timeline,
    format_activity_log, format_zone_summary, home_floorplan_to_json, parse_home_floorplan_json,
    render_home_map, render_home_summary_png, summarize_zone_activity,
};
use seefi_core::home_test::{
    HomeTestSeal, create_seal, parse_and_validate_receipt, score_sealed_frames,
};
use seefi_core::kraken_doa::{
    KrakenBearing, format_kraken_row, parse_kraken_row, triangulate_kraken,
};
use seefi_core::layout::{
    FOUND_M, LayoutPlan, auto_ring_nodes, plan_layout, plan_layout_with_draws, suggest_node,
    suggest_node_sequential,
};
use seefi_core::live_csi::{CsiStreamLimits, LiveCsiStreamSummary, stream_esp_csi};
use seefi_core::localize::{LocalizationAnchor, solve_ftm_3d};
use seefi_core::motion::{DETECTOR_ID, MotionMonitor};
use seefi_core::npz_csi::{
    encode_npy_i8_2d, encode_npy_u64_1d, encode_stored_npz, looks_like_npz, parse_npz_csi_bytes,
};
use seefi_core::provenance::SourceKind;
use seefi_core::ranging::{RangeEstimate, estimate_range, parse_measurement};
use seefi_core::render::{RenderConfig, encode_apng, render_instrument};
use seefi_core::render3d::Vec3;
use seefi_core::replay::read_paired_replay;
use seefi_core::rti::{RtiRoomGeometry, RtiSolver};
use seefi_core::rti_accuracy::{
    AccuracyAuditor, MAX_OPEN_RMSE_M, parse_truth_csv, simulate_accuracy,
};
use seefi_core::rti_ingest::{
    RtiLinkPacket, for_each_rti_packet, generate_mock_rti_mesh_lines, parse_room_topology_json,
};
use seefi_core::rti_soak::{SoakAuditor, SoakConfig, SoakReport};
use seefi_core::sha256::sha256_hex;
use seefi_core::wifi_advice::{
    analyze_home_wifi, analyze_room_wifi_health, format_home_wifi_report, format_room_wifi_health,
    home_wifi_report_json, parse_wifi_survey_csv, render_home_wifi_map_png, render_home_wifi_png,
    room_wifi_health_json, synthetic_home_wifi_scan, synthetic_home_wifi_survey,
};
use seefi_core::wifi_scan::scan_live_os_wifi;

use crate::parse_flag_value;

type CmdResult = Result<(), String>;

fn text<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

fn unix_now() -> Result<u64, String> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| "system clock is before 1970".to_owned())
}

/// Parse an optional flag, naming the flag when its value is invalid.
pub fn flag<T: std::str::FromStr>(args: &[String], name: &str) -> Result<Option<T>, String> {
    parse_flag_value(args, name)
        .map(|v| v.parse().map_err(|_| format!("invalid {name} '{v}'")))
        .transpose()
}

fn required<'a>(args: &'a [String], name: &str) -> Result<&'a str, String> {
    parse_flag_value(args, name).ok_or_else(|| format!("missing {name}"))
}

/// Arguments that are neither flags nor flag values.
fn positionals(args: &[String]) -> Vec<&String> {
    let mut out = Vec::new();
    let mut iter = args.iter();
    while let Some(a) = iter.next() {
        if a.starts_with("--") {
            let _ = iter.next();
        } else {
            out.push(a);
        }
    }
    out
}

const MAX_TEXT_BYTES: u64 = 16 * 1024 * 1024;
const MAX_RECORDING_BYTES: u64 = 128 * 1024 * 1024;

fn read_bounded_bytes(path: &Path, max_bytes: u64) -> Result<Vec<u8>, String> {
    let file = File::open(path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    if let Ok(meta) = file.metadata()
        && meta.is_file()
        && meta.len() > max_bytes
    {
        return Err(format!(
            "{} is {} bytes (exceeds {max_bytes}-byte limit)",
            path.display(),
            meta.len()
        ));
    }
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    if buf.len() as u64 > max_bytes {
        return Err(format!("{} exceeds {max_bytes}-byte limit", path.display()));
    }
    Ok(buf)
}

fn read_text(path: &Path) -> Result<String, String> {
    let bytes = read_bounded_bytes(path, MAX_TEXT_BYTES)?;
    String::from_utf8(bytes).map_err(|e| format!("failed to read {}: {e}", path.display()))
}

fn create_parent(path: &Path) -> CmdResult {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => fs::create_dir_all(p).map_err(text),
        _ => Ok(()),
    }
}

/// Open `-` as standard input or a path as a file. An ordinary file is a recording, so it is
/// `Replay`; a pipe or a serial device is `Live`.
pub fn open_stream(spec: &str) -> Result<(Box<dyn BufRead>, SourceKind), String> {
    if spec == "-" {
        return Ok((Box::new(BufReader::new(io::stdin())), SourceKind::Live));
    }
    let file = File::open(spec).map_err(|e| format!("failed to open {spec}: {e}"))?;
    let source = if file.metadata().is_ok_and(|m| m.is_file()) {
        SourceKind::Replay
    } else {
        SourceKind::Live
    };
    Ok((Box::new(BufReader::new(file)), source))
}

/// Stream CSI and write a session file. The file only appears once its digest is complete, and
/// an existing file is never overwritten.
pub fn record_csi(
    reader: Box<dyn BufRead>,
    source: SourceKind,
    channel: u16,
    limits: CsiStreamLimits,
    session_id: &str,
    label: &str,
    out: &Path,
) -> Result<LiveCsiStreamSummary, String> {
    if out.exists() {
        return Err(format!("{} already exists", out.display()));
    }
    let header = CsiSessionHeader {
        session_id: session_id.to_owned(),
        source,
        label: parse_session_label(label).map_err(text)?,
        captured_unix_s: match source {
            SourceKind::Live => Some(unix_now()?),
            SourceKind::Replay | SourceKind::Synthetic => None,
        },
    };
    create_parent(out)?;
    let mut partial = out.as_os_str().to_owned();
    partial.push(".partial");
    let partial = PathBuf::from(partial);
    let file = BufWriter::new(File::create(&partial).map_err(text)?);
    let mut writer = CsiSessionWriter::new(file, &header).map_err(text)?;
    let summary =
        stream_esp_csi(reader, source, channel, limits, |f| writer.push(f)).map_err(text)?;
    let digest = writer.finish().map_err(text)?;
    fs::rename(&partial, out).map_err(text)?;
    eprintln!("recorded {} (sha256={digest})", out.display());
    Ok(summary)
}

/// `watch-motion [--source-file <PATH|-> | --espectre <URL>] [--max-seconds <N>]`
pub fn cmd_watch_motion(args: &[String]) -> CmdResult {
    let limits = CsiStreamLimits {
        max_frames: usize::MAX,
        max_seconds: flag(args, "--max-seconds")?,
    };
    let espectre_url = crate::parse_flag_value(args, "--espectre");
    let source = if espectre_url.is_some() {
        SourceKind::Live
    } else {
        let spec = crate::parse_flag_value(args, "--source-file").unwrap_or("-");
        if spec == "-" {
            SourceKind::Live
        } else {
            let file = File::open(spec).map_err(|e| format!("failed to open {spec}: {e}"))?;
            if file.metadata().is_ok_and(|m| m.is_file()) {
                SourceKind::Replay
            } else {
                SourceKind::Live
            }
        }
    };
    println!(
        "SEEFI MOTION WATCH (source={}, detector={DETECTOR_ID}, experimental)",
        source.badge()
    );
    if espectre_url.is_some() {
        println!("{ESPECTRE_PAUSE_NOTICE}");
    }
    println!("Lines appear when the state changes. Fans and people next door count as motion too.");

    let mut shown = None;
    let mut counts = [0u32; 3];
    let mut show = |w: WindowVerdict| {
        let label = w.verdict.display_label();
        let time = format!("{:>9.1} s", w.window_end_ms as f64 / 1_000.0);
        let new = shown.replace(label) != Some(label);
        match w.verdict {
            MotionVerdict::ChangeDetected { score, .. } => {
                counts[0] += 1;
                if new {
                    println!("{time}  {label} (motion share {score:.2})");
                }
            }
            MotionVerdict::NoChangeDetected { score, .. } => {
                counts[1] += 1;
                if new {
                    println!("{time}  {label} (motion share {score:.2})");
                }
            }
            MotionVerdict::Abstain(_) => {
                counts[2] += 1;
                if new {
                    println!("{time}  {label}: too few frames");
                }
            }
        }
    };
    let mut monitor = MotionMonitor::default();
    let frames_read = if let Some(url) = espectre_url {
        let stream =
            open_espectre_http_stream(url, std::time::Duration::from_secs(10)).map_err(text)?;
        let summary = stream_espectre_frames(stream, usize::MAX, |frame, _| {
            monitor.push(&frame).into_iter().for_each(&mut show);
            Ok(())
        })
        .map_err(text)?;
        if summary.sequence_gaps > 0 {
            println!(
                "Warning: {} stream sequence gap(s) ({} missing record(s)).",
                summary.sequence_gaps, summary.missing_records
            );
        }
        summary.frames_read as usize
    } else {
        let spec = crate::parse_flag_value(args, "--source-file").unwrap_or("-");
        if spec != "-" && spec.to_ascii_lowercase().ends_with(".npz") {
            let bytes = read_bounded_bytes(Path::new(spec), MAX_RECORDING_BYTES)?;
            let frames = parse_npz_csi_bytes(&bytes, source).map_err(text)?;
            let count = frames.len();
            for frame in &frames {
                monitor.push(frame).into_iter().for_each(&mut show);
            }
            count
        } else {
            let (reader, _) = open_stream(spec)?;
            let summary = stream_esp_csi(reader, source, 0, limits, |frame| {
                monitor.push(frame).into_iter().for_each(&mut show);
                Ok(())
            })
            .map_err(text)?;
            summary.frames_ingested
        }
    };
    monitor.finish().into_iter().for_each(&mut show);

    let windows: u32 = counts.iter().sum();
    if windows == 0 {
        return Err(format!(
            "nothing to judge: {frames_read} CSI frames were read, and 4 s of them are needed"
        ));
    }
    let share = |n: u32| 100.0 * f64::from(n) / f64::from(windows);
    println!(
        "\nChange detected {:.1}% of the time, unavailable {:.1}%.",
        share(counts[0]),
        share(counts[2])
    );
    println!("No change detected never means the room is empty.");
    Ok(())
}

/// `home-test seal --recording <PATH> --labels <CSV> --out <SEAL.json> --chip <CHIP> --band <BAND> --consent-all-present`
/// `home-test score <SEAL.json> --recording <PATH> --labels <CSV> --out <RECEIPT.json>`
pub fn cmd_home_test(args: &[String]) -> CmdResult {
    match args.first().map(String::as_str) {
        Some("seal") => {
            let sub = &args[1..];
            let rec_path = PathBuf::from(required(sub, "--recording")?);
            let lbl_path = PathBuf::from(required(sub, "--labels")?);
            let out_path = PathBuf::from(required(sub, "--out")?);
            if out_path.exists() {
                return Err(format!(
                    "{} already exists; a seal is never overwritten",
                    out_path.display()
                ));
            }
            let chip = parse_flag_value(sub, "--chip").unwrap_or("esp32-s3");
            let band = parse_flag_value(sub, "--band").unwrap_or("2.4GHz");
            let consent = sub.iter().any(|a| a == "--consent-all-present");
            let rec_bytes = read_bounded_bytes(&rec_path, MAX_RECORDING_BYTES)?;
            let lbl_bytes = read_bounded_bytes(&lbl_path, MAX_TEXT_BYTES)?;
            let seal = create_seal(&rec_bytes, &lbl_bytes, chip, band, consent).map_err(text)?;
            let json = seal.to_json();
            create_parent(&out_path)?;
            fs::write(&out_path, json.as_bytes()).map_err(text)?;
            let seal_hash = sha256_hex(json.as_bytes());
            println!(
                "sealed home test -> {} (seal_sha256={seal_hash}, detector={DETECTOR_ID})",
                out_path.display()
            );
            println!("Post the seal hash before scoring so the test stays blind.");
            Ok(())
        }
        Some("score") => {
            let sub = &args[1..];
            let seal_path = positionals(sub)
                .first()
                .map(PathBuf::from)
                .ok_or_else(|| "missing <SEAL.json> path".to_owned())?;
            let rec_path = PathBuf::from(required(sub, "--recording")?);
            let lbl_path = PathBuf::from(required(sub, "--labels")?);
            let out_path = PathBuf::from(required(sub, "--out")?);
            let mut marker_os = seal_path.as_os_str().to_owned();
            marker_os.push(".scored");
            let marker_path = PathBuf::from(marker_os);
            if marker_path.exists() {
                return Err(format!(
                    "refusing second run: {} already exists (sealed home tests score once)",
                    marker_path.display()
                ));
            }
            if out_path.exists() {
                return Err(format!(
                    "refusing to overwrite existing receipt {}",
                    out_path.display()
                ));
            }
            let seal_bytes = read_bounded_bytes(&seal_path, MAX_TEXT_BYTES)?;
            let seal_text = String::from_utf8(seal_bytes.clone())
                .map_err(|_| "seal is not UTF-8".to_owned())?;
            let seal = HomeTestSeal::from_json(&seal_text).map_err(text)?;
            let rec_bytes = read_bounded_bytes(&rec_path, MAX_RECORDING_BYTES)?;
            let lbl_bytes = read_bounded_bytes(&lbl_path, MAX_TEXT_BYTES)?;
            let frames = if rec_bytes.starts_with(b"SEEFICS1") {
                read_csi_session(&rec_bytes).map_err(text)?.session.frames
            } else if looks_like_npz(&rec_bytes) {
                parse_npz_csi_bytes(&rec_bytes, SourceKind::Replay).map_err(text)?
            } else {
                let mut parsed = Vec::new();
                let limits = CsiStreamLimits {
                    max_frames: usize::MAX,
                    max_seconds: None,
                };
                stream_esp_csi(
                    BufReader::new(rec_bytes.as_slice()),
                    SourceKind::Replay,
                    0,
                    limits,
                    |f| {
                        parsed.push(f.clone());
                        Ok(())
                    },
                )
                .map_err(text)?;
                parsed
            };
            let receipt = score_sealed_frames(&seal, &seal_bytes, &rec_bytes, &lbl_bytes, &frames)
                .map_err(text)?;
            let receipt_json = receipt.to_json();
            create_parent(&out_path)?;
            fs::write(&out_path, receipt_json.as_bytes()).map_err(text)?;
            fs::write(&marker_path, receipt.seal_sha256.as_bytes()).map_err(text)?;
            print!("{receipt_json}");
            println!(
                "wrote score-only receipt -> {} (no raw CSI, timestamps, MACs, or floorplan included)",
                out_path.display()
            );
            Ok(())
        }
        Some("verify-seal") => {
            let sub = &args[1..];
            let seal_path = positionals(sub)
                .first()
                .map(PathBuf::from)
                .ok_or_else(|| "missing <SEAL.json> path".to_owned())?;
            let rec_path = PathBuf::from(required(sub, "--recording")?);
            let lbl_path = PathBuf::from(required(sub, "--labels")?);
            let seal_text = read_text(&seal_path)?;
            let seal = HomeTestSeal::from_json(&seal_text).map_err(text)?;
            let rec_bytes = read_bounded_bytes(&rec_path, MAX_RECORDING_BYTES)?;
            let lbl_bytes = read_bounded_bytes(&lbl_path, MAX_TEXT_BYTES)?;
            let rec_sha = sha256_hex(&rec_bytes);
            let lbl_sha = sha256_hex(&lbl_bytes);
            if rec_sha != seal.recording_sha256 {
                return Err(format!(
                    "recording SHA-256 mismatch (expected {}, got {rec_sha})",
                    seal.recording_sha256
                ));
            }
            if lbl_sha != seal.labels_sha256 {
                return Err(format!(
                    "labels SHA-256 mismatch (expected {}, got {lbl_sha})",
                    seal.labels_sha256
                ));
            }
            println!(
                "PASS: seal integrity verified (chip={}, band={}, detector={})",
                seal.chip, seal.band, seal.detector_id
            );
            Ok(())
        }
        Some("check-receipt") => {
            let sub = &args[1..];
            let rec_path = positionals(sub)
                .first()
                .map(PathBuf::from)
                .ok_or_else(|| "missing <RECEIPT.json> path".to_owned())?;
            let rec_text = read_text(&rec_path)?;
            let receipt = parse_and_validate_receipt(&rec_text).map_err(text)?;
            println!(
                "PASS: privacy-safe receipt verified (detector={}, motion_share={:.2}, empty_share={:.2}, seal_sha256={})",
                receipt.detector_id,
                receipt.motion_alarm_share,
                receipt.empty_alarm_share,
                receipt.seal_sha256
            );
            Ok(())
        }
        _ => Err(
            "usage: seefi home-test <seal|score|verify-seal|check-receipt> (see `seefi --help`)"
                .to_owned(),
        ),
    }
}

fn load_session(path: &Path) -> Result<RecordedCsiSession, String> {
    let bytes = fs::read(path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    read_csi_session(&bytes).map_err(|e| format!("{}: {e}", path.display()))
}

/// `csi-freeze --primary <DETECTOR> --out <FILE> [SESSION...]`
pub fn cmd_csi_freeze(args: &[String]) -> CmdResult {
    let out = PathBuf::from(required(args, "--out")?);
    if out.exists() {
        return Err(format!(
            "{} already exists; a frozen detector is never replaced",
            out.display()
        ));
    }
    let ids = PrimaryDetector::ALL_IDS_HELP;
    let primary = PrimaryDetector::from_id(
        required(args, "--primary")
            .map_err(|e| format!("{e}: choose the one detector the holdout will judge ({ids})"))?,
    )
    .ok_or_else(|| format!("invalid --primary; use one of {ids}"))?;
    let sessions = positionals(args)
        .into_iter()
        .map(|p| load_session(Path::new(p)))
        .collect::<Result<Vec<_>, _>>()?;
    let freeze = freeze_primary(&sessions, primary, unix_now()?).map_err(text)?;
    create_parent(&out)?;
    fs::write(&out, freeze.to_text()).map_err(text)?;
    println!(
        "froze {} (plus {} calibrated comparator(s)) from {} quiet session(s), source={} -> {}",
        primary.id(),
        freeze.baselines.len(),
        sessions.len(),
        freeze.source.badge(),
        out.display()
    );
    Ok(())
}

/// `csi-qualify --frozen <FILE> --manifest <CSV> [--report-out <TXT>]`
pub fn cmd_csi_qualify(args: &[String]) -> CmdResult {
    let freeze =
        CsiFreeze::from_text(&read_text(Path::new(required(args, "--frozen")?))?).map_err(text)?;
    let manifest = PathBuf::from(required(args, "--manifest")?);
    let base = manifest.parent().unwrap_or(Path::new(""));
    let mut qualifier = CsiQualifier::new(freeze);
    for entry in parse_holdout_manifest(&read_text(&manifest)?).map_err(text)? {
        let session = load_session(&base.join(&entry.file))?;
        qualifier.push(&session, entry.onset_ms).map_err(text)?;
    }
    let report = format_qualification(&qualifier.finish());
    print!("{report}");
    if let Some(path) = parse_flag_value(args, "--report-out").map(PathBuf::from) {
        create_parent(&path)?;
        fs::write(&path, &report).map_err(text)?;
    }
    Ok(())
}

fn cw_hz(args: &[String]) -> Result<f64, String> {
    required(args, "--cw-mhz")?
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| v * 1e6)
        .ok_or_else(|| "invalid --cw-mhz".to_owned())
}

fn verdict(source: SourceKind, ok: bool) -> &'static str {
    match (source, ok) {
        (SourceKind::Live, true) => "PASS",
        (SourceKind::Live, false) => "FAIL",
        _ => "REHEARSAL ONLY",
    }
}

fn meta_arg(args: &[String]) -> Result<PathBuf, String> {
    positionals(args)
        .first()
        .map(PathBuf::from)
        .ok_or_else(|| "missing .seefi-meta.json path".to_owned())
}

/// `hackrf-cw <META_JSON> --cw-mhz <F>`
pub fn cmd_hackrf_cw(args: &[String]) -> CmdResult {
    let tl = read_paired_replay(&meta_arg(args)?).map_err(text)?;
    let r = measure_cw(&tl, cw_hz(args)?).map_err(text)?;
    println!(
        "HACKRF CW FREQUENCY CHECK: {} (source={})",
        verdict(r.source, r.within_tolerance()),
        r.source.badge()
    );
    println!(
        "  within +/-1 bin  {}/{} sweeps (bin {:.3} kHz, usable carrier in {})",
        r.within_one_bin,
        r.sweeps,
        r.bin_width_hz as f64 / 1e3,
        r.usable
    );
    if r.usable > 0 {
        println!(
            "  offset           median {:+.3} kHz, worst {:.3} kHz",
            r.median_offset_hz / 1e3,
            r.worst_offset_hz / 1e3
        );
        println!(
            "  carrier          {:.1} dB above the median bin, clipped in {} sweep(s)",
            r.median_snr_db, r.clipped
        );
    }
    println!("  An error smaller than one bin cannot be resolved by this measurement.");
    Ok(())
}

/// `hackrf-linearity <STEPS_CSV> --cw-mhz <F>`, with rows of `input_db,meta_json`.
pub fn cmd_hackrf_linearity(args: &[String]) -> CmdResult {
    let csv = meta_arg(args).map_err(|_| "missing steps CSV (input_db,meta_json)".to_owned())?;
    let base = csv.parent().unwrap_or(Path::new(""));
    let mut recordings = Vec::new();
    for line in read_text(&csv)?.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') || line.starts_with("input_db") {
            continue;
        }
        let (db, meta) = line
            .split_once(',')
            .ok_or_else(|| format!("expected input_db,meta_json but got '{line}'"))?;
        let db = db
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .ok_or_else(|| format!("invalid input_db '{db}'"))?;
        recordings.push((
            db,
            read_paired_replay(&base.join(meta.trim())).map_err(text)?,
        ));
    }
    let r = measure_linearity(&recordings, cw_hz(args)?).map_err(text)?;
    println!("HACKRF STEPPED LINEARITY (source={})", r.source.badge());
    println!("  INPUT dB   LEVEL dBFS (uncal)   ABOVE FLOOR   RESIDUAL");
    for p in &r.points {
        println!(
            "  {:>8.1}   {:>18.2}   {:>8.1} dB   {:>+6.2} dB{}",
            p.input_db,
            p.measured_db,
            p.snr_db,
            p.residual_db,
            if p.in_fit { "" } else { "  (not fitted)" }
        );
    }
    println!(
        "  slope {:.3} dB/dB, worst fitted residual {:.2} dB",
        r.slope, r.worst_residual_db
    );
    println!("  This table does not calibrate absolute power.");
    Ok(())
}

/// `hackrf-disconnect <META_JSON>`
pub fn cmd_hackrf_disconnect(args: &[String]) -> CmdResult {
    let r = measure_disconnect(&read_paired_replay(&meta_arg(args)?).map_err(text)?);
    println!(
        "HACKRF DISCONNECT RECEIPT: {} (source={}, sweeps before unplug={}, disconnect gaps={})",
        verdict(r.source, r.recorded_honestly()),
        r.source.badge(),
        r.sweeps_before,
        r.disconnect_gaps
    );
    Ok(())
}

/// Build the solver for `--room`, or for the default room.
pub fn solver_for(args: &[String]) -> Result<RtiSolver, String> {
    match parse_flag_value(args, "--room") {
        Some(path) => {
            let topo = parse_room_topology_json(&read_text(Path::new(path))?).map_err(text)?;
            RtiSolver::build(topo.room, topo.nodes, 36, 30, 0.14, 0.85, 0.22)
        }
        None => RtiSolver::build_default(RtiRoomGeometry::default()),
    }
    .map_err(text)
}

/// `plan-layout [--room <JSON>] [--compare <JSON>] [--noise-db <DB>] [--suggest]`
pub fn cmd_plan_layout(args: &[String]) -> CmdResult {
    // One second of whole-dB ESP32 reports, averaged as live operation does.
    let noise_db = flag(args, "--noise-db")?.unwrap_or(0.5);
    let solver = solver_for(args)?;
    let plan = plan_layout(solver.room, &solver.nodes, noise_db).map_err(text)?;
    println!("SEEFI LAYOUT PLAN (source=SYNTHETIC: a prediction, not a measurement)");
    println!("  one standing person, {noise_db} dB of noise per link");
    println!(
        "  # found within {FOUND_M} m in 9 of 10 readings   + in at least half   . blind   N node"
    );
    print_plan("this layout", &plan);
    if let Some(path) = parse_flag_value(args, "--compare") {
        let other = parse_room_topology_json(&read_text(Path::new(path))?).map_err(text)?;
        let other = plan_layout(other.room, &other.nodes, noise_db).map_err(text)?;
        print_plan(path, &other);
        print_change(&plan, &other);
    }
    if args.iter().any(|a| a == "--suggest") {
        let (node, better) = suggest_node(&plan, noise_db).map_err(text)?;
        let at = format!(
            "with one more node at x={:.2} m, y={:.2} m",
            node.x_m, node.y_m
        );
        print_plan(&at, &better);
        print_change(&plan, &better);
    }
    println!("\nReal rooms are usually worse than this. A blind spot never means nobody is there.");
    Ok(())
}

fn print_plan(name: &str, plan: &LayoutPlan) {
    let [clear, partial, blind] = plan.shares().map(|s| 100.0 * s);
    println!("\n{name}: {} nodes", plan.nodes.len());
    print!("{}", plan.map());
    println!("  clear {clear:.0}% of the room, partly covered {partial:.0}%, blind {blind:.0}%");
}

fn print_change(from: &LayoutPlan, to: &LayoutPlan) {
    println!(
        "  a person anywhere in the room is found in {:.0}% of readings, against {:.0}% before",
        100.0 * to.mean_found(),
        100.0 * from.mean_found()
    );
}

/// Feed every packet of a mesh log to `push` and return the number of malformed lines.
fn for_each_packet(
    reader: impl BufRead,
    mut push: impl FnMut(RtiLinkPacket) -> Result<(), CoreError>,
) -> Result<usize, String> {
    for_each_rti_packet(reader, |p| push(p).map(|()| true)).map_err(text)
}

fn audit_mesh(
    reader: impl BufRead,
    source: SourceKind,
    solver: RtiSolver,
    cfg: SoakConfig,
) -> Result<(SoakReport, usize), String> {
    let mut auditor = SoakAuditor::new(solver, cfg).map_err(text)?;
    let malformed = for_each_packet(reader, |p| auditor.push(p))?;
    Ok((auditor.finish(source).map_err(text)?, malformed))
}

/// `rti-soak --source-file <PATH|-> [--room <JSON>] [--cycle-hz <F>] [--cal-samples <N>]`
pub fn cmd_rti_soak(args: &[String]) -> CmdResult {
    let mut cfg = SoakConfig::default();
    if let Some(hz) = flag(args, "--cycle-hz")? {
        cfg.cycle_hz = hz;
    }
    if let Some(n) = flag(args, "--cal-samples")? {
        cfg.cal_samples = n;
    }
    let (reader, source) = open_stream(required(args, "--source-file")?)?;
    let (report, malformed) = audit_mesh(reader, source, solver_for(args)?, cfg)?;
    print!("{}", report.format_text());
    println!("  malformed lines {malformed}");
    Ok(())
}

/// `rti-accuracy --source-file <PATH|-> --truth <CSV> [--room <JSON>] [--cal-samples <N>]`, or
/// `rti-accuracy --simulate-noise-db <DB>` to audit the solver on simulated targets.
pub fn cmd_rti_accuracy(args: &[String]) -> CmdResult {
    let solver = solver_for(args)?;
    if let Some(noise) = flag::<f32>(args, "--simulate-noise-db")? {
        if !(0.0..=20.0).contains(&noise) {
            return Err("--simulate-noise-db must be within 0..=20".to_owned());
        }
        let report = simulate_accuracy(&solver, noise, true).map_err(text)?;
        print!("{}", report.format_text());
        return Ok(());
    }
    let truth =
        parse_truth_csv(&read_text(Path::new(required(args, "--truth")?))?).map_err(text)?;
    let (reader, source) = open_stream(required(args, "--source-file")?)?;
    let cal_samples = flag(args, "--cal-samples")?.unwrap_or(50);
    let mut auditor = AccuracyAuditor::new(solver, truth, cal_samples);
    let malformed = for_each_packet(reader, |p| auditor.push(p))?;
    print!("{}", auditor.finish(source).map_err(text)?.format_text());
    println!("  malformed lines {malformed}");
    Ok(())
}

/// `array-phase --source-file <PATH|-> [--recal-min <MIN>]`
pub fn cmd_array_phase(args: &[String]) -> CmdResult {
    let (mut reader, source) = open_stream(required(args, "--source-file")?)?;
    let recal_min = flag(args, "--recal-min")?.unwrap_or(10.0);
    let mut log = String::new();
    reader.read_to_string(&mut log).map_err(text)?;
    let report = audit_phase_csv(&log, source, recal_min).map_err(text)?;
    print!("{}", report.format_text());
    Ok(())
}

/// `kraken-fix <LOG_CSV>... [--freq-hz <HZ>] [--sigma-deg <DEG>]`
pub fn cmd_kraken_fix(args: &[String]) -> CmdResult {
    let freq: Option<u64> = flag(args, "--freq-hz")?;
    let sigma = flag(args, "--sigma-deg")?.unwrap_or(5.0);
    let (mut reports, mut rejected, mut why) = (Vec::new(), 0usize, None);
    for path in positionals(args) {
        for line in read_text(Path::new(path))?
            .lines()
            .filter(|l| !l.trim().is_empty())
        {
            match parse_kraken_row(line) {
                Ok(r) if freq.is_none_or(|f| f == r.freq_hz) => reports.push(r),
                Ok(_) => {}
                Err(e) => {
                    rejected += 1;
                    why.get_or_insert(e);
                }
            }
        }
    }
    if let Some(e) = &why {
        eprintln!("rejected {rejected} row(s); first reason: {e}");
    }
    print_kraken_fix(&reports, sigma)
}

fn print_kraken_fix(reports: &[KrakenBearing], sigma: f64) -> CmdResult {
    let fix = triangulate_kraken(reports, sigma).map_err(text)?;
    println!("KRAKENSDR BEARING FIX (array not qualified; transmitter assumed stationary)");
    for l in &fix.lobs {
        println!(
            "  {:<16} {:>6} report(s)  bearing {:>6.1} deg true  sigma {:.1}  residual {:+.1}",
            l.station_id, l.reports, l.bearing_deg, l.sigma_deg, l.residual_deg
        );
    }
    println!("  position      {:.6}, {:.6}", fix.lat_deg, fix.lon_deg);
    println!(
        "  95% ellipse   {:.0} m x {:.0} m semi-axes",
        fix.local.ellipse_major_m, fix.local.ellipse_minor_m
    );
    if fix.lobs.len() == 2 {
        println!("  Two bearings always cross, so residuals here say nothing about accuracy.");
    }
    Ok(())
}

/// `render-capture <META_JSON> --out <PNG> [--from-ms] [--to-ms] [--frames] [--hold-ms] ...`
pub fn cmd_render_capture(args: &[String]) -> CmdResult {
    let out = PathBuf::from(required(args, "--out")?);
    let tl = read_paired_replay(&meta_arg(args)?).map_err(text)?;
    let from: u64 = flag(args, "--from-ms")?.unwrap_or(6_500);
    let to: u64 = flag(args, "--to-ms")?.unwrap_or(12_000);
    let count: u64 = flag(args, "--frames")?.unwrap_or(12);
    let hold: u16 = flag(args, "--hold-ms")?.unwrap_or(3_000);
    if to <= from || !(2..=240).contains(&count) {
        return Err("need --to-ms after --from-ms and 2..=240 frames".to_owned());
    }
    let step = (to - from) / (count - 1);
    let delay = u16::try_from(step).map_err(|_| "frames are too far apart".to_owned())?;
    let base = RenderConfig {
        width: flag(args, "--width")?.unwrap_or(800),
        height: flag(args, "--height")?.unwrap_or(600),
        cursor_freq_hz: flag::<f64>(args, "--cursor-mhz")?.map(|m| (m * 1e6).round() as u64),
        ..RenderConfig::default()
    };
    let mut frames = Vec::with_capacity(count as usize);
    for i in 0..count {
        // The last frame is the frozen view, so the viewer can read the hop and the gap.
        let cfg = if i + 1 == count {
            RenderConfig {
                freeze_at_ms: Some(to),
                ..base
            }
        } else {
            RenderConfig {
                playhead_ms: Some(from + i * step),
                ..base
            }
        };
        let fb = render_instrument(&tl, cfg).map_err(text)?;
        frames.push((fb, if i + 1 == count { hold } else { delay }));
    }
    let png = encode_apng(&frames).map_err(text)?;
    create_parent(&out)?;
    fs::write(&out, &png).map_err(text)?;
    println!(
        "captured {} ({count} frames in real time, {} bytes, sha256={})",
        out.display(),
        png.len(),
        &sha256_hex(&png)[..16]
    );
    Ok(())
}

fn rehearse_session(s: &CsiSession) -> Result<RecordedCsiSession, String> {
    let mut bytes = Vec::new();
    let header = CsiSessionHeader {
        session_id: s.session_id.clone(),
        source: s.source,
        label: s.label,
        captured_unix_s: None,
    };
    let mut w = CsiSessionWriter::new(&mut bytes, &header).map_err(text)?;
    for f in &s.frames {
        w.push(f).map_err(text)?;
    }
    w.finish().map_err(text)?;
    read_csi_session(&bytes).map_err(text)
}

/// `verify-bench-tools`: run every qualification tool on synthetic input.
pub fn run_verify_bench_tools() -> CmdResult {
    // CSI: record, freeze, reload, and score. Synthetic input must never qualify.
    let bank = generate_synthetic_csi_bank().map_err(text)?;
    let day1 = bank
        .day1_calibration
        .iter()
        .filter(|s| !s.label.is_target_motion())
        .map(rehearse_session)
        .collect::<Result<Vec<_>, _>>()?;
    let freeze = freeze_baselines(&day1, BaselineKind::PageCusum, 0).map_err(text)?;
    let mut qualifier = CsiQualifier::new(CsiFreeze::from_text(&freeze.to_text()).map_err(text)?);
    for s in &bank.day2_holdout {
        qualifier
            .push(&rehearse_session(s)?, s.motion_onset_ms)
            .map_err(text)?;
    }
    let results = qualifier.finish();
    if results.len() != 4
        || results.iter().any(|q| {
            q.status != QualificationStatus::Rehearsal
                || q.report.radial_misses > 0
                || q.report.false_alarm_events > 0
        })
    {
        return Err("CSI rehearsal did not match the Gate G4 suite".to_owned());
    }

    // Also rehearse freezing calibration-free b7-motion-share with no Day-1 sessions.
    let b7_freeze = freeze_primary(&[], PrimaryDetector::MotionShare, 0).map_err(text)?;
    let mut b7_q = CsiQualifier::new(CsiFreeze::from_text(&b7_freeze.to_text()).map_err(text)?);
    for s in &bank.day2_holdout {
        b7_q.push(&rehearse_session(s)?, s.motion_onset_ms)
            .map_err(text)?;
    }
    let b7_results = b7_q.finish();
    if b7_results.len() != 1
        || b7_results[0].detector_id != DETECTOR_ID
        || b7_results[0].status != QualificationStatus::Rehearsal
    {
        return Err("CSI b7-motion-share rehearsal failed".to_owned());
    }

    // HackRF: the steady fixture carrier is strongest in every sweep.
    let (spec, tl) = generate_canonical_v1().map_err(text)?;
    let cw = measure_cw(&tl, spec.steady_carrier_hz as f64).map_err(text)?;
    if !cw.within_tolerance() || verdict(cw.source, true) == "PASS" {
        return Err(format!("CW rehearsal failed: {cw:?}"));
    }

    // RTI: a log this short must be reported as lacking evidence.
    let log = generate_mock_rti_mesh_lines(0.0).map_err(text)?.join("\n");
    let solver = solver_for(&[])?;
    let (soak, malformed) = audit_mesh(
        log.as_bytes(),
        SourceKind::Synthetic,
        solver,
        SoakConfig {
            cycle_hz: 5.0,
            cal_samples: 5,
            ..SoakConfig::default()
        },
    )?;
    if malformed != 0 || soak.missing.is_empty() || soak.status() != "REHEARSAL ONLY" {
        return Err(format!("RTI soak rehearsal failed: {soak:?}"));
    }

    // KrakenSDR: bearings of 90 and 0 degrees cross at a known point.
    let at = |station: &str, lat, lon, bearing| KrakenBearing {
        unix_ms: 0,
        true_bearing_deg: bearing,
        freq_hz: 162_550_000,
        station_id: station.to_owned(),
        lat_deg: lat,
        lon_deg: lon,
    };
    let reports = [at("a", 40.0, -105.01, 90.0), at("b", 39.99, -105.0, 0.0)]
        .iter()
        .map(|r| parse_kraken_row(&format_kraken_row(r, 30.0)))
        .collect::<Result<Vec<_>, _>>()
        .map_err(text)?;
    let fix = triangulate_kraken(&reports, 2.0).map_err(text)?;
    if (fix.lat_deg - 40.0).abs() > 1e-5 || (fix.lon_deg + 105.0).abs() > 1e-5 {
        return Err(format!("KrakenSDR rehearsal failed: {fix:?}"));
    }

    // RTI accuracy: at the noise averaged reports reach, simulated targets must be found.
    let accuracy = simulate_accuracy(&solver_for(&[])?, 0.29, true).map_err(text)?;
    if accuracy.open.missed + accuracy.open.ghosts > 0 || accuracy.open.rmse_m > MAX_OPEN_RMSE_M {
        return Err(format!("RTI accuracy rehearsal failed: {accuracy:?}"));
    }

    // Array phase: a two-hour log drifting 0.1 deg per minute stays inside the limit.
    let log: String = (0..720)
        .map(|i| format!("{},0,{}\n", i * 10_000, f64::from(i) / 60.0))
        .collect();
    let phase = audit_phase_csv(&log, SourceKind::Synthetic, 10.0).map_err(text)?;
    if !phase.failures.is_empty() || !phase.missing.is_empty() {
        return Err(format!("array phase rehearsal failed: {phase:?}"));
    }

    println!(
        "PASS: bench tools rehearsed on synthetic input (CSI freeze/holdout x{}, HackRF CW {}/{} sweeps, RTI soak, simulated RTI RMSE {:.2} m, array phase, KrakenSDR fix); no hardware was qualified",
        results.len(),
        cw.within_one_bin,
        cw.sweeps,
        accuracy.open.rmse_m
    );
    Ok(())
}

/// `field-rti <DATASET_DIR> [--metric rss|first-path] [--average <N>]`
pub fn cmd_field_rti(args: &[String]) -> CmdResult {
    let root = positionals(args)
        .first()
        .map(PathBuf::from)
        .ok_or_else(|| "missing dataset directory".to_owned())?;
    let suffix = match parse_flag_value(args, "--metric").unwrap_or("rss") {
        "rss" => "rsl",
        "first-path" => "fsl",
        other => return Err(format!("invalid --metric '{other}' (rss or first-path)")),
    };
    let average = flag(args, "--average")?.unwrap_or(20);
    let places = root.join("data/localization");
    let read = |p: PathBuf| parse_link_frames(&read_text(&p)?).map_err(text);
    let calibration = read(places.join(format!(
        "common_calibration/calibration_{suffix}_packets.csv"
    )))?;
    let scenes =
        parse_scenes(&read_text(&root.join("metadata/target_positions.csv"))?).map_err(text)?;
    println!("SEEFI RTI ON PUBLISHED MEASUREMENTS (source=REPLAY, recorded by others)");
    println!("  metric {suffix}, {average} frame(s) per image, default solver settings");
    for (name, noise_aware) in [("measured noise", true), ("nominal threshold", false)] {
        let cfg = FieldConfig {
            average,
            noise_aware,
        };
        let field = FieldRti::new(calibration.clone(), cfg).map_err(text)?;
        let mut results = Vec::new();
        for scene in &scenes {
            let group = match scene.targets.len() {
                1 => "one_target",
                2 => "two_targets",
                _ => "three_targets",
            };
            let frames = read(
                places
                    .join(group)
                    .join(&scene.id)
                    .join(format!("measurement_{suffix}_packets.csv")),
            )?;
            results.push(field.run(scene, &frames).map_err(text)?);
        }
        println!("\n{name}");
        print!("{}", field.report(results).map_err(text)?.format_text());
        if noise_aware {
            let predicted = scenes
                .iter()
                .map(|s| field.run(s, &field.predict(s, 200)))
                .collect::<Result<Vec<_>, _>>()
                .map_err(text)?;
            println!("\npredicted for the same scenes by the layout planner (SYNTHETIC)");
            print!("{}", field.report(predicted).map_err(text)?.format_text());
        }
    }
    Ok(())
}

/// Extra distance the two nRF54L15 boards add, read off the 1 m and 2 m recordings in sight.
const CS_OFFSET_M: f64 = 0.7;

/// One recording of the Bluetooth Channel Sounding dataset, reduced to its distances.
struct Ranged {
    name: String,
    folder: String,
    /// Surveyed positions of the initiator and the reflector. Outdoors only the distance is known.
    ends: Option<[[f64; 3]; 2]>,
    truth_m: f64,
    estimates: Vec<RangeEstimate>,
    unavailable: usize,
}

impl Ranged {
    fn median(&self, pick: impl Fn(&RangeEstimate) -> f64) -> Option<f64> {
        let mut v: Vec<f64> = self.estimates.iter().map(pick).collect();
        v.sort_by(f64::total_cmp);
        v.get(v.len() / 2).copied()
    }
}

/// `field-ranging <DATASET_DIR> [--folder <NAME>] [--offset-m <M>]`: distances from the phase of
/// Bluetooth tones, against surveyed positions.
pub fn cmd_field_ranging(args: &[String]) -> CmdResult {
    let root = positionals(args)
        .first()
        .map(PathBuf::from)
        .ok_or_else(|| "missing dataset directory".to_owned())?;
    let offset = flag(args, "--offset-m")?.unwrap_or(CS_OFFSET_M);
    let only = parse_flag_value(args, "--folder");
    let mut jobs = Vec::new();
    for list in ["mapping.csv", "outdoor_mapping.csv"] {
        for line in read_text(&root.join(list))?.lines().skip(1) {
            let cells: Vec<&str> = line.trim().split(',').collect();
            let name = cells[0].replace('\\', "/");
            let folder = name.rsplit_once('/').map_or("", |(f, _)| f).to_owned();
            if name.is_empty() || only.is_some_and(|o| folder.split('/').next() != Some(o)) {
                continue;
            }
            let mm = cells[1..]
                .iter()
                .map(|c| c.parse::<f64>().map(|v| v / 1000.0))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("{list}: {name}: {e}"))?;
            let (ends, truth_m) = match *mm.as_slice() {
                [d] => (None, d),
                [ax, ay, az, bx, by, bz, _count] => {
                    let d = (ax - bx).hypot(ay - by).hypot(az - bz);
                    (Some([[ax, ay, az], [bx, by, bz]]), d)
                }
                _ => return Err(format!("{list}: {name}: unexpected number of columns")),
            };
            jobs.push((name, folder, ends, truth_m));
        }
    }
    let run = |(name, folder, ends, truth_m): &(String, String, _, f64)| {
        let mut out = Ranged {
            name: name.clone(),
            folder: folder.clone(),
            ends: *ends,
            truth_m: *truth_m,
            estimates: Vec::new(),
            unavailable: 0,
        };
        for line in read_text(&root.join(name))?.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let tones = parse_measurement(line).map_err(|e| format!("{name}: {e}"))?;
            match estimate_range(&tones, offset) {
                Some(r) => out.estimates.push(r),
                None => out.unavailable += 1,
            }
        }
        Ok::<_, String>(out)
    };
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
    let share = jobs.len().div_ceil(threads).max(1);
    let results = std::thread::scope(|s| {
        let parts: Vec<_> = jobs
            .chunks(share)
            .map(|part| s.spawn(move || part.iter().map(run).collect::<Result<Vec<_>, _>>()))
            .collect();
        let mut all = Vec::new();
        for part in parts {
            all.extend(part.join().map_err(|_| "a worker stopped".to_owned())??);
        }
        Ok::<_, String>(all)
    })?;

    println!("SEEFI RANGING ON PUBLISHED BLUETOOTH TONES (source=REPLAY, recorded by others)");
    println!(
        "  offset {offset:.2} m; error is the median of one recording; 2s = twice the stated deviation"
    );
    println!(
        "\n{:<24}{:>6}{:>9}{:>8}{:>11}{:>9}{:>9}{:>9}",
        "folder", "files", "median", "worst", "strongest", "in 1s", "in 2s", "no answer"
    );
    let mut folders: Vec<&str> = results.iter().map(|r| r.folder.as_str()).collect();
    folders.dedup();
    let is = |r: &Ranged, tag: &str| r.folder.split('/').any(|p| p == tag);
    type Pick<'a> = Box<dyn Fn(&Ranged) -> bool + 'a>;
    let mut groups: Vec<(&str, Pick)> = Vec::new();
    for f in folders {
        groups.push((f, Box::new(move |r| r.folder == f)));
    }
    // `distance` was used to design the method, and `channel_map` leaves out channels on purpose.
    let test = move |r: &Ranged| !is(r, "distance") && !is(r, "channel_map");
    groups.push(("TEST in sight", Box::new(move |r| test(r) && is(r, "LOS"))));
    groups.push((
        "TEST obstructed",
        Box::new(move |r| test(r) && is(r, "NLOS")),
    ));
    groups.push(("TEST outdoors", Box::new(move |r| is(r, "outdoor"))));
    for (name, pick) in &groups {
        let rows: Vec<&Ranged> = results.iter().filter(|r| pick(r)).collect();
        let errors = |f: fn(&RangeEstimate) -> f64| {
            let mut e: Vec<f64> = rows
                .iter()
                .filter_map(|r| Some((r.median(f)? - r.truth_m).abs()))
                .collect();
            e.sort_by(f64::total_cmp);
            e
        };
        let (first, strongest) = (errors(|r| r.distance_m), errors(|r| r.strongest_m));
        let all: Vec<f64> = rows
            .iter()
            .flat_map(|r| {
                r.estimates
                    .iter()
                    .map(|e| (e.distance_m - r.truth_m).abs() / e.sigma_m)
            })
            .collect();
        let missing: usize = rows.iter().map(|r| r.unavailable).sum();
        let Some(worst) = first.last() else {
            if !rows.is_empty() {
                println!(
                    "{name:<24}{:>6}  no answer for any of {missing} measurements",
                    rows.len()
                );
            }
            continue;
        };
        let within = |k: f64| {
            100.0 * all.iter().filter(|v| **v <= k).count() as f64 / all.len().max(1) as f64
        };
        println!(
            "{name:<24}{:>6}{:>7.2} m{worst:>6.1} m{:>9.2} m{:>8.1}%{:>8.1}%{:>8.1}%",
            rows.len(),
            first[first.len() / 2],
            strongest[strongest.len() / 2],
            within(1.0),
            within(2.0),
            100.0 * missing as f64 / (all.len() + missing).max(1) as f64
        );
    }
    if args.iter().any(|a| a == "--files") {
        println!();
        for r in &results {
            let (d, s) = (r.median(|e| e.distance_m), r.median(|e| e.sigma_m));
            match (d, s) {
                (Some(d), Some(s)) => println!(
                    "{:<44} true {:6.2}  found {d:6.2} +/- {s:.2} m",
                    r.name, r.truth_m
                ),
                _ => println!("{:<44} true {:6.2}  no answer", r.name, r.truth_m),
            }
        }
    }
    position_from_ranges(&results).map_err(text)?;
    println!("\nThis is a replay of other people's boards. It qualifies no hardware.");
    Ok(())
}

/// Find the initiator from its distances to the reflectors of one folder. The reflectors stand in
/// one line, so only the position along that line (X) can be known.
fn position_from_ranges(results: &[Ranged]) -> Result<(), CoreError> {
    for folder in [
        "distance/LOS",
        "distance/NLOS",
        "distance_2/LOS",
        "distance_2/NLOS",
    ] {
        let mut anchors = Vec::new();
        let (mut ranges, mut sigmas) = (Vec::new(), Vec::new());
        let mut truth = 0.0;
        // The solver starts in the middle of the room, so center it on the reflectors.
        let near: Vec<_> = results.iter().filter(|r| r.folder == folder).collect();
        let xs = || near.iter().filter_map(|r| r.ends).map(|e| e[1][0]);
        let (lo, hi) = (xs().fold(f64::MAX, f64::min), xs().fold(f64::MIN, f64::max));
        let middle = f64::midpoint(lo, hi);
        for r in &near {
            let (Some([a, b]), Some(d), Some(s)) =
                (r.ends, r.median(|e| e.distance_m), r.median(|e| e.sigma_m))
            else {
                continue;
            };
            truth = a[0] - middle;
            anchors.push(LocalizationAnchor {
                label: "reflector",
                pos: Vec3::new((b[0] - middle) as f32, b[1] as f32, b[2] as f32),
                is_uca_array: false,
            });
            ranges.push(d as f32);
            sigmas.push(s as f32);
        }
        if anchors.len() < 4 {
            continue;
        }
        let room = RtiRoomGeometry {
            width_m: 60.0,
            depth_m: 10.0,
            height_m: 4.0,
            ..RtiRoomGeometry::default()
        };
        let solve = |s: &[f32]| solve_ftm_3d(&anchors, &ranges, s, room);
        let (p, axes, radii) = solve(&sigmas)?;
        let (even, ..) = solve(&vec![1.0; sigmas.len()])?;
        // Half-width of the 95% region along X, for one coordinate instead of three.
        let half: f64 = axes
            .iter()
            .zip(radii)
            .map(|(a, r)| f64::from(a.x * r).powi(2))
            .sum::<f64>()
            .sqrt()
            * (3.841_f64 / 7.815).sqrt();
        println!(
            "\nposition along the hall from {} distances ({folder}): off by {:.2} m, stated 95% +/- {half:.2} m; {:.2} m if all distances count the same",
            anchors.len(),
            (f64::from(p.x) - truth).abs(),
            (f64::from(even.x) - truth).abs(),
        );
    }
    Ok(())
}

/// Sessions of each room in recording order, then the corridor takes of the demo room.
const CSI_ROOMS: [(&[&str], &[&str]); 3] = [
    (
        &[
            "s01_home", "s02_home", "s03_home", "s04_home", "s05_home", "s06_home",
        ],
        &[],
    ),
    (
        &[
            "s07_demo",
            "s08_demo",
            "s09_demo",
            "s10_demo",
            "s11_demo",
            "s12_demo",
            "s13_demo",
            "test/s17_demo",
        ],
        &["empty/e01", "empty/e02", "empty/e03"],
    ),
    (&["test/s14_room2", "test/s15_room2", "test/s16_room2"], &[]),
];

/// `field-csi <DATASET_DIR>`: the ESP32-S3 presence recordings, 3DO if the folder has `d1`, or
/// Wallhack1.8k if it has `LOS`.
pub fn cmd_field_csi(args: &[String]) -> CmdResult {
    let root = positionals(args)
        .first()
        .map(PathBuf::from)
        .ok_or_else(|| "missing dataset directory".to_owned())?;
    println!("SEEFI CSI DETECTORS ON PUBLISHED RECORDINGS (source=REPLAY, recorded by others)");
    println!(
        "b7-motion-share was designed with these recordings in view: this is not a test of it."
    );
    if root.join("d1").is_dir() {
        field_csi_3do(&root)?;
    } else if root.join("LOS").is_dir() {
        field_csi_wallhack(&root)?;
    } else {
        field_csi_presence(&root.join("data/presence"))?;
    }
    println!("\nNo change detected never means the room is empty.");
    Ok(())
}

fn field_csi_presence(root: &Path) -> CmdResult {
    let load = |names: &[&str], corridor: bool| -> Result<Vec<Block>, String> {
        let mut blocks = Vec::new();
        for name in names {
            let csv = read_text(&root.join(format!("{name}.csv")))?;
            blocks.extend(parse_blocks(name, &csv, corridor).map_err(text)?);
        }
        Ok(blocks)
    };
    let (mut own, mut lowered) = (Tallies::default(), Tallies::default());
    for (sessions, corridor) in CSI_ROOMS {
        let (first, later) = sessions.split_at(sessions.len() / 2);
        let set = DetectorSet::calibrate(&load(first, false)?).map_err(text)?;
        let set_lowered = set.clone().with_guard(10.0, 500.0);
        for block in load(later, false)?.iter().chain(&load(corridor, true)?) {
            own.add(block.truth, set.score(block));
            lowered.add(block.truth, set_lowered.score(block));
        }
    }
    println!("\nSeeFi's own 100 Hz guard (b7 has its own rule and no calibration)");
    print!("{}", own.format());
    println!("\nguard of b1-b4 lowered to 10 Hz for this 20 Hz recording");
    print!("{}", lowered.format());
    Ok(())
}

fn load_3do(path: &Path, name: &str, shown: &str) -> Result<Block, String> {
    let (block, damaged) =
        parse_3do(name, &read_text(path)?).map_err(|e| format!("{shown}: {e}"))?;
    if damaged > 0 {
        println!("  {shown}  skipped {damaged} damaged frames");
    }
    Ok(block)
}

fn percent_row(scores: &[Tally; DETECTORS]) -> String {
    scores
        .iter()
        .map(|t| format!("{:>8.1}", t.alarm_percent()))
        .collect()
}

/// Score Wallhack1.8k by the rule published before it was opened (docs/field-evidence.md).
fn field_csi_wallhack(root: &Path) -> CmdResult {
    let mut tallies = [Tallies::default(); 2];
    println!("\nTime in alarm per recording, calibrated on the first half of b1, own guards (%)");
    println!("  RECORDING             b1      b2      b3      b4      b7");
    for setup in ["LOS/BQ", "LOS/PIFA", "NLOS/BQ", "NLOS/PIFA"] {
        let load = |name: &str| {
            let path = root.join(setup).join(format!("{name}.csv"));
            load_3do(&path, name, &format!("{setup}/{name}"))
        };
        let [quiet, empty] = split_in_half(load("b1")?);
        let own = DetectorSet::calibrate(&[quiet]).map_err(text)?;
        let sets = [own.clone(), own.with_guard(10.0, 500.0)];
        let mut score = |name: &str, block: &Block| {
            for (i, (set, tally)) in sets.iter().zip(&mut tallies).enumerate() {
                let scores = set.score(block);
                tally.add(block.truth, scores);
                if i == 0 {
                    println!(
                        "  {:<14}{}",
                        format!("{setup}/{name}"),
                        percent_row(&scores)
                    );
                }
            }
        };
        score("b1", &empty);
        for name in [
            "w1", "w2", "w3", "w4", "w5", "ww1", "ww2", "ww3", "ww4", "ww5",
        ] {
            if root.join(setup).join(format!("{name}.csv")).is_file() {
                score(name, &load(name)?);
            } else {
                println!("  {setup}/{name}  not in the dataset");
            }
        }
    }
    for (guard, tally) in ["Own guards", "Guard of b1-b4 lowered to 10 Hz"]
        .into_iter()
        .zip(&tallies)
    {
        println!("\n{guard}");
        print!("{}", tally.format());
    }
    Ok(())
}

/// Score 3DO by the rule published before the dataset was opened (docs/field-evidence.md).
fn field_csi_3do(root: &Path) -> CmdResult {
    const PER_DAY: [&str; 17] = [
        "b2", "b3", "w1", "w2", "w3", "w4", "w5", "s1", "s2", "s3", "s4", "s5", "l1", "l2", "l3",
        "l4", "l5",
    ];
    let load = |day: &str, name: &str| {
        load_3do(
            &root.join(day).join(name).join("csiposreg.csv"),
            name,
            &format!("{day}/{name}"),
        )
    };
    let calibrate = |day: &str| -> Result<[DetectorSet; 2], String> {
        let own = DetectorSet::calibrate(&[load(day, "b1")?]).map_err(text)?;
        Ok([own.clone(), own.with_guard(10.0, 500.0)])
    };
    let day_one = calibrate("d1")?;
    // Same-day calibration, then day-one calibration; each with both guards.
    let mut tallies = [[Tallies::default(); 2]; 2];
    println!("\nTime in alarm per recording, calibrated on b1 of the same day, own guards (%)");
    println!("  RECORDING      b1      b2      b3      b4      b7");
    for day in ["d1", "d2", "d3"] {
        let same_day = calibrate(day)?;
        for name in PER_DAY {
            if !root.join(day).join(name).is_dir() {
                println!("  {day}/{name}    not in the dataset");
                continue;
            }
            let block = load(day, name)?;
            for (sets, by_guard) in [&same_day, &day_one].into_iter().zip(&mut tallies) {
                for (i, (set, tally)) in sets.iter().zip(by_guard).enumerate() {
                    let scores = set.score(&block);
                    tally.add(block.truth, scores);
                    if i == 0 && std::ptr::eq(sets, &same_day) {
                        println!("  {day}/{name}  {}", percent_row(&scores));
                    }
                }
            }
        }
    }
    let titles = ["same day (primary)", "day one only (secondary)"];
    for (title, by_guard) in titles.into_iter().zip(&tallies) {
        for (guard, tally) in ["own guards", "guard of b1-b4 lowered to 10 Hz"]
            .into_iter()
            .zip(by_guard)
        {
            println!("\nCalibrated on {title}, {guard}");
            print!("{}", tally.format());
        }
    }
    Ok(())
}

/// Folders inside `dir`, sorted by name.
fn folders(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let list = fs::read_dir(dir).map_err(|e| format!("failed to read {}: {e}", dir.display()))?;
    let mut out: Vec<PathBuf> = list
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    out.sort();
    Ok(out)
}

fn read_uwb_people(root: &Path, suffix: &str) -> Result<Dataset, String> {
    let places = root.join("data/localization");
    let read = |p: PathBuf| parse_link_frames(&read_text(&p)?).map_err(text);
    let empty = read(places.join(format!(
        "common_calibration/calibration_{suffix}_packets.csv"
    )))?;
    let scenes = parse_scenes(&read_text(&root.join("metadata/target_positions.csv"))?);
    let scenes = scenes
        .map_err(text)?
        .into_iter()
        .map(|scene| {
            let group = match scene.targets.len() {
                1 => "one_target",
                2 => "two_targets",
                _ => "three_targets",
            };
            let folder = places.join(group).join(&scene.id);
            let frames = read(folder.join(format!("measurement_{suffix}_packets.csv")))?;
            Ok((scene, frames))
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(Dataset::from_uwb(&empty, &scenes))
}

fn read_utah_people(root: &Path) -> Result<Dataset, String> {
    let read = |p: PathBuf| {
        let bytes = fs::read(&p);
        bytes.map_err(|e| format!("failed to read {}: {e}", p.display()))
    };
    let nodes = read(root.join("RFsensorLocsMt.mat"))?;
    let mut data = Dataset::default();
    for folder in folders(root)? {
        let name = folder.file_name().unwrap_or_default().to_string_lossy();
        if name.starts_with("test_") {
            data.add_utah(
                &name,
                &nodes,
                &read(folder.join("rss_calibration.mat"))?,
                &read(folder.join("rss_test.mat"))?,
                &read(folder.join("targets_coordinates.mat"))?,
            )
            .map_err(|e| format!("{name}: {e}"))?;
        }
    }
    Ok(data)
}

fn read_antwerp_people(root: &Path) -> Result<Dataset, String> {
    let places = |name: &str| parse_positions_cm(&read_text(&root.join(name))?).map_err(text);
    let nodes = places("node_locations.csv")?;
    let positions = places("cone_locations.csv")?;
    let folder = root.join("db_exports");
    let list = fs::read_dir(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    // Files are called 433_p1_10s_pos4-0.json. Everything before the position is one session.
    let mut sessions: std::collections::BTreeMap<String, Vec<(usize, String)>> =
        std::collections::BTreeMap::new();
    for path in list.filter_map(|e| e.ok().map(|e| e.path())) {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let parts = name
            .strip_suffix("-0.json")
            .and_then(|n| n.rsplit_once("_pos"))
            .and_then(|(session, n)| Some((session.to_owned(), n.parse().ok()?)));
        if let Some((session, position)) = parts {
            let entry = sessions.entry(session).or_default();
            entry.push((position, read_text(&path)?));
        }
    }
    let mut data = Dataset::default();
    for (session, mut files) in sessions {
        files.sort_by_key(|f| f.0);
        data.add_antwerp(&session, &nodes, &positions, &files)
            .map_err(|e| format!("{session}: {e}"))?;
    }
    Ok(data)
}

/// Test the people finder on a published dataset with several people.
pub fn cmd_field_people(args: &[String]) -> CmdResult {
    let root = positionals(args)
        .first()
        .map(PathBuf::from)
        .ok_or_else(|| "missing dataset directory".to_owned())?;
    let suffix = match parse_flag_value(args, "--metric").unwrap_or("rss") {
        "rss" => "rsl",
        "first-path" => "fsl",
        other => return Err(format!("invalid --metric '{other}' (rss or first-path)")),
    };
    let test = PeopleTest {
        average: flag(args, "--average")?.unwrap_or(1),
        readings: flag(args, "--readings")?.unwrap_or(100),
    };
    let mut data = if root.join("RFsensorLocsMt.mat").is_file() {
        read_utah_people(&root)?
    } else if root.join("node_locations.csv").is_file() {
        read_antwerp_people(&root)?
    } else {
        read_uwb_people(&root, suffix)?
    };
    if let Some(start) = parse_flag_value(args, "--only") {
        data.recordings.retain(|r| r.name.starts_with(start));
    }
    println!("SEEFI PEOPLE FINDER ON PUBLISHED MEASUREMENTS (source=REPLAY, recorded by others)");
    println!(
        "  {} recordings, up to {} readings each, {} cycle(s) per reading",
        data.recordings.len(),
        test.readings,
        test.average
    );
    print!("{}", data.run(test).map_err(text)?.format_text());
    Ok(())
}

/// Draw the recording of "Who killed movie night?" at the moment the culprit is in the picture.
pub fn cmd_case(args: &[String]) -> CmdResult {
    if !args.iter().any(|a| a == "--out") {
        println!("CASE 001: WHO KILLED MOVIE NIGHT?\n");
        println!("{}\n", Case::open().map_err(text)?.0.scene().text);
        println!("Solve it in the browser viewer (seefi-viewer.html, button 'Solve a case'):");
        println!("  https://github.com/pueo-labs/SeeFi/releases/latest");
        println!("Or draw the evidence: seefi case --out <PNG>");
        return Ok(());
    }
    let out = required(args, "--out")?;
    let config = RenderConfig {
        width: 1280,
        height: 720,
        playhead_ms: Some(129_500),
        ..RenderConfig::default()
    };
    let image = render_instrument(&Case::open().map_err(text)?.1, config).map_err(text)?;
    create_parent(Path::new(out))?;
    fs::write(out, image.to_png_bytes()).map_err(|e| format!("failed to write {out}: {e}"))?;
    println!("wrote {out} (source=SYNTHETIC, staged for the case)");
    Ok(())
}

/// `home-wifi [--synthetic] [--watch] [--interval-s <N>] [--iterations <N>] [--json] [--out <PNG>]`
pub fn cmd_home_wifi(args: &[String]) -> CmdResult {
    let use_synth = args.iter().any(|a| a == "--synthetic");
    let as_json = args.iter().any(|a| a == "--json");
    let watch = args.iter().any(|a| a == "--watch");
    let interval_s: u64 = parse_flag_value(args, "--interval-s")
        .unwrap_or("3")
        .parse()
        .map_err(|_| "invalid --interval-s value".to_owned())?;
    if !(1..=3_600).contains(&interval_s) {
        return Err("invalid --interval-s value (expected 1..=3600)".to_owned());
    }
    let max_iters: Option<usize> = parse_flag_value(args, "--iterations")
        .map(|s| s.parse::<usize>())
        .transpose()
        .map_err(|_| "invalid --iterations value".to_owned())?;
    if let Some(m) = max_iters
        && !(1..=100_000).contains(&m)
    {
        return Err("invalid --iterations value (expected 1..=100000)".to_owned());
    }
    let salt = unix_now()?.wrapping_mul(0x9E37_79B9_7F4A_7C15);

    let sample_once = || -> Result<seefi_core::wifi_advice::HomeWifiReport, String> {
        let obs = if use_synth {
            synthetic_home_wifi_scan()
        } else {
            scan_live_os_wifi(salt, false).map_err(text)?.1
        };
        Ok(analyze_home_wifi(&obs))
    };

    if watch {
        let mut iter = 0usize;
        loop {
            iter += 1;
            let report = sample_once()?;
            if as_json {
                print!("{}", home_wifi_report_json(&report));
            } else {
                println!("--- scan #{iter} (interval={interval_s}s) ---");
                print!("{}", format_home_wifi_report(&report));
                let max_24 = report
                    .band_24
                    .iter()
                    .map(|c| c.load_score)
                    .fold(1.0_f32, f32::max);
                println!("  2.4 GHz load:");
                for ch in [1u16, 6, 11] {
                    let score = report
                        .band_24
                        .iter()
                        .find(|c| c.channel == ch)
                        .map_or(0.0, |c| c.load_score);
                    let bars = ((score / max_24) * 20.0).round() as usize;
                    let pick = if ch == report.best_24_channel {
                        " <- pick"
                    } else {
                        ""
                    };
                    println!("    ch {:>2}: [{:<20}]{pick}", ch, "#".repeat(bars));
                }
            }
            if max_iters.is_some_and(|m| iter >= m) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_secs(interval_s.max(1)));
        }
        return Ok(());
    }

    let report = sample_once()?;
    if as_json {
        print!("{}", home_wifi_report_json(&report));
    } else {
        print!("{}", format_home_wifi_report(&report));
    }
    if let Some(out) = parse_flag_value(args, "--out") {
        let png = render_home_wifi_png(
            &report,
            1000,
            620,
            seefi_core::palette::PaletteKind::RadioLight,
        )
        .map_err(text)?;
        create_parent(Path::new(out))?;
        fs::write(out, &png).map_err(|e| format!("failed to write {out}: {e}"))?;
        println!(
            "wrote {out} ({} bytes, source={})",
            png.len(),
            if use_synth { "SYNTHETIC" } else { "LIVE" }
        );
    }
    Ok(())
}

/// `wifi-map [<SURVEY_CSV> | --demo] [--room <JSON>] [--out <PNG>] [--json]`
pub fn cmd_wifi_map(args: &[String]) -> CmdResult {
    let use_demo = args.iter().any(|a| a == "--demo");
    let as_json = args.iter().any(|a| a == "--json");
    let fp = match parse_flag_value(args, "--room") {
        Some(path) => parse_home_floorplan_json(&read_text(Path::new(path))?).map_err(text)?,
        None => HomePreset::RanchHome.floorplan(),
    };
    let (pts, source) = if use_demo {
        (synthetic_home_wifi_survey(&fp), SourceKind::Synthetic)
    } else {
        let pos = positionals(args);
        let csv_path = pos
            .first()
            .ok_or_else(|| "pass a <SURVEY_CSV> path or --demo".to_owned())?;
        let csv = read_text(Path::new(csv_path))?;
        (
            parse_wifi_survey_csv(&csv).map_err(text)?,
            SourceKind::Replay,
        )
    };
    let health = analyze_room_wifi_health(&fp, &pts);
    if as_json {
        println!("{}", room_wifi_health_json(&health));
    } else {
        print!("{}", format_room_wifi_health(&health));
    }
    if let Some(out) = parse_flag_value(args, "--out") {
        let png = render_home_wifi_map_png(
            &fp,
            &pts,
            &health,
            1280,
            720,
            seefi_core::palette::PaletteKind::RadioLight,
            source,
        )
        .map_err(text)?;
        create_parent(Path::new(out))?;
        fs::write(out, &png).map_err(|e| format!("failed to write {out}: {e}"))?;
        println!(
            "wrote {out} ({} bytes, {} spot(s), source={})",
            png.len(),
            pts.len(),
            source.badge()
        );
    }
    Ok(())
}

/// `room-demo [--preset ranch-home|apartment|lab-room] --mesh-out <CSV> --room-out <JSON>`
pub fn cmd_room_demo(args: &[String]) -> CmdResult {
    let preset_name = parse_flag_value(args, "--preset").unwrap_or("ranch-home");
    let preset = HomePreset::from_id(preset_name).ok_or_else(|| {
        format!("unknown --preset '{preset_name}' (use ranch-home, apartment, or lab-room)")
    })?;
    let fp = preset.floorplan();
    let mesh_out = required(args, "--mesh-out")?;
    let room_out = required(args, "--room-out")?;
    let csv = match preset {
        HomePreset::RanchHome => generate_front_window_mesh_csv().map_err(text)?,
        HomePreset::Apartment | HomePreset::LabRoom => {
            export_multi_walkby_csv(&fp, &sample_dual_walkby_for_floorplan(&fp)).map_err(text)?
        }
    };
    let room_json = home_floorplan_to_json(&fp);
    create_parent(Path::new(mesh_out))?;
    create_parent(Path::new(room_out))?;
    fs::write(mesh_out, csv.as_bytes()).map_err(text)?;
    fs::write(room_out, room_json.as_bytes()).map_err(text)?;
    println!(
        "wrote synthetic {} demo -> {mesh_out} ({} lines) and {room_out}",
        preset.id(),
        csv.lines().count()
    );
    println!("Try: seefi-ui --live-rti {mesh_out} --room {room_out}");
    println!("Or:  seefi room-replay {mesh_out} --room {room_out} --out summary.png");
    Ok(())
}

/// `room-replay <MESH_CSV> [--room <JSON>] [--out <PNG>] [--at-s <SEC>] [--apng <FILE>] [--json]`
pub fn cmd_room_replay(args: &[String]) -> CmdResult {
    let mesh_path = positionals(args)
        .first()
        .map(PathBuf::from)
        .ok_or_else(|| "missing <MESH_CSV> path".to_owned())?;
    let fp = match parse_flag_value(args, "--room") {
        Some(path) => parse_home_floorplan_json(&read_text(Path::new(path))?).map_err(text)?,
        None => HomePreset::RanchHome.floorplan(),
    };
    let solver =
        RtiSolver::build(fp.room, fp.nodes.clone(), 36, 30, 0.14, 0.85, 0.22).map_err(text)?;
    let total_links = solver.links.len();
    let mut tracker = seefi_core::rti_ingest::RtiMeshTracker::new(solver, 5, 2_500);
    let mut frames = Vec::new();
    let mut since = 0usize;
    let file = File::open(&mesh_path)
        .map_err(|e| format!("failed to open {}: {e}", mesh_path.display()))?;
    for_each_rti_packet(BufReader::new(file), |pkt| {
        if tracker.push_packet(pkt).is_some() {
            since += 1;
            if tracker.is_calibrated()
                && since >= total_links.max(1)
                && let Some(recon) = tracker.reconstruct_now(SourceKind::Replay)?
            {
                frames.push(recon);
                since = 0;
            }
        }
        Ok(true)
    })
    .map_err(text)?;
    if tracker.is_calibrated()
        && (since > 0 || frames.is_empty())
        && let Some(recon) = tracker.reconstruct_now(SourceKind::Replay).map_err(text)?
    {
        frames.push(recon);
    }
    let activity = extract_activity_timeline(&fp, &frames, total_links);
    if args.iter().any(|a| a == "--json") {
        println!("{}", activity_events_to_json(&activity));
    } else {
        print!(
            "{}",
            format_zone_summary(&summarize_zone_activity(&fp, &activity))
        );
        println!();
        print!("{}", format_activity_log(&activity));
    }
    if let Some(out) = parse_flag_value(args, "--out") {
        let png = if let Some(at_s_str) = parse_flag_value(args, "--at-s") {
            let at_s: f64 = at_s_str
                .parse()
                .map_err(|_| format!("invalid --at-s value '{at_s_str}'"))?;
            let target_ms = (at_s.max(0.0) * 1_000.0).round() as u64;
            let chosen = frames
                .iter()
                .min_by_key(|f| f.log_ts_ms.unwrap_or(0).abs_diff(target_ms));
            render_home_map(
                &fp,
                HomeMapRenderConfig {
                    width: 1200,
                    height: 800,
                    palette: seefi_core::palette::PaletteKind::RadioLight,
                    source: SourceKind::Replay,
                    at_ms: chosen.and_then(|r| r.log_ts_ms),
                    recon: chosen,
                    coverage: None,
                    tracks: &activity.tracks,
                    offline_node_ids: &[],
                    total_links,
                    transparent_room_bg: false,
                    selected_node_id: None,
                    show_links: true,
                    show_all_trails: false,
                },
            )
            .map_err(text)?
            .to_png_bytes()
        } else {
            render_home_summary_png(
                &fp,
                &frames,
                &activity,
                total_links,
                1280,
                720,
                seefi_core::palette::PaletteKind::RadioLight,
                SourceKind::Replay,
            )
            .map_err(text)?
        };
        create_parent(Path::new(out))?;
        fs::write(out, &png).map_err(|e| format!("failed to write {out}: {e}"))?;
        println!(
            "wrote {out} ({} bytes, {} frame(s))",
            png.len(),
            frames.len()
        );
    }
    if let Some(apng_out) = parse_flag_value(args, "--apng") {
        if frames.is_empty() {
            return Err("no calibrated frames available to encode APNG".to_owned());
        }
        let max_frames = 48usize;
        let stride = frames.len().div_ceil(max_frames).max(1);
        let mut apng_frames = Vec::new();
        for f in frames.iter().step_by(stride).take(max_frames) {
            let fb = render_home_map(
                &fp,
                HomeMapRenderConfig {
                    width: 960,
                    height: 580,
                    palette: seefi_core::palette::PaletteKind::RadioLight,
                    source: SourceKind::Replay,
                    at_ms: f.log_ts_ms,
                    recon: Some(f),
                    coverage: None,
                    tracks: &activity.tracks,
                    offline_node_ids: &[],
                    total_links,
                    transparent_room_bg: false,
                    selected_node_id: None,
                    show_links: true,
                    show_all_trails: false,
                },
            )
            .map_err(text)?;
            apng_frames.push((fb, 250u16));
        }
        let apng = encode_apng(&apng_frames).map_err(text)?;
        create_parent(Path::new(apng_out))?;
        fs::write(apng_out, &apng).map_err(|e| format!("failed to write {apng_out}: {e}"))?;
        println!(
            "wrote animated APNG {apng_out} ({} bytes, {} frames)",
            apng.len(),
            apng_frames.len()
        );
    }
    Ok(())
}

/// `verify-home`: deterministic check of Home Map, Case 002, Home Wi-Fi, ESPectre V8 & home-test.
pub fn run_verify_home() -> CmdResult {
    let case = HomeCase::open().map_err(text)?;
    if case.scenario.frames.len() < 45 || case.scenario.activity.events.is_empty() {
        return Err("Case 002 scenario produced too few frames or events".to_owned());
    }
    let wifi = analyze_home_wifi(&synthetic_home_wifi_scan());
    if wifi.best_24_channel != 11 {
        return Err(format!(
            "home-wifi expected ch 11 recommendation, got {}",
            wifi.best_24_channel
        ));
    }
    // Check ESPectre V8 framing parser & device_id drop.
    let wire = seefi_core::espectre::encode_test_espectre_packet(
        7,
        0xCAFE_BABE_1234_5678,
        1_200_000,
        6,
        &[(3, 4), (5, 12)],
    );
    let mut seen = 0usize;
    seefi_core::espectre::stream_espectre_frames(BufReader::new(wire.as_slice()), 1, |_, _| {
        seen += 1;
        Ok(())
    })
    .map_err(text)?;
    if seen != 1 {
        return Err("ESPectre V8 parser failed verification".to_owned());
    }
    // Check home-test seal & strict privacy receipt validation.
    let rec = b"verify-home-rec";
    let lbl = b"start_s,end_s,label\n0,10,empty\n";
    let seal = create_seal(rec, lbl, "esp32-s3", "2.4GHz", true).map_err(text)?;
    let seal_json = seal.to_json();
    let parsed_seal = HomeTestSeal::from_json(&seal_json).map_err(text)?;
    let bank = generate_synthetic_csi_bank().map_err(text)?;
    let receipt = score_sealed_frames(
        &parsed_seal,
        seal_json.as_bytes(),
        rec,
        lbl,
        &bank.day1_calibration[0].frames,
    )
    .map_err(text)?;
    let _ = parse_and_validate_receipt(&receipt.to_json()).map_err(text)?;
    let summary = render_home_summary_png(
        &case.scenario.floorplan,
        &case.scenario.frames,
        &case.scenario.activity,
        case.scenario.total_links,
        1200,
        720,
        seefi_core::palette::PaletteKind::RadioLight,
        SourceKind::Synthetic,
    )
    .map_err(text)?;
    if summary.len() < 8 || &summary[0..8] != b"\x89PNG\r\n\x1a\n" {
        return Err("home summary PNG failed header check".to_owned());
    }
    let apng_sample = encode_apng(&[
        (
            render_home_map(
                &case.scenario.floorplan,
                HomeMapRenderConfig {
                    width: 640,
                    height: 400,
                    palette: seefi_core::palette::PaletteKind::RadioLight,
                    source: SourceKind::Synthetic,
                    at_ms: case.scenario.frames[0].log_ts_ms,
                    recon: Some(&case.scenario.frames[0]),
                    coverage: None,
                    tracks: &case.scenario.activity.tracks,
                    offline_node_ids: &[],
                    total_links: case.scenario.total_links,
                    transparent_room_bg: false,
                    selected_node_id: None,
                    show_links: true,
                    show_all_trails: false,
                },
            )
            .map_err(text)?,
            250,
        ),
        (
            render_home_map(
                &case.scenario.floorplan,
                HomeMapRenderConfig {
                    width: 640,
                    height: 400,
                    palette: seefi_core::palette::PaletteKind::RadioLight,
                    source: SourceKind::Synthetic,
                    at_ms: case.scenario.frames[15].log_ts_ms,
                    recon: Some(&case.scenario.frames[15]),
                    coverage: None,
                    tracks: &case.scenario.activity.tracks,
                    offline_node_ids: &[],
                    total_links: case.scenario.total_links,
                    transparent_room_bg: false,
                    selected_node_id: None,
                    show_links: true,
                    show_all_trails: false,
                },
            )
            .map_err(text)?,
            250,
        ),
    ])
    .map_err(text)?;
    if !apng_sample.windows(4).any(|w| w == b"acTL") {
        return Err("home APNG missing acTL chunk".to_owned());
    }
    let npz_csi = encode_npy_i8_2d(2, 4, &[3, 4, 5, 12, 6, 8, 9, 12]);
    let npz_ts = encode_npy_u64_1d(&[0, 50_000]);
    let npz_blob =
        encode_stored_npz(&[("csi_data.npy", &npz_csi), ("device_ticks_us.npy", &npz_ts)]);
    let npz_frames = parse_npz_csi_bytes(&npz_blob, SourceKind::Replay).map_err(text)?;
    if npz_frames.len() != 2 {
        return Err("NPZ CSI round-trip failed".to_owned());
    }
    let survey = synthetic_home_wifi_survey(&case.scenario.floorplan);
    let room_health = analyze_room_wifi_health(&case.scenario.floorplan, &survey);
    let wifi_map = render_home_wifi_map_png(
        &case.scenario.floorplan,
        &survey,
        &room_health,
        1200,
        720,
        seefi_core::palette::PaletteKind::RadioLight,
        SourceKind::Synthetic,
    )
    .map_err(text)?;
    if wifi_map.len() < 8 || &wifi_map[0..8] != b"\x89PNG\r\n\x1a\n" {
        return Err("wifi-map PNG failed header check".to_owned());
    }
    let ring = auto_ring_nodes(
        RtiRoomGeometry {
            width_m: 4.0,
            depth_m: 3.0,
            partition_y_m: 1.5,
            ..RtiRoomGeometry::default()
        },
        8,
    );
    let small_plan = plan_layout_with_draws(
        RtiRoomGeometry {
            width_m: 4.0,
            depth_m: 3.0,
            partition_y_m: 1.5,
            ..RtiRoomGeometry::default()
        },
        &ring[..4],
        0.5,
        4,
    )
    .map_err(text)?;
    let (_, _) = suggest_node_sequential(&small_plan, 0.5, 4, 1.0).map_err(text)?;
    println!(
        "PASS: Home Floorplan Studio verified (case002_frames={}, events={}, summary_bytes={}, apng_bytes={}, wifi_map_bytes={}, wifi_24_pick=ch{}, espectre_v8=OK, home_test_receipt=OK, npz_csi=OK, auto_ring=OK)",
        case.scenario.frames.len(),
        case.scenario.activity.events.len(),
        summary.len(),
        apng_sample.len(),
        wifi_map.len(),
        wifi.best_24_channel
    );
    Ok(())
}
