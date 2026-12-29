//! Frozen pre-registration queue plan and offline `b7-motion-share` scoring harness (Issue #23).
//!
//! Enforces SeeFi's scientific discipline before any unseen recording is downloaded or opened:
//! - Commits dataset order, pinned revisions, reader readiness, license gates, label mappings,
//!   and the unchanged `b7-motion-share` scoring rule (`>= 80%` motion alarm share,
//!   `<= 10%` empty alarm share) into a SHA-256-sealed queue manifest.
//! - Retains the Brescia / Monash Wi-Fi 6 rule (this queue adds small unseen tests; it never
//!   swaps Brescia out).
//! - Verifies file checksums before invoking any reader (`npz_csi`, `csi_frame`, etc.).
//! - Reports `still` (sitting/lying) presence separately (neither hit nor false alarm) and
//!   reports `unavailable` windows explicitly (never dropped).

use crate::csi::MotionVerdict;
use crate::csi_eval::garwood_poisson_rate_ci95;
use crate::csi_frame::CsiFrame;
use crate::error::CoreError;
use crate::json::Json;
use crate::motion::{DETECTOR_ID, HOLD, TRIGGER, detect_motion};
use crate::npz_csi::{looks_like_npz, parse_npz_csi_bytes};
use crate::provenance::SourceKind;
use crate::sealed_queue_batch::{is_seen_design_dataset, is_valid_sha256_hex};
use crate::sha256::sha256_hex;

/// Versioned schema identifier for committed sealed motion evaluation queues.
pub const SEALED_QUEUE_SCHEMA: &str = "seefi.sealed-motion-queue.v1";
/// Required Brescia / Monash dataset ID that must stay present in the queue.
pub const BRESCIA_DATASET_ID: &str = "brescia-monash-wifi6-zenodo-21335109";
/// Frozen motion alarm share target (`>= 80%`).
pub const FROZEN_MIN_MOTION_SHARE: f64 = 0.80;
/// Frozen empty-room alarm share ceiling (`<= 10%`).
pub const FROZEN_MAX_EMPTY_SHARE: f64 = 0.10;
/// Fixed step spacing between consecutive `b7-motion-share` windows (0.5 s).
const WINDOW_HOP_S: f64 = 0.5;
const MAX_QUEUE_BYTES: usize = 256 * 1024;
const MAX_DATASETS: usize = 32;

/// Readiness state of SeeFi's pure-Rust reader for a queued dataset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReaderStatus {
    /// A zero-dependency reader already exists in `seefi-core`.
    ReaderExists,
    /// Container format is known (MAT 7.3 / HDF5 or pcap) and still requires a reader.
    ReaderNeededMat73OrPcap,
    /// Binary or CSV payload layout/rate is undocumented until authors clarify.
    FormatUnknown,
}

impl ReaderStatus {
    #[must_use]
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "reader_exists" => Some(Self::ReaderExists),
            "reader_needed_mat73_or_pcap" => Some(Self::ReaderNeededMat73OrPcap),
            "format_unknown" => Some(Self::FormatUnknown),
            _ => None,
        }
    }

    /// Canonical wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReaderExists => "reader_exists",
            Self::ReaderNeededMat73OrPcap => "reader_needed_mat73_or_pcap",
            Self::FormatUnknown => "format_unknown",
        }
    }
}

/// Licensing clearance status for publishing aggregate scores.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LicenseStatus {
    /// CC BY 4.0 license verified on Zenodo record.
    ClearedCcBy40,
    /// Published Zenodo archive under Brescia rule.
    ClearedZenodoPublished,
    /// Repository license covers source code only; data terms await author confirmation.
    PendingAuthorConfirmation,
}

impl LicenseStatus {
    #[must_use]
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "cleared_cc_by_4_0" => Some(Self::ClearedCcBy40),
            "cleared_zenodo_published" => Some(Self::ClearedZenodoPublished),
            "pending_author_confirmation" => Some(Self::PendingAuthorConfirmation),
            _ => None,
        }
    }

    /// Whether publishing aggregate verdicts is cleared.
    #[must_use]
    pub const fn is_cleared(self) -> bool {
        matches!(self, Self::ClearedCcBy40 | Self::ClearedZenodoPublished)
    }

    /// Canonical wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ClearedCcBy40 => "cleared_cc_by_4_0",
            Self::ClearedZenodoPublished => "cleared_zenodo_published",
            Self::PendingAuthorConfirmation => "pending_author_confirmation",
        }
    }
}

/// Go/no-go gate state for one queued unseen dataset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueGate {
    /// Both data terms and reader/format checks passed; cleared to download and score.
    Ready,
    /// Blocked awaiting author confirmation on data licensing terms.
    BlockedOnDataTerms,
    /// Blocked awaiting author documentation of binary payload layout.
    BlockedOnPayloadLayout,
    /// Blocked awaiting documentation of CSV column layout and sampling rate.
    BlockedOnCsvSchemaAndRate,
    /// Blocked awaiting MAT 7.3 (HDF5) / pcap reader and multi-day archive transfer.
    BlockedOnReaderAndTransfer,
}

