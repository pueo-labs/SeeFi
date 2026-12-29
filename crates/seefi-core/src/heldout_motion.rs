//! Held-out multi-detector motion evaluation and Brescia/Monash Section 5 guard (Issue #7).
//!
//! Enforces SeeFi's pre-registered held-out testing discipline before opening any unseen
//! Wi-Fi 6 / Nexmon capture dataset:
//! - Rejects design-dataset leakage (by dataset identifier or raw-file SHA-256) before scoring.
//! - Enforces the Brescia/Monash completeness rule: both `5ms` and `10ms` cadence folders
//!   must be present and non-empty so partial-archive peeking fails closed.
//! - Verifies per-file SHA-256 checksums before invoking the pure-Rust Nexmon `.pcap` parser.
//! - Parses Brescia `config.json` labels strictly (`present: false` -> `Empty`,
//!   `moving: true` -> `Motion`, `present: true && moving: false` -> `Still`).
//! - Reports motion caught, empty false alarms, corridor alarms, still-person alarms, and
//!   unavailable windows for all four existing detectors (`b1..b4` at `100 Hz` and `10 Hz`
//!   guards) alongside unchanged `b7-motion-share` (`>= 80%` motion, `<= 10%` empty).
//! - Explicitly states on every report that a quiet result never means the room is empty.

use std::fmt::Write as _;

use crate::csi::MotionVerdict;
use crate::csi_detectors::{BaselineKind, WindowVerdict, calibrate_and_freeze, score_session};
use crate::csi_eval::garwood_poisson_rate_ci95;
use crate::csi_frame::{CsiSession, CsiSessionLabel};
use crate::error::CoreError;
use crate::json::Json;
use crate::motion::{self, detect_motion};
use crate::nexmon_pcap::{
    NexmonEncoding, NexmonSynthFrame, encode_nexmon_pcap, looks_like_pcap, parse_nexmon_pcap_bytes,
};
use crate::provenance::SourceKind;
use crate::sealed_queue::{
    BRESCIA_DATASET_ID, SealedFileLabel, SealedMotionQueuePlan, SealedVerdict,
};
use crate::sha256::sha256_hex;

/// Required epistemic disclaimer attached to every held-out motion report.
pub const QUIET_NEVER_EMPTY_DISCLAIMER: &str =
    "A quiet result (no change detected) never means the room is empty.";

/// Already-seen design datasets that can never be scored as held-out evidence for `b7-motion-share`.
pub const SEEN_DESIGN_DATASETS: [&str; 3] = ["esp32-wifi-csi-presence", "3do", "wallhack1.8k"];

const WINDOW_HOP_S: f64 = 0.5;

/// Cadence folder tag under the Brescia/Monash Section 5 completeness rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldoutCadenceFolder {
    /// Recordings sampled at 5 ms (~200 Hz).
    Ms5,
    /// Recordings sampled at 10 ms (~100 Hz).
    Ms10,
}

impl HeldoutCadenceFolder {
    /// Canonical folder name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ms5 => "5ms",
            Self::Ms10 => "10ms",
        }
    }
}

/// Strict design-versus-heldout leakage guard checked before any parser or detector runs.
#[derive(Debug, Clone, Default)]
pub struct DesignLeakageGuard {
    /// Lowercase SHA-256 digests of design recordings forbidden from appearing in held-out sets.
    pub design_recording_sha256s: Vec<String>,
}

impl DesignLeakageGuard {
    /// Reject known design dataset identifiers and any recording whose SHA-256 matches design data.
    ///
    /// # Errors
    /// Returns [`CoreError::Format`] on dataset-name or recording-hash leakage.
    pub fn check(
        &self,
        dataset_id: &str,
        recording_name: &str,
        raw_sha256: &str,
    ) -> Result<(), CoreError> {
        let ds_lower = dataset_id.to_ascii_lowercase();
        if SEEN_DESIGN_DATASETS
            .iter()
            .any(|seen| ds_lower.contains(seen))
        {
            return Err(CoreError::Format(format!(
                "design-data leakage rejected: dataset '{dataset_id}' was already seen during b7 design"
            )));
        }
        if self
            .design_recording_sha256s
            .iter()
            .any(|d| d.eq_ignore_ascii_case(raw_sha256))
        {
            return Err(CoreError::Format(format!(
                "design-data leakage rejected: recording '{recording_name}' matches a design-set SHA-256"
            )));
        }
        Ok(())
    }
}

