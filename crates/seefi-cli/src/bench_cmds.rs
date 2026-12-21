//! Bench qualification commands: record evidence, then report on it.
//!
//! Each command exits 0 when it produced its report. The verdict is in the report text, because
//! "unqualified" is a valid measurement, not a tool failure.

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Read as _};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use seefi_core::array_phase::audit_phase_csv;
use seefi_core::csi_bench::{
    CsiFreeze, CsiQualifier, CsiSessionHeader, CsiSessionWriter, QualificationStatus,
    RecordedCsiSession, format_qualification, freeze_baselines, parse_holdout_manifest,
    parse_session_label, read_csi_session,
};
use seefi_core::csi_detectors::BaselineKind;
use seefi_core::csi_fixture::generate_synthetic_csi_bank;
use seefi_core::csi_frame::CsiSession;
use seefi_core::error::CoreError;
use seefi_core::field_csi::{Block, Tallies, format_tallies, parse_blocks, score_room};
use seefi_core::field_rti::{FieldConfig, FieldRti, parse_link_frames, parse_scenes};
use seefi_core::fixture::generate_canonical_v1;
use seefi_core::hackrf_bench::{measure_cw, measure_disconnect, measure_linearity};
use seefi_core::kraken_doa::{
    KrakenBearing, format_kraken_row, parse_kraken_row, triangulate_kraken,
};
use seefi_core::live_csi::{CsiStreamLimits, LiveCsiStreamSummary, stream_esp_csi};
use seefi_core::provenance::SourceKind;
use seefi_core::render::{RenderConfig, encode_apng, render_instrument};
use seefi_core::replay::read_paired_replay;
use seefi_core::rti::{RtiRoomGeometry, RtiSolver};
use seefi_core::rti_accuracy::{
    AccuracyAuditor, MAX_OPEN_RMSE_M, parse_truth_csv, simulate_accuracy,
};
use seefi_core::rti_ingest::{
    RtiLinkPacket, generate_mock_rti_mesh_lines, parse_room_topology_json, parse_rti_mesh_line,
};
use seefi_core::rti_soak::{SoakAuditor, SoakConfig, SoakReport};
use seefi_core::sha256::sha256_hex;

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

fn read_text(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|e| format!("failed to read {}: {e}", path.display()))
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

fn load_session(path: &Path) -> Result<RecordedCsiSession, String> {
    let bytes = fs::read(path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    read_csi_session(&bytes).map_err(|e| format!("{}: {e}", path.display()))
}

/// `csi-freeze --primary <DETECTOR> --out <FILE> <SESSION>...`
pub fn cmd_csi_freeze(args: &[String]) -> CmdResult {
    let out = PathBuf::from(required(args, "--out")?);
    if out.exists() {
        return Err(format!(
            "{} already exists; a frozen detector is never replaced",
            out.display()
        ));
    }
    let ids = BaselineKind::ALL.map(BaselineKind::id).join(", ");
    let primary = BaselineKind::from_id(
        required(args, "--primary")
            .map_err(|e| format!("{e}: choose the one detector the holdout will judge ({ids})"))?,
    )
    .ok_or_else(|| format!("invalid --primary; use one of {ids}"))?;
    let sessions = positionals(args)
        .into_iter()
        .map(|p| load_session(Path::new(p)))
        .collect::<Result<Vec<_>, _>>()?;
    let freeze = freeze_baselines(&sessions, primary, unix_now()?).map_err(text)?;
    create_parent(&out)?;
    fs::write(&out, freeze.to_text()).map_err(text)?;
    println!(
        "froze {} detectors (primary {}) from {} quiet session(s), source={} -> {}",
        freeze.baselines.len(),
        primary.id(),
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

/// Feed every packet of a mesh log to `push` and return the number of malformed lines.
fn for_each_packet(
    mut reader: impl BufRead,
    mut push: impl FnMut(RtiLinkPacket) -> Result<(), CoreError>,
) -> Result<u64, String> {
    let mut malformed = 0;
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line).map_err(text)? > 0 {
        match parse_rti_mesh_line(&String::from_utf8_lossy(&line)) {
            Ok(Some(pkt)) => push(pkt).map_err(text)?,
            Ok(None) => {}
            Err(_) => malformed += 1,
        }
        line.clear();
    }
    Ok(malformed)
}

fn audit_mesh(
    reader: impl BufRead,
    source: SourceKind,
    solver: RtiSolver,
    cfg: SoakConfig,
) -> Result<(SoakReport, u64), String> {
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

/// `field-csi <DATASET_DIR>`
pub fn cmd_field_csi(args: &[String]) -> CmdResult {
    let root = positionals(args)
        .first()
        .map(|p| Path::new(p).join("data/presence"))
        .ok_or_else(|| "missing dataset directory".to_owned())?;
    let load = |names: &[&str], corridor: bool| -> Result<Vec<Block>, String> {
        let mut blocks = Vec::new();
        for name in names {
            let csv = read_text(&root.join(format!("{name}.csv")))?;
            blocks.extend(parse_blocks(name, &csv, corridor).map_err(text)?);
        }
        Ok(blocks)
    };
    println!("SEEFI CSI DETECTORS ON PUBLISHED RECORDINGS (source=REPLAY, recorded by others)");
    let guards = [
        ("SeeFi's own 100 Hz guard", None),
        (
            "guard lowered to 10 Hz for this 20 Hz recording",
            Some((10.0, 500.0)),
        ),
    ];
    for (name, guard) in guards {
        let mut tallies = Tallies::default();
        for (sessions, corridor) in CSI_ROOMS {
            let (first, later) = sessions.split_at(sessions.len() / 2);
            let mut holdout = load(later, false)?;
            holdout.extend(load(corridor, true)?);
            score_room(&load(first, false)?, &holdout, guard, &mut tallies).map_err(text)?;
        }
        println!("\n{name}");
        print!("{}", format_tallies(&tallies));
    }
    println!("\nNo change detected never means the room is empty.");
    Ok(())
}