impl QueueGate {
    #[must_use]
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "ready" => Some(Self::Ready),
            "blocked_on_data_terms" => Some(Self::BlockedOnDataTerms),
            "blocked_on_payload_layout" => Some(Self::BlockedOnPayloadLayout),
            "blocked_on_csv_schema_and_rate" => Some(Self::BlockedOnCsvSchemaAndRate),
            "blocked_on_reader_and_transfer" => Some(Self::BlockedOnReaderAndTransfer),
            _ => None,
        }
    }

    /// Canonical wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::BlockedOnDataTerms => "blocked_on_data_terms",
            Self::BlockedOnPayloadLayout => "blocked_on_payload_layout",
            Self::BlockedOnCsvSchemaAndRate => "blocked_on_csv_schema_and_rate",
            Self::BlockedOnReaderAndTransfer => "blocked_on_reader_and_transfer",
        }
    }
}

/// Frozen scoring rule committed before opening unseen recordings.
#[derive(Debug, Clone, PartialEq)]
pub struct FrozenScoringRule {
    /// Detector identifier (`b7-motion-share`).
    pub detector_id: String,
    /// Trigger threshold (must match `motion::TRIGGER`).
    pub trigger_threshold: f64,
    /// Hold threshold (must match `motion::HOLD`).
    pub hold_threshold: f64,
    /// Step length in milliseconds (`50`).
    pub step_ms: u64,
    /// Steps per window (`80`, 4 seconds).
    pub window_steps: u64,
    /// Minimum occupied steps per window (`48`).
    pub min_filled_steps: u64,
    /// Minimum required motion alarm share (`0.80`).
    pub min_motion_alarm_share: f64,
    /// Maximum allowed empty-room alarm share (`0.10`).
    pub max_empty_alarm_share: f64,
    /// Policy confirming `still` presence is reported separately.
    pub still_presence_policy: String,
    /// Policy confirming `unavailable` windows are reported, never dropped.
    pub unavailable_window_policy: String,
    /// Policy for whole-file walking recordings without per-second walking times.
    pub whole_file_motion_policy: String,
    /// Explicit confirmation that the Brescia rule stays in force.
    pub brescia_rule_retained: bool,
}

/// One queued unseen dataset entry in the frozen evaluation plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedDataset {
    /// Strict execution order (`1..=N`).
    pub order: u64,
    /// Stable unique dataset identifier.
    pub id: String,
    /// Human-readable dataset title.
    pub name: String,
    /// Source repository or archive kind (`git_commit` or `zenodo_record`).
    pub source_kind: String,
    /// Upstream reference URL.
    pub source_ref: String,
    /// Pinned DOI or Git commit SHA.
    pub pinned_revision: String,
    /// Reported total archive size in bytes.
    pub reported_bytes: u64,
    /// Reported file count.
    pub reported_files: u64,
    /// Checksum format published upstream.
    pub checksum_kind: String,
    /// Reader implementation readiness.
    pub reader_status: ReaderStatus,
    /// Pure-Rust reader module name (or `"none"`).
    pub reader_module: String,
    /// Data license clearance status.
    pub license_status: LicenseStatus,
    /// Blocking or ready gate status.
    pub gate: QueueGate,
    /// Detectors that remain exploratory only on this dataset (for example `b1-espectre-mvs`).
    pub exploratory_only_detectors: Vec<String>,
    /// Honest scope and limitation note.
    pub scope_note: String,
}

impl QueuedDataset {
    /// Returns `true` strictly when reader, license, and gate all clear go/no-go criteria.
    #[must_use]
    pub const fn is_go(&self) -> bool {
        matches!(self.reader_status, ReaderStatus::ReaderExists)
            && self.license_status.is_cleared()
            && matches!(self.gate, QueueGate::Ready)
    }
}

/// Validated frozen sealed-motion evaluation queue plan.
#[derive(Debug, Clone, PartialEq)]
pub struct SealedMotionQueuePlan {
    /// Schema tag (`seefi.sealed-motion-queue.v1`).
    pub schema: String,
    /// Tracking issue number (`23`).
    pub issue: u64,
    /// Overall plan status string.
    pub status: String,
    /// Whether any unseen recording in this queue has been opened.
    pub unseen_files_opened: bool,
    /// SHA-256 hex digest of the exact committed plan JSON bytes.
    pub plan_sha256: String,
    /// Frozen `b7-motion-share` scoring rule.
    pub scoring_rule: FrozenScoringRule,
    /// Ordered list of queued datasets.
    pub datasets: Vec<QueuedDataset>,
}