/// One checksum-pinned Nexmon `.pcap` recording plus its paired Brescia `config.json`.
#[derive(Debug, Clone, Copy)]
pub struct HeldoutPcapRecording<'a> {
    /// Logical recording name.
    pub name: &'a str,
    /// Cadence folder (`5ms` or `10ms`).
    pub folder: HeldoutCadenceFolder,
    /// Expected lowercase 64-hex SHA-256 digest checked before parsing.
    pub expected_sha256: &'a str,
    /// Raw `config.json` text specifying `present` and `moving`.
    pub config_json: &'a str,
    /// Raw `.pcap` capture bytes.
    pub pcap_bytes: &'a [u8],
    /// Nexmon payload encoding (`Int16Pairs` or `FloatAcphy12Bit`).
    pub encoding: NexmonEncoding,
    /// Whether this empty-room recording includes corridor traffic outside the room.
    pub corridor: bool,
}

/// Per-detector held-out metrics reporting motion, empty false alarms, corridor, still, and unavailable share.
#[derive(Debug, Clone, PartialEq)]
pub struct DetectorHeldoutRow {
    /// Stable detector identifier (`b1-espectre-mvs`..`b4-cusum-glrt`, `b7-motion-share`).
    pub detector_id: &'static str,
    /// Packet-rate guard label (`"100 Hz"`, `"10 Hz"`, or `"own"`).
    pub guard_label: &'static str,
    /// Available `Motion` windows evaluated.
    pub motion_available_windows: u64,
    /// Share of available `Motion` windows in alarm (`None` if 0 available).
    pub motion_alarm_share: Option<f64>,
    /// Available `Empty` (non-corridor) windows evaluated.
    pub empty_available_windows: u64,
    /// Share of available `Empty` windows in alarm (`None` if 0 available).
    pub empty_alarm_share: Option<f64>,
    /// Rising-edge false alarms across `Empty` recordings.
    pub empty_false_alarms: u64,
    /// Exact Garwood 95% upper bound on empty false alarms per hour.
    pub empty_far_upper_95_per_hour: Option<f64>,
    /// Available `Corridor` windows evaluated.
    pub corridor_available_windows: u64,
    /// Share of available `Corridor` windows in alarm (`None` if 0 available).
    pub corridor_alarm_share: Option<f64>,
    /// Available `Still` windows evaluated (reported separately; never hit or false alarm).
    pub still_available_windows: u64,
    /// Share of available `Still` windows in alarm (`None` if 0 available).
    pub still_alarm_share: Option<f64>,
    /// Total unavailable (abstained) windows across all recordings.
    pub unavailable_windows: u64,
    /// Total windows emitted across all recordings.
    pub total_windows: u64,
}

/// Complete multi-detector held-out report bound to a frozen queue SHA-256.
#[derive(Debug, Clone, PartialEq)]
pub struct HeldoutMotionReport {
    /// Dataset identifier.
    pub dataset_id: String,
    /// Committed pre-opening queue SHA-256.
    pub plan_sha256: String,
    /// Whether this report came from an offline synthetic rehearsal rather than real unseen files.
    pub is_synthetic_rehearsal: bool,
    /// Total checksum-verified recordings scored.
    pub recordings_scored: usize,
    /// Count of `5ms` cadence recordings scored.
    pub ms5_recordings: usize,
    /// Count of `10ms` cadence recordings scored.
    pub ms10_recordings: usize,
    /// Total Nexmon CSI headers whose source MACs were scrubbed at ingest.
    pub scrubbed_mac_count: usize,
    /// Primary `b7-motion-share` pre-registered verdict (`>= 80%` motion, `<= 10%` empty).
    pub primary_b7_verdict: SealedVerdict,
    /// Rows for all four existing detectors (100 Hz and 10 Hz) plus `b7-motion-share`.
    pub detector_rows: Vec<DetectorHeldoutRow>,
    /// Explicit quiet-never-means-empty disclaimer.
    pub quiet_disclaimer: &'static str,
}