impl SealedMotionQueuePlan {
    /// Parse and strictly validate a frozen sealed-motion queue JSON plan.
    ///
    /// # Errors
    /// Fails closed if schema, detector constants, Brescia retention, dataset order,
    /// or go/no-go gate consistency invariants are violated.
    pub fn parse_json(text: &str) -> Result<Self, CoreError> {
        if text.len() > MAX_QUEUE_BYTES || text.as_bytes().contains(&0) {
            return Err(CoreError::Format(
                "sealed queue plan exceeds byte cap or contains NUL byte".to_owned(),
            ));
        }
        let plan_sha256 = sha256_hex(text.as_bytes());
        let root = Json::parse(text)?;
        let schema = req_str(&root, "schema")?;
        if schema != SEALED_QUEUE_SCHEMA {
            return Err(CoreError::Format(format!(
                "unsupported sealed queue schema '{schema}'"
            )));
        }
        let issue = req_u64(&root, "issue")?;
        let status = req_str(&root, "status")?.to_owned();
        let unseen_files_opened = req_bool(&root, "unseen_files_opened")?;

        let rule_obj = root
            .get("scoring_rule")
            .ok_or_else(|| CoreError::Format("missing scoring_rule object".to_owned()))?;
        let scoring_rule = parse_scoring_rule(rule_obj)?;

        let arr = root
            .get("datasets")
            .and_then(Json::arr)
            .ok_or_else(|| CoreError::Format("missing datasets array".to_owned()))?;
        if arr.is_empty() || arr.len() > MAX_DATASETS {
            return Err(CoreError::Format(
                "datasets array must contain 1..=32 entries".to_owned(),
            ));
        }

        let mut datasets = Vec::with_capacity(arr.len());
        let mut seen_ids = Vec::with_capacity(arr.len());
        let mut has_brescia = false;

        for (idx, item) in arr.iter().enumerate() {
            let ds = parse_dataset(item)?;
            let expected_order = (idx as u64) + 1;
            if ds.order != expected_order {
                return Err(CoreError::Format(format!(
                    "dataset '{}' has order {}, expected sequential {}",
                    ds.id, ds.order, expected_order
                )));
            }
            if seen_ids.iter().any(|existing| existing == &ds.id) {
                return Err(CoreError::Format(format!(
                    "duplicate dataset id '{}'",
                    ds.id
                )));
            }
            if is_seen_design_dataset(&ds.id) {
                return Err(CoreError::Format(format!(
                    "design-data leakage rejected: dataset '{}' was already seen during b7 design",
                    ds.id
                )));
            }
            if ds.gate == QueueGate::Ready
                && (ds.reader_status != ReaderStatus::ReaderExists
                    || !ds.license_status.is_cleared())
            {
                return Err(CoreError::Format(format!(
                    "dataset '{}' cannot be marked ready while reader or license is uncleared",
                    ds.id
                )));
            }
            if ds.id == BRESCIA_DATASET_ID {
                has_brescia = true;
            }
            seen_ids.push(ds.id.clone());
            datasets.push(ds);
        }

        if !has_brescia {
            return Err(CoreError::Format(format!(
                "Brescia rule violation: queue must retain '{BRESCIA_DATASET_ID}'"
            )));
        }

        Ok(Self {
            schema: schema.to_owned(),
            issue,
            status,
            unseen_files_opened,
            plan_sha256,
            scoring_rule,
            datasets,
        })
    }

    /// Count how many datasets currently clear all go/no-go gates.
    #[must_use]
    pub fn ready_count(&self) -> usize {
        self.datasets.iter().filter(|d| d.is_go()).count()
    }

    /// Look up one queued dataset by stable identifier.
    #[must_use]
    pub fn dataset(&self, id: &str) -> Option<&QueuedDataset> {
        self.datasets.iter().find(|d| d.id == id)
    }
}

/// Ground-truth label category for one sealed file in offline scoring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SealedFileLabel {
    /// Empty room (scores false-alarm share and false-alarm count).
    Empty,
    /// Still person present (reported separately; neither hit nor false alarm).
    Still,
    /// Continuous motion (scores motion alarm share against `>= 80%` goal).
    Motion,
    /// Whole-file recording containing walking without per-second timestamps
    /// (scores only whether at least one alarm fired during the recording).
    MotionWholeFileAnyAlarm,
}

/// One checksum-pinned file input to the offline sealed dataset scorer.
#[derive(Debug, Clone, Copy)]
pub struct SealedFileInput<'a> {
    /// Logical filename for reporting.
    pub name: &'a str,
    /// Expected lowercase 64-hex SHA-256 digest checked before any reader opens the bytes.
    pub expected_sha256: &'a str,
    /// Ground-truth file label from the pre-registered label mapping.
    pub label: SealedFileLabel,
    /// Raw file bytes (currently `.npz` or pre-decoded frames via [`score_sealed_frames`]).
    pub bytes: &'a [u8],
}