impl HeldoutMotionReport {
    /// Format a plain-text report matching `docs/field-evidence.md` style.
    #[must_use]
    pub fn format_table(&self) -> String {
        let mut s = String::new();
        let mode_banner = if self.is_synthetic_rehearsal {
            "SYNTHETIC REHEARSAL (not unseen Brescia/Monash field evidence)"
        } else {
            "UNSEEN HELD-OUT SCORING"
        };
        let _ = writeln!(s, "Mode: {mode_banner}");
        let _ = writeln!(
            s,
            "Dataset: {} (recordings={}, 5ms={}, 10ms={}, macs_scrubbed={}, plan_sha256={})",
            self.dataset_id,
            self.recordings_scored,
            self.ms5_recordings,
            self.ms10_recordings,
            self.scrubbed_mac_count,
            &self.plan_sha256[..self.plan_sha256.len().min(16)],
        );
        let _ = writeln!(
            s,
            "Primary b7-motion-share verdict: {}",
            self.primary_b7_verdict.as_str()
        );
        let _ = writeln!(
            s,
            "  DETECTOR           GUARD   MOTION    EMPTY   CORRIDOR    STILL   UNAVAIL"
        );
        for row in &self.detector_rows {
            let pct = |v: Option<f64>| match v {
                Some(x) => format!("{:6.1}%", x * 100.0),
                None => "    n/a".to_owned(),
            };
            let unavail_pct = if row.total_windows > 0 {
                100.0 * row.unavailable_windows as f64 / row.total_windows as f64
            } else {
                0.0
            };
            let _ = writeln!(
                s,
                "  {:<17}  {:<6}  {}  {}   {}  {}  {:6.1}%",
                row.detector_id,
                row.guard_label,
                pct(row.motion_alarm_share),
                pct(row.empty_alarm_share),
                pct(row.corridor_alarm_share),
                pct(row.still_alarm_share),
                unavail_pct,
            );
        }
        let _ = writeln!(s, "Note: {}", self.quiet_disclaimer);
        s
    }
}

/// Parse Brescia/Monash `config.json` strictly under Section 5 of `docs/field-evidence.md`.
///
/// - `present == false && moving == false` -> [`SealedFileLabel::Empty`]
/// - `moving == true && present == true` -> [`SealedFileLabel::Motion`]
/// - `present == true && moving == false` -> [`SealedFileLabel::Still`]
///
/// # Errors
/// Fails closed if JSON is malformed, required booleans are missing, or
/// `present == false && moving == true` (contradictory label).
pub fn parse_brescia_config_label(config_json: &str) -> Result<SealedFileLabel, CoreError> {
    let root = Json::parse(config_json)?;
    let present = match root.get("present") {
        Some(Json::Bool(v)) => *v,
        _ => {
            return Err(CoreError::Format(
                "Brescia config.json missing boolean 'present'".to_owned(),
            ));
        }
    };
    let moving = match root.get("moving") {
        Some(Json::Bool(v)) => *v,
        _ => {
            return Err(CoreError::Format(
                "Brescia config.json missing boolean 'moving'".to_owned(),
            ));
        }
    };
    match (present, moving) {
        (false, false) => Ok(SealedFileLabel::Empty),
        (true, true) => Ok(SealedFileLabel::Motion),
        (true, false) => Ok(SealedFileLabel::Still),
        (false, true) => Err(CoreError::Format(
            "contradictory Brescia config.json: present=false with moving=true".to_owned(),
        )),
    }
}