/// Final pre-registered verdict for a scored unseen dataset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SealedVerdict {
    /// Met both `>= 80%` motion share (or whole-file walking alarm) and `<= 10%` empty share.
    Pass,
    /// Missed at least one pre-registered threshold (published openly).
    Fail,
    /// Missing available motion or empty windows (cannot claim pass or fail).
    Incomplete,
    /// Available windows or coverage fell below minimum evidence requirements.
    InsufficientEvidence,
}

impl SealedVerdict {
    /// Canonical human-readable verdict string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::Incomplete => "INCOMPLETE",
            Self::InsufficientEvidence => "INSUFFICIENT_EVIDENCE",
        }
    }
}

/// Aggregate score-only verdict receipt bound to the exact pre-opening queue SHA-256.
#[derive(Debug, Clone, PartialEq)]
pub struct SealedDatasetVerdict {
    /// Dataset ID from the committed queue plan.
    pub dataset_id: String,
    /// SHA-256 digest of the committed queue plan JSON.
    pub plan_sha256: String,
    /// Fixed detector ID (`b7-motion-share`).
    pub detector_id: String,
    /// Number of checksum-verified files scored.
    pub files_scored: usize,
    /// Available `Motion` windows evaluated.
    pub motion_available_windows: u64,
    /// Share of available `Motion` windows in alarm (`None` if 0 available).
    pub motion_alarm_share: Option<f64>,
    /// Available `Empty` windows evaluated.
    pub empty_available_windows: u64,
    /// Share of available `Empty` windows in alarm (`None` if 0 available).
    pub empty_alarm_share: Option<f64>,
    /// Rising-edge false alarm count across `Empty` files.
    pub empty_false_alarms: u64,
    /// Two-sided Garwood 95% upper bound on empty false alarms per hour.
    pub empty_far_upper_95_per_hour: Option<f64>,
    /// Available `Still` windows evaluated (reported separately; never hit or false alarm).
    pub still_available_windows: u64,
    /// Share of available `Still` windows in alarm (`None` if 0 available).
    pub still_alarm_share: Option<f64>,
    /// Count of `MotionWholeFileAnyAlarm` files scored.
    pub whole_file_walking_files: usize,
    /// Count of `MotionWholeFileAnyAlarm` files that raised at least one alarm.
    pub whole_file_walking_alarmed: usize,
    /// Total unavailable (abstained) windows across all files (reported, never dropped).
    pub unavailable_windows: u64,
    /// Total windows emitted across all files.
    pub total_windows: u64,
    /// Final pre-registered verdict.
    pub verdict: SealedVerdict,
}

/// Verify SHA-256 checksums before invoking the `.npz` reader, then score with `b7-motion-share`.
///
/// Refuses to score any dataset whose queue entry is still blocked (`!dataset.is_go()`),
/// and refuses to open any file whose SHA-256 disagrees with `expected_sha256`.
///
/// # Errors
/// Returns [`CoreError::Format`] if the dataset is missing/blocked, a checksum mismatches,
/// or `.npz` decoding fails.
pub fn score_sealed_npz_files(
    plan: &SealedMotionQueuePlan,
    dataset_id: &str,
    files: &[SealedFileInput<'_>],
    source: SourceKind,
) -> Result<SealedDatasetVerdict, CoreError> {
    let ds = plan
        .dataset(dataset_id)
        .ok_or_else(|| CoreError::Format(format!("unknown queued dataset '{dataset_id}'")))?;
    if !ds.is_go() {
        return Err(CoreError::Format(format!(
            "refusing to score blocked dataset '{}' (reader={}, license={}, gate={})",
            ds.id,
            ds.reader_status.as_str(),
            ds.license_status.as_str(),
            ds.gate.as_str(),
        )));
    }
    if files.is_empty() {
        return Err(CoreError::Format(
            "no files supplied for scoring".to_owned(),
        ));
    }

    // Step 1: verify EVERY file checksum BEFORE invoking any parser.
    for file in files {
        if !is_valid_sha256_hex(file.expected_sha256) {
            return Err(CoreError::Format(format!(
                "invalid expected_sha256 format on '{}'",
                file.name
            )));
        }
        let actual = sha256_hex(file.bytes);
        if actual != file.expected_sha256 {
            return Err(CoreError::Format(format!(
                "checksum mismatch before reader ran on '{}': expected {}, got {}",
                file.name, file.expected_sha256, actual
            )));
        }
    }

    // Step 2: decode each verified file via pure-Rust npz_csi reader (MACs scrubbed at boundary).
    let mut decoded: Vec<(SealedFileLabel, Vec<CsiFrame>)> = Vec::with_capacity(files.len());
    for file in files {
        if !looks_like_npz(file.bytes) {
            return Err(CoreError::Format(format!(
                "file '{}' does not have a valid ZIP/NPZ header",
                file.name
            )));
        }
        let frames = parse_npz_csi_bytes(file.bytes, source)?;
        decoded.push((file.label, frames));
    }

    Ok(score_sealed_frames(plan, dataset_id, &decoded))
}

/// Score already-decoded CSI frame sequences under the committed queue plan's frozen `b7` rule.
#[must_use]
pub fn score_sealed_frames(
    plan: &SealedMotionQueuePlan,
    dataset_id: &str,
    recordings: &[(SealedFileLabel, Vec<CsiFrame>)],
) -> SealedDatasetVerdict {
    let mut motion_avail: u64 = 0;
    let mut motion_alarm: u64 = 0;
    let mut empty_avail: u64 = 0;
    let mut empty_alarm: u64 = 0;
    let mut empty_false_alarms: u64 = 0;
    let mut still_avail: u64 = 0;
    let mut still_alarm: u64 = 0;
    let mut whole_files: usize = 0;
    let mut whole_alarmed: usize = 0;
    let mut unavailable_windows: u64 = 0;
    let mut total_windows: u64 = 0;

    for (label, frames) in recordings {
        let verdicts = detect_motion(frames);
        let mut prev_empty_alarm = false;
        let mut file_saw_alarm = false;

        for w in &verdicts {
            total_windows = total_windows.saturating_add(1);
            match w.verdict {
                MotionVerdict::Abstain(_) => {
                    unavailable_windows = unavailable_windows.saturating_add(1);
                    prev_empty_alarm = false;
                }
                MotionVerdict::ChangeDetected { .. } => {
                    file_saw_alarm = true;
                    match label {
                        SealedFileLabel::Motion => {
                            motion_avail = motion_avail.saturating_add(1);
                            motion_alarm = motion_alarm.saturating_add(1);
                        }
                        SealedFileLabel::Empty => {
                            empty_avail = empty_avail.saturating_add(1);
                            empty_alarm = empty_alarm.saturating_add(1);
                            if !prev_empty_alarm {
                                empty_false_alarms = empty_false_alarms.saturating_add(1);
                            }
                            prev_empty_alarm = true;
                        }
                        SealedFileLabel::Still => {
                            still_avail = still_avail.saturating_add(1);
                            still_alarm = still_alarm.saturating_add(1);
                        }
                        SealedFileLabel::MotionWholeFileAnyAlarm => {}
                    }
                }
                MotionVerdict::NoChangeDetected { .. } => {
                    prev_empty_alarm = false;
                    match label {
                        SealedFileLabel::Motion => {
                            motion_avail = motion_avail.saturating_add(1);
                        }
                        SealedFileLabel::Empty => {
                            empty_avail = empty_avail.saturating_add(1);
                        }
                        SealedFileLabel::Still => {
                            still_avail = still_avail.saturating_add(1);
                        }
                        SealedFileLabel::MotionWholeFileAnyAlarm => {}
                    }
                }
            }
        }

        if matches!(label, SealedFileLabel::MotionWholeFileAnyAlarm) {
            whole_files += 1;
            if file_saw_alarm {
                whole_alarmed += 1;
            }
        }
    }

    let motion_alarm_share =
        (motion_avail > 0).then_some(motion_alarm as f64 / motion_avail as f64);
    let empty_alarm_share = (empty_avail > 0).then_some(empty_alarm as f64 / empty_avail as f64);
    let still_alarm_share = (still_avail > 0).then_some(still_alarm as f64 / still_avail as f64);
    let empty_far_upper_95_per_hour = if empty_avail > 0 {
        let hours = (empty_avail as f64 * WINDOW_HOP_S) / 3_600.0;
        Some(garwood_poisson_rate_ci95(empty_false_alarms, hours).upper)
    } else {
        None
    };

    let rule = &plan.scoring_rule;
    let empty_ok = empty_alarm_share.map(|s| s <= rule.max_empty_alarm_share);
    let motion_ok = if let Some(share) = motion_alarm_share {
        Some(share >= rule.min_motion_alarm_share)
    } else if whole_files > 0 {
        Some(whole_alarmed == whole_files)
    } else {
        None
    };

    let verdict = match (empty_ok, motion_ok) {
        (Some(true), Some(true)) => SealedVerdict::Pass,
        (Some(false), _) | (_, Some(false)) => SealedVerdict::Fail,
        _ => SealedVerdict::Incomplete,
    };

    SealedDatasetVerdict {
        dataset_id: dataset_id.to_owned(),
        plan_sha256: plan.plan_sha256.clone(),
        detector_id: rule.detector_id.clone(),
        files_scored: recordings.len(),
        motion_available_windows: motion_avail,
        motion_alarm_share,
        empty_available_windows: empty_avail,
        empty_alarm_share,
        empty_false_alarms,
        empty_far_upper_95_per_hour,
        still_available_windows: still_avail,
        still_alarm_share,
        whole_file_walking_files: whole_files,
        whole_file_walking_alarmed: whole_alarmed,
        unavailable_windows,
        total_windows,
        verdict,
    }
}

fn parse_scoring_rule(obj: &Json) -> Result<FrozenScoringRule, CoreError> {
    let detector_id = req_str(obj, "detector_id")?;
    if detector_id != DETECTOR_ID {
        return Err(CoreError::Format(format!(
            "frozen scoring rule must use '{DETECTOR_ID}', found '{detector_id}'"
        )));
    }
    let trigger_threshold = req_f64(obj, "trigger_threshold")?;
    let hold_threshold = req_f64(obj, "hold_threshold")?;
    if (trigger_threshold - TRIGGER).abs() > 1e-9 || (hold_threshold - HOLD).abs() > 1e-9 {
        return Err(CoreError::Format(
            "scoring rule thresholds drifted from frozen motion.rs constants".to_owned(),
        ));
    }
    let step_ms = req_u64(obj, "step_ms")?;
    let window_steps = req_u64(obj, "window_steps")?;
    let min_filled_steps = req_u64(obj, "min_filled_steps")?;
    if step_ms != 50 || window_steps != 80 || min_filled_steps != 48 {
        return Err(CoreError::Format(
            "scoring rule window geometry drifted from frozen 50ms / 80-step / 48-filled contract"
                .to_owned(),
        ));
    }
    let min_motion_alarm_share = req_f64(obj, "min_motion_alarm_share")?;
    let max_empty_alarm_share = req_f64(obj, "max_empty_alarm_share")?;
    if (min_motion_alarm_share - FROZEN_MIN_MOTION_SHARE).abs() > 1e-9
        || (max_empty_alarm_share - FROZEN_MAX_EMPTY_SHARE).abs() > 1e-9
    {
        return Err(CoreError::Format(
            "scoring rule pass thresholds drifted from 80% motion / 10% empty".to_owned(),
        ));
    }
    let brescia_rule_retained = req_bool(obj, "brescia_rule_retained")?;
    if !brescia_rule_retained {
        return Err(CoreError::Format(
            "scoring rule must keep brescia_rule_retained=true".to_owned(),
        ));
    }
    Ok(FrozenScoringRule {
        detector_id: detector_id.to_owned(),
        trigger_threshold,
        hold_threshold,
        step_ms,
        window_steps,
        min_filled_steps,
        min_motion_alarm_share,
        max_empty_alarm_share,
        still_presence_policy: req_str(obj, "still_presence_policy")?.to_owned(),
        unavailable_window_policy: req_str(obj, "unavailable_window_policy")?.to_owned(),
        whole_file_motion_policy: req_str(obj, "whole_file_motion_policy")?.to_owned(),
        brescia_rule_retained,
    })
}

fn parse_dataset(obj: &Json) -> Result<QueuedDataset, CoreError> {
    let reader_raw = req_str(obj, "reader_status")?;
    let reader_status = ReaderStatus::parse(reader_raw)
        .ok_or_else(|| CoreError::Format(format!("unknown reader_status '{reader_raw}'")))?;
    let lic_raw = req_str(obj, "license_status")?;
    let license_status = LicenseStatus::parse(lic_raw)
        .ok_or_else(|| CoreError::Format(format!("unknown license_status '{lic_raw}'")))?;
    let gate_raw = req_str(obj, "gate")?;
    let gate = QueueGate::parse(gate_raw)
        .ok_or_else(|| CoreError::Format(format!("unknown gate '{gate_raw}'")))?;

    let mut exploratory = Vec::new();
    if let Some(arr) = obj.get("exploratory_only_detectors").and_then(Json::arr) {
        for item in arr {
            let name = item.str().ok_or_else(|| {
                CoreError::Format("exploratory_only_detectors entries must be strings".to_owned())
            })?;
            exploratory.push(name.to_owned());
        }
    }

    Ok(QueuedDataset {
        order: req_u64(obj, "order")?,
        id: req_str(obj, "id")?.to_owned(),
        name: req_str(obj, "name")?.to_owned(),
        source_kind: req_str(obj, "source_kind")?.to_owned(),
        source_ref: req_str(obj, "source_ref")?.to_owned(),
        pinned_revision: req_str(obj, "pinned_revision")?.to_owned(),
        reported_bytes: req_u64(obj, "reported_bytes")?,
        reported_files: req_u64(obj, "reported_files")?,
        checksum_kind: req_str(obj, "checksum_kind")?.to_owned(),
        reader_status,
        reader_module: req_str(obj, "reader_module")?.to_owned(),
        license_status,
        gate,
        exploratory_only_detectors: exploratory,
        scope_note: req_str(obj, "scope_note")?.to_owned(),
    })
}

fn req_str<'a>(obj: &'a Json, key: &str) -> Result<&'a str, CoreError> {
    obj.get(key)
        .and_then(Json::str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| CoreError::Format(format!("missing or empty string field '{key}'")))
}