/// Score a complete Brescia-rule (`5ms` + `10ms`) Nexmon `.pcap` suite across `b1..b4` and `b7`.
///
/// Enforces:
/// 1. Both `5ms` and `10ms` cadence folders are present (no partial-archive peeking).
/// 2. Zero design-data leakage via [`DesignLeakageGuard`].
/// 3. Per-file SHA-256 checksum verification before invoking the Nexmon `.pcap` parser.
/// 4. Strict `config.json` label validation.
/// 5. Separate calibration split (first empty recording per suite calibrates `b1..b4` only;
///    `b7-motion-share` remains calibration-free and scores all recordings unchanged).
///
/// # Errors
/// Returns [`CoreError::Format`] on folder-completeness, leakage, checksum, label, or `.pcap` failure.
pub fn score_heldout_brescia_pcaps(
    plan: &SealedMotionQueuePlan,
    dataset_id: &str,
    recordings: &[HeldoutPcapRecording<'_>],
    leakage_guard: &DesignLeakageGuard,
    source: SourceKind,
    is_synthetic_rehearsal: bool,
) -> Result<HeldoutMotionReport, CoreError> {
    if recordings.is_empty() {
        return Err(CoreError::Format(
            "no held-out recordings supplied".to_owned(),
        ));
    }
    let ms5_recordings = recordings
        .iter()
        .filter(|r| r.folder == HeldoutCadenceFolder::Ms5)
        .count();
    let ms10_recordings = recordings
        .iter()
        .filter(|r| r.folder == HeldoutCadenceFolder::Ms10)
        .count();
    if ms5_recordings == 0 || ms10_recordings == 0 {
        return Err(CoreError::Format(format!(
            "Brescia completeness rule violation: both 5ms ({ms5_recordings}) and 10ms ({ms10_recordings}) folders are required"
        )));
    }

    // Step 1: verify leakage guard, checksums, and config labels BEFORE parsing any pcap bytes.
    let mut labels = Vec::with_capacity(recordings.len());
    for rec in recordings {
        let actual = sha256_hex(rec.pcap_bytes);
        leakage_guard.check(dataset_id, rec.name, &actual)?;
        if actual != rec.expected_sha256 {
            return Err(CoreError::Format(format!(
                "checksum mismatch before Nexmon parser ran on '{}': expected {}, got {}",
                rec.name, rec.expected_sha256, actual
            )));
        }
        let label = parse_brescia_config_label(rec.config_json)?;
        if rec.corridor && label != SealedFileLabel::Empty {
            return Err(CoreError::Format(format!(
                "corridor flag on '{}' requires empty room label",
                rec.name
            )));
        }
        labels.push(label);
    }

    // Step 2: decode each verified .pcap capture via pure-Rust Nexmon reader (MACs scrubbed).
    let mut decoded: Vec<DecodedRecording> = Vec::with_capacity(recordings.len());
    let mut scrubbed_mac_count = 0usize;
    for (rec, label) in recordings.iter().zip(labels) {
        if !looks_like_pcap(rec.pcap_bytes) {
            return Err(CoreError::Format(format!(
                "recording '{}' does not have a valid libpcap header",
                rec.name
            )));
        }
        let parsed = parse_nexmon_pcap_bytes(rec.pcap_bytes, rec.encoding, source)?;
        scrubbed_mac_count += parsed.scrubbed_mac_count;
        let session = CsiSession {
            session_id: rec.name.to_owned(),
            day_index: 0,
            source,
            label: if label == SealedFileLabel::Motion {
                CsiSessionLabel::FixtureMotionRadial
            } else {
                CsiSessionLabel::QuietEmpty
            },
            motion_onset_ms: None,
            frames: parsed.frames,
        };
        decoded.push(DecodedRecording {
            label,
            corridor: rec.corridor,
            session,
        });
    }

    let detector_rows = score_all_detectors(&decoded)?;
    let b7_row = detector_rows
        .iter()
        .find(|r| r.detector_id == motion::DETECTOR_ID)
        .ok_or_else(|| CoreError::Format("missing b7-motion-share row".to_owned()))?;
    let primary_b7_verdict = classify_verdict(
        b7_row.motion_alarm_share,
        b7_row.empty_alarm_share,
        plan.scoring_rule.min_motion_alarm_share,
        plan.scoring_rule.max_empty_alarm_share,
    );

    Ok(HeldoutMotionReport {
        dataset_id: dataset_id.to_owned(),
        plan_sha256: plan.plan_sha256.clone(),
        is_synthetic_rehearsal,
        recordings_scored: recordings.len(),
        ms5_recordings,
        ms10_recordings,
        scrubbed_mac_count,
        primary_b7_verdict,
        detector_rows,
        quiet_disclaimer: QUIET_NEVER_EMPTY_DISCLAIMER,
    })
}

struct DecodedRecording {
    label: SealedFileLabel,
    corridor: bool,
    session: CsiSession,
}

#[derive(Default)]
struct RowAccum {
    motion_avail: u64,
    motion_alarm: u64,
    empty_avail: u64,
    empty_alarm: u64,
    empty_false_alarms: u64,
    corridor_avail: u64,
    corridor_alarm: u64,
    still_avail: u64,
    still_alarm: u64,
    unavailable: u64,
    total: u64,
}

impl RowAccum {
    fn ingest(&mut self, label: SealedFileLabel, corridor: bool, verdicts: &[WindowVerdict]) {
        let mut prev_empty_alarm = false;
        for w in verdicts {
            self.total = self.total.saturating_add(1);
            match w.verdict {
                MotionVerdict::Abstain(_) => {
                    self.unavailable = self.unavailable.saturating_add(1);
                    prev_empty_alarm = false;
                }
                MotionVerdict::ChangeDetected { .. } => {
                    if corridor {
                        self.corridor_avail = self.corridor_avail.saturating_add(1);
                        self.corridor_alarm = self.corridor_alarm.saturating_add(1);
                        prev_empty_alarm = false;
                    } else {
                        match label {
                            SealedFileLabel::Motion | SealedFileLabel::MotionWholeFileAnyAlarm => {
                                self.motion_avail = self.motion_avail.saturating_add(1);
                                self.motion_alarm = self.motion_alarm.saturating_add(1);
                                prev_empty_alarm = false;
                            }
                            SealedFileLabel::Empty => {
                                self.empty_avail = self.empty_avail.saturating_add(1);
                                self.empty_alarm = self.empty_alarm.saturating_add(1);
                                if !prev_empty_alarm {
                                    self.empty_false_alarms =
                                        self.empty_false_alarms.saturating_add(1);
                                }
                                prev_empty_alarm = true;
                            }
                            SealedFileLabel::Still => {
                                self.still_avail = self.still_avail.saturating_add(1);
                                self.still_alarm = self.still_alarm.saturating_add(1);
                                prev_empty_alarm = false;
                            }
                        }
                    }
                }
                MotionVerdict::NoChangeDetected { .. } => {
                    prev_empty_alarm = false;
                    if corridor {
                        self.corridor_avail = self.corridor_avail.saturating_add(1);
                    } else {
                        match label {
                            SealedFileLabel::Motion | SealedFileLabel::MotionWholeFileAnyAlarm => {
                                self.motion_avail = self.motion_avail.saturating_add(1);
                            }
                            SealedFileLabel::Empty => {
                                self.empty_avail = self.empty_avail.saturating_add(1);
                            }
                            SealedFileLabel::Still => {
                                self.still_avail = self.still_avail.saturating_add(1);
                            }
                        }
                    }
                }
            }
        }
    }

    fn finish(self, detector_id: &'static str, guard_label: &'static str) -> DetectorHeldoutRow {
        let ratio = |num: u64, den: u64| (den > 0).then_some(num as f64 / den as f64);
        let empty_far_upper_95_per_hour = if self.empty_avail > 0 {
            let hours = (self.empty_avail as f64 * WINDOW_HOP_S) / 3_600.0;
            Some(garwood_poisson_rate_ci95(self.empty_false_alarms, hours).upper)
        } else {
            None
        };
        DetectorHeldoutRow {
            detector_id,
            guard_label,
            motion_available_windows: self.motion_avail,
            motion_alarm_share: ratio(self.motion_alarm, self.motion_avail),
            empty_available_windows: self.empty_avail,
            empty_alarm_share: ratio(self.empty_alarm, self.empty_avail),
            empty_false_alarms: self.empty_false_alarms,
            empty_far_upper_95_per_hour,
            corridor_available_windows: self.corridor_avail,
            corridor_alarm_share: ratio(self.corridor_alarm, self.corridor_avail),
            still_available_windows: self.still_avail,
            still_alarm_share: ratio(self.still_alarm, self.still_avail),
            unavailable_windows: self.unavailable,
            total_windows: self.total,
        }
    }
}

fn score_all_detectors(decoded: &[DecodedRecording]) -> Result<Vec<DetectorHeldoutRow>, CoreError> {
    let mut rows = Vec::with_capacity(BaselineKind::ALL.len() * 2 + 1);

    // Primary calibration-free b7-motion-share row (scores every recording unchanged).
    let mut b7 = RowAccum::default();
    for rec in decoded {
        let verdicts = detect_motion(&rec.session.frames);
        b7.ingest(rec.label, rec.corridor, &verdicts);
    }
    rows.push(b7.finish(motion::DETECTOR_ID, "own"));

    // Split the first non-corridor Empty recording in half to calibrate b1..b4 without
    // leaking test windows into calibration (matching docs/field-evidence.md section 4).
    let cal_empty = decoded
        .iter()
        .find(|r| r.label == SealedFileLabel::Empty && !r.corridor)
        .ok_or_else(|| {
            CoreError::Format("at least one empty-room recording is required".to_owned())
        })?;
    let split = cal_empty.session.frames.len() / 2;
    let cal_session = CsiSession {
        session_id: format!("{}_cal_half", cal_empty.session.session_id),
        day_index: 0,
        source: cal_empty.session.source,
        label: CsiSessionLabel::QuietEmpty,
        motion_onset_ms: None,
        frames: cal_empty.session.frames[..split].to_vec(),
    };
    let eval_empty_tail = CsiSession {
        session_id: format!("{}_eval_half", cal_empty.session.session_id),
        day_index: 0,
        source: cal_empty.session.source,
        label: CsiSessionLabel::QuietEmpty,
        motion_onset_ms: None,
        frames: cal_empty.session.frames[split..].to_vec(),
    };

    for (guard_label, lowered) in [("100 Hz", false), ("10 Hz", true)] {
        for kind in BaselineKind::ALL {
            let mut frozen = calibrate_and_freeze(kind, &[&cal_session])?;
            if lowered {
                frozen.min_packet_rate_hz = 10.0;
                frozen.max_gap_ms = 500.0;
            }
            let mut acc = RowAccum::default();
            for rec in decoded {
                let target_session = if std::ptr::eq(rec, cal_empty) {
                    &eval_empty_tail
                } else {
                    &rec.session
                };
                let verdicts = score_session(&frozen, target_session);
                acc.ingest(rec.label, rec.corridor, &verdicts);
            }
            rows.push(acc.finish(kind.id(), guard_label));
        }
    }

    Ok(rows)
}

fn classify_verdict(
    motion_share: Option<f64>,
    empty_share: Option<f64>,
    min_motion: f64,
    max_empty: f64,
) -> SealedVerdict {
    match (motion_share, empty_share) {
        (Some(m), Some(e)) if m >= min_motion && e <= max_empty => SealedVerdict::Pass,
        (Some(_), Some(_)) => SealedVerdict::Fail,
        _ => SealedVerdict::Incomplete,
    }
}

/// Generate a synthetic Nexmon `.pcap` buffer at `step_us` (5000 = 200 Hz, 10000 = 100 Hz).
#[must_use]
pub fn synthetic_nexmon_pcap(
    duration_s: u64,
    step_us: u64,
    motion_amp: f64,
    drift_amp: f64,
    seed_init: u64,
    encoding: NexmonEncoding,
) -> Vec<u8> {
    let count = ((duration_s * 1_000_000) / step_us.max(1)) as usize;
    let mut seed = seed_init;
    struct OwnedRow {
        ts_us: u64,
        rssi: i8,
        seq: u16,
        carriers: Vec<(i16, i16)>,
    }
    let mut raw_rows: Vec<OwnedRow> = Vec::with_capacity(count);

    for i in 0..count {
        let ts_us = (i as u64) * step_us;
        let t = ts_us as f64 / 1_000_000.0;
        let mut carriers = Vec::with_capacity(64);
        for k in 0..64usize {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let noise_i = (((seed >> 33) as i64 % 9) - 4) as f64;
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let noise_q = (((seed >> 33) as i64 % 9) - 4) as f64;

            let wave = (std::f64::consts::TAU * 1.2 * t + (k as f64) * 0.2).sin();
            let slow = drift_amp * (t / duration_s.max(1) as f64) * ((k as f64) * 0.15).cos();
            let re = (240.0 + 40.0 * ((k as f64) * 0.3).sin() + motion_amp * wave + slow + noise_i)
                .round()
                .clamp(-1800.0, 1800.0) as i16;
            let im = (160.0 + 30.0 * ((k as f64) * 0.25).cos() + motion_amp * 0.8 * wave - slow
                + noise_q)
                .round()
                .clamp(-1800.0, 1800.0) as i16;
            carriers.push((re, im));
        }
        raw_rows.push(OwnedRow {
            ts_us,
            rssi: -52,
            seq: (i as u16).wrapping_add(1),
            carriers,
        });
    }

    let refs: Vec<NexmonSynthFrame<'_>> = raw_rows
        .iter()
        .map(|row| NexmonSynthFrame {
            ts_us: row.ts_us,
            rssi: row.rssi,
            seq: row.seq,
            carriers: row.carriers.as_slice(),
        })
        .collect();
    encode_nexmon_pcap(&refs, encoding, [0xAA, 0xBB, 0xCC, 0x11, 0x22, 0x33])
}

/// Run the offline synthetic Brescia/Monash Section 5 rehearsal and planted negative controls.
///
/// Explicitly labeled as synthetic rehearsal; never opens unseen dataset files.
///
/// # Errors
/// Fails if any positive rehearsal or planted negative control fails.
pub fn run_synthetic_heldout_rehearsal(
    plan: &SealedMotionQueuePlan,
) -> Result<HeldoutMotionReport, CoreError> {
    let empty_5ms = synthetic_nexmon_pcap(
        30,
        5_000,
        0.0,
        40.0,
        0x1111_2222,
        NexmonEncoding::FloatAcphy12Bit,
    );
    let motion_5ms = synthetic_nexmon_pcap(
        20,
        5_000,
        140.0,
        0.0,
        0x3333_4444,
        NexmonEncoding::FloatAcphy12Bit,
    );
    let still_10ms = synthetic_nexmon_pcap(
        20,
        10_000,
        0.0,
        15.0,
        0x5555_6666,
        NexmonEncoding::Int16Pairs,
    );
    let corridor_10ms = synthetic_nexmon_pcap(
        20,
        10_000,
        0.0,
        20.0,
        0x7777_8888,
        NexmonEncoding::Int16Pairs,
    );
    let motion_10ms = synthetic_nexmon_pcap(
        20,
        10_000,
        140.0,
        0.0,
        0x9999_AAAA,
        NexmonEncoding::Int16Pairs,
    );

    let sha_e5 = sha256_hex(&empty_5ms);
    let sha_m5 = sha256_hex(&motion_5ms);
    let sha_s10 = sha256_hex(&still_10ms);
    let sha_c10 = sha256_hex(&corridor_10ms);
    let sha_m10 = sha256_hex(&motion_10ms);

    let cfg_empty = r#"{"present": false, "moving": false}"#;
    let cfg_motion = r#"{"present": true, "moving": true}"#;
    let cfg_still = r#"{"present": true, "moving": false}"#;

    let recs = [
        HeldoutPcapRecording {
            name: "5ms/empty_drift.pcap",
            folder: HeldoutCadenceFolder::Ms5,
            expected_sha256: &sha_e5,
            config_json: cfg_empty,
            pcap_bytes: &empty_5ms,
            encoding: NexmonEncoding::FloatAcphy12Bit,
            corridor: false,
        },
        HeldoutPcapRecording {
            name: "5ms/walk_wifi6.pcap",
            folder: HeldoutCadenceFolder::Ms5,
            expected_sha256: &sha_m5,
            config_json: cfg_motion,
            pcap_bytes: &motion_5ms,
            encoding: NexmonEncoding::FloatAcphy12Bit,
            corridor: false,
        },
        HeldoutPcapRecording {
            name: "10ms/still_person.pcap",
            folder: HeldoutCadenceFolder::Ms10,
            expected_sha256: &sha_s10,
            config_json: cfg_still,
            pcap_bytes: &still_10ms,
            encoding: NexmonEncoding::Int16Pairs,
            corridor: false,
        },
        HeldoutPcapRecording {
            name: "10ms/corridor_quiet.pcap",
            folder: HeldoutCadenceFolder::Ms10,
            expected_sha256: &sha_c10,
            config_json: cfg_empty,
            pcap_bytes: &corridor_10ms,
            encoding: NexmonEncoding::Int16Pairs,
            corridor: true,
        },
        HeldoutPcapRecording {
            name: "10ms/walk_10ms.pcap",
            folder: HeldoutCadenceFolder::Ms10,
            expected_sha256: &sha_m10,
            config_json: cfg_motion,
            pcap_bytes: &motion_10ms,
            encoding: NexmonEncoding::Int16Pairs,
            corridor: false,
        },
    ];

    let report = score_heldout_brescia_pcaps(
        plan,
        BRESCIA_DATASET_ID,
        &recs,
        &DesignLeakageGuard::default(),
        SourceKind::Synthetic,
        true,
    )?;
    if report.primary_b7_verdict != SealedVerdict::Pass {
        return Err(CoreError::Format(format!(
            "synthetic held-out rehearsal did not pass: {:?}",
            report.primary_b7_verdict
        )));
    }

    // Planted negative control 1: design-recording SHA-256 leakage MUST fail closed.
    let leak_guard = DesignLeakageGuard {
        design_recording_sha256s: vec![sha_m5.clone()],
    };
    if score_heldout_brescia_pcaps(
        plan,
        BRESCIA_DATASET_ID,
        &recs,
        &leak_guard,
        SourceKind::Synthetic,
        true,
    )
    .is_ok()
    {
        return Err(CoreError::Format(
            "negative control failed: design-recording SHA-256 leakage was not rejected".to_owned(),
        ));
    }

    // Planted negative control 2: partial single-folder run (5ms only) MUST fail closed.
    if score_heldout_brescia_pcaps(
        plan,
        BRESCIA_DATASET_ID,
        &recs[..2],
        &DesignLeakageGuard::default(),
        SourceKind::Synthetic,
        true,
    )
    .is_ok()
    {
        return Err(CoreError::Format(
            "negative control failed: partial 5ms-only archive was not rejected".to_owned(),
        ));
    }

    // Planted negative control 3: seen design dataset name ("3DO") MUST fail closed.
    if score_heldout_brescia_pcaps(
        plan,
        "3do-reused",
        &recs,
        &DesignLeakageGuard::default(),
        SourceKind::Synthetic,
        true,
    )
    .is_ok()
    {
        return Err(CoreError::Format(
            "negative control failed: seen design dataset '3do' was not rejected".to_owned(),
        ));
    }

    // Planted negative control 4: false-alarm burst in empty recording MUST produce Fail.
    let false_alarm_recs = [
        HeldoutPcapRecording {
            name: "5ms/empty_false_alarm.pcap",
            folder: HeldoutCadenceFolder::Ms5,
            expected_sha256: &sha_m5,
            config_json: cfg_empty,
            pcap_bytes: &motion_5ms,
            encoding: NexmonEncoding::FloatAcphy12Bit,
            corridor: false,
        },
        recs[1],
        recs[4],
    ];
    let fa_report = score_heldout_brescia_pcaps(
        plan,
        BRESCIA_DATASET_ID,
        &false_alarm_recs,
        &DesignLeakageGuard::default(),
        SourceKind::Synthetic,
        true,
    )?;
    if fa_report.primary_b7_verdict != SealedVerdict::Fail {
        return Err(CoreError::Format(
            "negative control failed: noisy empty recording did not fail b7 empty ceiling"
                .to_owned(),
        ));
    }

    Ok(report)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    const COMMITTED_PLAN: &str = include_str!("../../../docs/sealed-motion-queue.json");

    #[test]
    fn brescia_config_label_parser_enforces_section_5_contract() {
        assert_eq!(
            parse_brescia_config_label(r#"{"present": false, "moving": false}"#).unwrap(),
            SealedFileLabel::Empty
        );
        assert_eq!(
            parse_brescia_config_label(r#"{"present": true, "moving": true}"#).unwrap(),
            SealedFileLabel::Motion
        );
        assert_eq!(
            parse_brescia_config_label(r#"{"present": true, "moving": false}"#).unwrap(),
            SealedFileLabel::Still
        );
        assert!(parse_brescia_config_label(r#"{"present": false, "moving": true}"#).is_err());
        assert!(parse_brescia_config_label(r#"{"present": true}"#).is_err());
    }

    #[test]
    fn synthetic_heldout_rehearsal_passes_and_catches_all_negative_controls() {
        let plan = SealedMotionQueuePlan::parse_json(COMMITTED_PLAN).unwrap();
        let report = run_synthetic_heldout_rehearsal(&plan).unwrap();
        assert!(report.is_synthetic_rehearsal);
        assert_eq!(report.recordings_scored, 5);
        assert_eq!(report.ms5_recordings, 2);
        assert_eq!(report.ms10_recordings, 3);
        assert!(report.scrubbed_mac_count > 10_000);
        assert_eq!(report.primary_b7_verdict, SealedVerdict::Pass);
        // 1 row for b7-motion-share + 4 existing detectors x 2 guards (100 Hz and 10 Hz) = 9 rows.
        assert_eq!(report.detector_rows.len(), 9);
        let b7 = &report.detector_rows[0];
        assert_eq!(b7.detector_id, motion::DETECTOR_ID);
        assert!(b7.motion_alarm_share.unwrap() >= 0.80);
        assert!(b7.empty_alarm_share.unwrap() <= 0.10);
        assert_eq!(b7.empty_false_alarms, 0);
        assert!(b7.still_available_windows > 0);
        assert!(b7.corridor_available_windows > 0);
        let rendered = report.format_table();
        assert!(rendered.contains("SYNTHETIC REHEARSAL"));
        assert!(rendered.contains(QUIET_NEVER_EMPTY_DISCLAIMER));
        assert!(rendered.contains("b7-motion-share"));
        assert!(rendered.contains("b1-espectre-mvs"));
        assert!(rendered.contains("b4-cusum-glrt"));
    }

    #[test]
    fn checksum_mismatch_fails_before_nexmon_parser_runs() {
        let plan = SealedMotionQueuePlan::parse_json(COMMITTED_PLAN).unwrap();
        let bad_bytes = b"not even a pcap";
        let recs = [
            HeldoutPcapRecording {
                name: "5ms/bad.pcap",
                folder: HeldoutCadenceFolder::Ms5,
                expected_sha256: "0000000000000000000000000000000000000000000000000000000000000000",
                config_json: r#"{"present": false, "moving": false}"#,
                pcap_bytes: bad_bytes,
                encoding: NexmonEncoding::FloatAcphy12Bit,
                corridor: false,
            },
            HeldoutPcapRecording {
                name: "10ms/bad.pcap",
                folder: HeldoutCadenceFolder::Ms10,
                expected_sha256: "0000000000000000000000000000000000000000000000000000000000000000",
                config_json: r#"{"present": true, "moving": true}"#,
                pcap_bytes: bad_bytes,
                encoding: NexmonEncoding::Int16Pairs,
                corridor: false,
            },
        ];
        let err = score_heldout_brescia_pcaps(
            &plan,
            BRESCIA_DATASET_ID,
            &recs,
            &DesignLeakageGuard::default(),
            SourceKind::Synthetic,
            true,
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("checksum mismatch before Nexmon parser ran")
        );
    }
}