fn req_f64(obj: &Json, key: &str) -> Result<f64, CoreError> {
    let val = obj
        .get(key)
        .and_then(Json::num)
        .ok_or_else(|| CoreError::Format(format!("missing numeric field '{key}'")))?;
    if !val.is_finite() {
        return Err(CoreError::Format(format!("non-finite number for '{key}'")));
    }
    Ok(val)
}

fn req_u64(obj: &Json, key: &str) -> Result<u64, CoreError> {
    let val = req_f64(obj, key)?;
    if val < 0.0 || val.fract() != 0.0 || val > ((1u64 << 53) as f64) {
        return Err(CoreError::Format(format!(
            "field '{key}' must be an exact non-negative integer"
        )));
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok(val as u64)
}

fn req_bool(obj: &Json, key: &str) -> Result<bool, CoreError> {
    match obj.get(key) {
        Some(Json::Bool(flag)) => Ok(*flag),
        _ => Err(CoreError::Format(format!("missing boolean field '{key}'"))),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::npz_csi::{encode_npy_i8_2d, encode_npy_u64_1d, encode_stored_npz};

    const COMMITTED_PLAN: &str = include_str!("../../../docs/sealed-motion-queue.json");

    fn synthetic_npz(frames: usize, subcarriers: usize, moving: bool, step_us: u64) -> Vec<u8> {
        let mut csi = Vec::with_capacity(frames * subcarriers * 2);
        let mut ticks = Vec::with_capacity(frames);
        let mut seed: u64 = if moving { 0x1234_5678 } else { 0x8765_4321 };
        for t in 0..frames {
            ticks.push((t as u64) * step_us);
            let phase = (t as f64) * 0.12;
            for sc in 0..subcarriers {
                seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                let noise = (((seed >> 33) as i64 % 5) - 2) as f64;
                let base_i = if moving {
                    60.0 + 35.0 * (phase + (sc as f64) * 0.25).sin() + noise
                } else {
                    60.0 + noise
                };
                let base_q = if moving {
                    40.0 + 30.0 * (phase + (sc as f64) * 0.25).cos() - noise
                } else {
                    40.0 - noise
                };
                csi.push(base_i.round().clamp(-120.0, 120.0) as i8);
                csi.push(base_q.round().clamp(-120.0, 120.0) as i8);
            }
        }
        let npy_csi = encode_npy_i8_2d(frames, subcarriers * 2, &csi);
        let npy_ts = encode_npy_u64_1d(&ticks);
        encode_stored_npz(&[("csi_data.npy", &npy_csi), ("device_ticks_us.npy", &npy_ts)])
    }

    #[test]
    fn committed_queue_plan_validates_retains_brescia_and_stays_honest_no_go() {
        let plan = SealedMotionQueuePlan::parse_json(COMMITTED_PLAN).unwrap();
        assert_eq!(plan.issue, 23);
        assert!(!plan.unseen_files_opened);
        assert_eq!(plan.datasets.len(), 4);
        assert_eq!(plan.ready_count(), 0);
        assert!(plan.dataset(BRESCIA_DATASET_ID).is_some());
        let esp = plan.dataset("espectre-corpus").unwrap();
        assert_eq!(esp.reader_status, ReaderStatus::ReaderExists);
        assert_eq!(esp.gate, QueueGate::BlockedOnDataTerms);
        assert_eq!(esp.exploratory_only_detectors, vec!["b1-espectre-mvs"]);
    }

    #[test]
    fn refuses_dropping_brescia_and_refuses_scoring_blocked_or_tampered_archives() {
        // Removing Brescia violates pre-registration retention invariant.
        let no_brescia = COMMITTED_PLAN.replace(BRESCIA_DATASET_ID, "other-dataset");
        assert!(SealedMotionQueuePlan::parse_json(&no_brescia).is_err());

        // Scoring a blocked dataset refuses before opening files.
        let plan = SealedMotionQueuePlan::parse_json(COMMITTED_PLAN).unwrap();
        let npz = synthetic_npz(300, 16, false, 50_000);
        let digest = sha256_hex(&npz);
        let files = [SealedFileInput {
            name: "empty.npz",
            expected_sha256: &digest,
            label: SealedFileLabel::Empty,
            bytes: &npz,
        }];
        let blocked_err =
            score_sealed_npz_files(&plan, "espectre-corpus", &files, SourceKind::Synthetic)
                .unwrap_err();
        assert!(blocked_err.to_string().contains("blocked dataset"));

        // On a synthetic cleared copy of the plan, checksum mismatch fails BEFORE reader runs.
        let cleared_json = COMMITTED_PLAN
            .replace("pending_author_confirmation", "cleared_cc_by_4_0")
            .replace("blocked_on_data_terms", "ready");
        let cleared_plan = SealedMotionQueuePlan::parse_json(&cleared_json).unwrap();
        assert_eq!(cleared_plan.ready_count(), 1);
        let bad_hash = "0".repeat(64);
        let bad_files = [SealedFileInput {
            name: "tampered.npz",
            expected_sha256: &bad_hash,
            label: SealedFileLabel::Empty,
            bytes: b"not-even-a-zip",
        }];
        let checksum_err = score_sealed_npz_files(
            &cleared_plan,
            "espectre-corpus",
            &bad_files,
            SourceKind::Synthetic,
        )
        .unwrap_err();
        assert!(checksum_err.to_string().contains("checksum mismatch"));
    }

    #[test]
    fn end_to_end_synthetic_npz_scoring_separates_still_and_reports_unavailable_and_failures() {
        let cleared_json = COMMITTED_PLAN
            .replace("pending_author_confirmation", "cleared_cc_by_4_0")
            .replace("blocked_on_data_terms", "ready");
        let plan = SealedMotionQueuePlan::parse_json(&cleared_json).unwrap();

        // 15 seconds at 20 Hz (50 ms step) = 300 frames.
        let empty_npz = synthetic_npz(300, 16, false, 50_000);
        let motion_npz = synthetic_npz(300, 16, true, 50_000);
        // Still-presence synthetic file deliberately has motion-like ripple to prove it does
        // NOT count as an empty false alarm or a motion hit.
        let still_npz = synthetic_npz(300, 16, true, 50_000);
        // Low-rate recording (250 ms step -> only 16 steps/4s < 48 min_filled) yields unavailable windows.
        let sparse_npz = synthetic_npz(60, 16, true, 250_000);

        let h_empty = sha256_hex(&empty_npz);
        let h_motion = sha256_hex(&motion_npz);
        let h_still = sha256_hex(&still_npz);
        let h_sparse = sha256_hex(&sparse_npz);

        let pass_files = [
            SealedFileInput {
                name: "empty.npz",
                expected_sha256: &h_empty,
                label: SealedFileLabel::Empty,
                bytes: &empty_npz,
            },
            SealedFileInput {
                name: "motion.npz",
                expected_sha256: &h_motion,
                label: SealedFileLabel::Motion,
                bytes: &motion_npz,
            },
            SealedFileInput {
                name: "still.npz",
                expected_sha256: &h_still,
                label: SealedFileLabel::Still,
                bytes: &still_npz,
            },
            SealedFileInput {
                name: "sparse.npz",
                expected_sha256: &h_sparse,
                label: SealedFileLabel::Motion,
                bytes: &sparse_npz,
            },
        ];
        let pass_verdict =
            score_sealed_npz_files(&plan, "espectre-corpus", &pass_files, SourceKind::Synthetic)
                .unwrap();
        assert_eq!(pass_verdict.verdict, SealedVerdict::Pass);
        assert_eq!(pass_verdict.empty_false_alarms, 0);
        assert!(pass_verdict.motion_alarm_share.unwrap() >= 0.80);
        assert!(pass_verdict.empty_alarm_share.unwrap() <= 0.10);
        // Still presence was tracked separately without tainting empty false alarms.
        assert!(pass_verdict.still_available_windows > 0);
        assert!(pass_verdict.still_alarm_share.unwrap() > 0.50);
        // Sparse recording reported unavailable windows explicitly instead of dropping them.
        assert!(pass_verdict.unavailable_windows > 0);

        // Negative control: moving signal labeled Empty must produce an honest FAIL verdict.
        let fail_files = [
            SealedFileInput {
                name: "false-alarm-empty.npz",
                expected_sha256: &h_motion,
                label: SealedFileLabel::Empty,
                bytes: &motion_npz,
            },
            SealedFileInput {
                name: "motion.npz",
                expected_sha256: &h_motion,
                label: SealedFileLabel::Motion,
                bytes: &motion_npz,
            },
        ];
        let fail_verdict =
            score_sealed_npz_files(&plan, "espectre-corpus", &fail_files, SourceKind::Synthetic)
                .unwrap();
        assert_eq!(fail_verdict.verdict, SealedVerdict::Fail);
        assert!(fail_verdict.empty_alarm_share.unwrap() > 0.10);

        // Whole-file walking label scores as any-alarm-while-walking alongside Empty false-alarm check.
        let whole_files = [
            SealedFileInput {
                name: "intel-empty.npz",
                expected_sha256: &h_empty,
                label: SealedFileLabel::Empty,
                bytes: &empty_npz,
            },
            SealedFileInput {
                name: "intel-walking.npz",
                expected_sha256: &h_motion,
                label: SealedFileLabel::MotionWholeFileAnyAlarm,
                bytes: &motion_npz,
            },
        ];
        let whole_verdict = score_sealed_npz_files(
            &plan,
            "espectre-corpus",
            &whole_files,
            SourceKind::Synthetic,
        )
        .unwrap();
        assert_eq!(whole_verdict.verdict, SealedVerdict::Pass);
        assert_eq!(whole_verdict.whole_file_walking_files, 1);
        assert_eq!(whole_verdict.whole_file_walking_alarmed, 1);
    }
}
