//! Unseen-recording batch manifest, split-integrity guard, statistical intervals, and
//! deterministic verdict receipts for the Issue #23 sealed motion queue.
//!
//! Enforces strict unseen/held-out split integrity before any parser runs:
//! - Binds every batch manifest cryptographically to the committed queue plan's SHA-256.
//! - Rejects seen design dataset IDs and design-recording SHA-256 hashes (leakage guard).
//! - Rejects duplicate recording SHA-256 hashes and duplicate or traversal paths.
//! - Verifies every archive's SHA-256 before invoking the pure-Rust `.npz` reader.
//! - Computes Wilson 95% intervals (exact one-sided Clopper-Pearson at 0% / 100%) in
//!   independent non-overlapping 4-second window units, paired motion-vs-empty delta
//!   intervals, and honest `INSUFFICIENT_EVIDENCE` / `INCOMPLETE` / `FAIL` / `PASS` verdicts.

use std::fmt::Write as _;

use crate::csi::MotionVerdict;
use crate::csi_eval::garwood_poisson_rate_ci95;
use crate::error::CoreError;
use crate::heldout_motion::{QUIET_NEVER_EMPTY_DISCLAIMER, SEEN_DESIGN_DATASETS};
use crate::json::Json;
use crate::motion::detect_motion;
use crate::npz_csi::{
    encode_npy_i8_2d, encode_npy_u64_1d, encode_stored_npz, looks_like_npz, parse_npz_csi_bytes,
};
use crate::provenance::SourceKind;
use crate::sealed_queue::{
    BRESCIA_DATASET_ID, SealedFileLabel, SealedMotionQueuePlan, SealedVerdict,
};
use crate::sha256::sha256_hex;

/// Versioned schema identifier for unseen-recording batch scoring manifests.
pub const SEALED_BATCH_MANIFEST_SCHEMA: &str = "seefi.sealed-batch-manifest.v1";
/// Versioned schema identifier for deterministic batch verdict receipts.
pub const SEALED_BATCH_RECEIPT_SCHEMA: &str = "seefi.sealed-batch-receipt.v1";
/// Overlapping 0.5 s hops per 4.0 s `b7-motion-share` window (`4.0 / 0.5 = 8`).
pub const NON_OVERLAPPING_HOPS_PER_WINDOW: f64 = 8.0;
/// Default minimum available windows required per scored class (8 s = 2 independent 4 s blocks).
pub const DEFAULT_MIN_AVAILABLE_WINDOWS_PER_CLASS: u64 = 16;
/// Default minimum available (non-abstained) window coverage fraction required to claim `PASS`.
pub const DEFAULT_MIN_AVAILABLE_COVERAGE: f64 = 0.50;
/// Fixed step spacing between consecutive `b7-motion-share` windows (0.5 s).
const WINDOW_HOP_S: f64 = 0.5;
const MAX_BATCH_MANIFEST_BYTES: usize = 256 * 1024;
const MAX_BATCH_ENTRIES: usize = 512;
const MAX_DESIGN_DENYLIST_HASHES: usize = 4_096;
/// Maximum allowed raw size of a single `.npz` recording loaded for batch scoring (64 MiB).
pub const MAX_BATCH_RECORDING_BYTES: usize = 64 * 1024 * 1024;

/// Statistical method used to compute a 95% alarm-share confidence interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntervalMethod {
    /// Wilson 95% score interval (`z = 1.96`) for interior counts `0 < k < n`.
    Wilson95,
    /// Exact one-sided 95% Clopper-Pearson bound at 0% (`1 - 0.05^(1/n)`) or 100% (`0.05^(1/n)`).
    ClopperPearsonOneSided95,
}

impl IntervalMethod {
    /// Canonical machine-readable identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Wilson95 => "wilson95",
            Self::ClopperPearsonOneSided95 => "clopper_pearson_upper95",
        }
    }
}

/// 95% confidence interval for an alarm share expressed in independent 4-second window units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShareInterval95 {
    /// Observed alarm share (`alarm_windows / available_windows`) in `[0.0, 1.0]`.
    pub share: f64,
    /// Lower 95% bound in `[0.0, 1.0]`.
    pub lower_95: f64,
    /// Upper 95% bound in `[0.0, 1.0]`.
    pub upper_95: f64,
    /// Total available (non-abstained) overlapping 0.5 s windows.
    pub available_windows: u64,
    /// Total available windows that raised `ChangeDetected`.
    pub alarm_windows: u64,
    /// Effective independent 4.0 s window units (`(available_windows / 8.0).max(1.0)`).
    pub effective_n: f64,
    /// Interval method (`wilson95` inside `(0, 1)`, exact one-sided Clopper-Pearson at 0% / 100%).
    pub method: IntervalMethod,
}

/// Conservative paired difference interval between motion alarm share and empty alarm share.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PairedMotionDelta95 {
    /// Point difference `motion_share - empty_share` in `[-1.0, 1.0]`.
    pub delta: f64,
    /// Conservative 95% lower bound `motion_lo - empty_hi` clamped to `[-1.0, 1.0]`.
    pub lower_95: f64,
    /// Conservative 95% upper bound `motion_hi - empty_lo` clamped to `[-1.0, 1.0]`.
    pub upper_95: f64,
    /// Whether the entire conservative difference interval stays strictly above zero.
    pub separated_above_zero: bool,
}

/// Compute a 95% confidence interval for an alarm share in non-overlapping 4-second window units.
///
/// Returns `None` when `available_windows == 0`.
#[must_use]
pub fn compute_share_interval_95(
    alarm_windows: u64,
    available_windows: u64,
) -> Option<ShareInterval95> {
    if available_windows == 0 {
        return None;
    }
    let clamped_alarm = alarm_windows.min(available_windows);
    let share = clamped_alarm as f64 / available_windows as f64;
    let effective_n = (available_windows as f64 / NON_OVERLAPPING_HOPS_PER_WINDOW).max(1.0);
    let (lower_95, upper_95, method) = if clamped_alarm == 0 {
        let hi = (1.0 - 0.05_f64.powf(1.0 / effective_n)).clamp(0.0, 1.0);
        (0.0, hi, IntervalMethod::ClopperPearsonOneSided95)
    } else if clamped_alarm == available_windows {
        let lo = 0.05_f64.powf(1.0 / effective_n).clamp(0.0, 1.0);
        (lo, 1.0, IntervalMethod::ClopperPearsonOneSided95)
    } else {
        const Z: f64 = 1.96;
        let z2 = Z * Z;
        let denom = 1.0 + z2 / effective_n;
        let center = (share + z2 / (2.0 * effective_n)) / denom;
        let half = (Z / denom)
            * ((share * (1.0 - share)) / effective_n + z2 / (4.0 * effective_n * effective_n))
                .sqrt();
        (
            (center - half).clamp(0.0, 1.0),
            (center + half).clamp(0.0, 1.0),
            IntervalMethod::Wilson95,
        )
    };
    Some(ShareInterval95 {
        share,
        lower_95,
        upper_95,
        available_windows,
        alarm_windows: clamped_alarm,
        effective_n,
        method,
    })
}

/// Compute a conservative paired difference interval between motion and empty alarm shares.
#[must_use]
pub fn compute_paired_motion_delta_95(
    motion: ShareInterval95,
    empty: ShareInterval95,
) -> PairedMotionDelta95 {
    let delta = (motion.share - empty.share).clamp(-1.0, 1.0);
    let lower_95 = (motion.lower_95 - empty.upper_95).clamp(-1.0, 1.0);
    let upper_95 = (motion.upper_95 - empty.lower_95).clamp(-1.0, 1.0);
    PairedMotionDelta95 {
        delta,
        lower_95,
        upper_95,
        separated_above_zero: lower_95 > 0.0,
    }
}

/// Evidence sufficiency thresholds for batch unseen-recording verdicts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BatchEvidenceConfig {
    /// Minimum available windows required in each scored class (`Motion`, `Empty`).
    pub min_available_windows_per_class: u64,
    /// Minimum overall available (non-abstained) coverage fraction in `[0.0, 1.0]`.
    pub min_available_coverage: f64,
}

impl Default for BatchEvidenceConfig {
    fn default() -> Self {
        Self {
            min_available_windows_per_class: DEFAULT_MIN_AVAILABLE_WINDOWS_PER_CLASS,
            min_available_coverage: DEFAULT_MIN_AVAILABLE_COVERAGE,
        }
    }
}

/// One file entry inside a `seefi.sealed-batch-manifest.v1` JSON document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedBatchEntry {
    /// Safe relative path inside the caller-supplied data directory.
    pub path: String,
    /// Expected lowercase 64-hex SHA-256 digest checked before decoding.
    pub sha256: String,
    /// Pre-registered file label (`empty`, `still`, `motion`, or `motion_whole_file_any_alarm`).
    pub label: SealedFileLabel,
}

/// Validated unseen-recording batch manifest cryptographically bound to a queue plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedBatchManifest {
    /// Schema identifier (`seefi.sealed-batch-manifest.v1`).
    pub schema: String,
    /// SHA-256 digest of the frozen `SealedMotionQueuePlan` this batch belongs to.
    pub plan_sha256: String,
    /// SHA-256 digest of this exact batch manifest JSON text.
    pub manifest_sha256: String,
    /// Queued dataset identifier inside the bound queue plan.
    pub dataset_id: String,
    /// Lowercase 64-hex SHA-256 digests of design/training recordings forbidden in this batch.
    pub design_recording_sha256s: Vec<String>,
    /// Ordered, deduplicated unseen recording entries.
    pub entries: Vec<SealedBatchEntry>,
}

/// Per-file scoring summary emitted inside a [`SealedBatchReceipt`].
#[derive(Debug, Clone, PartialEq)]
pub struct SealedFileScore {
    /// Relative recording path from the batch manifest.
    pub path: String,
    /// Verified lowercase 64-hex SHA-256 digest of the raw recording bytes.
    pub sha256: String,
    /// Pre-registered ground-truth label.
    pub label: SealedFileLabel,
    /// Available (non-abstained) windows produced by `b7-motion-share`.
    pub available_windows: u64,
    /// Available windows in alarm (`ChangeDetected`).
    pub alarm_windows: u64,
    /// Abstained (`unavailable`) windows reported explicitly, never dropped.
    pub unavailable_windows: u64,
    /// Share of available windows in alarm (`None` if 0 available).
    pub alarm_share: Option<f64>,
}

/// Deterministic batch motion verdict receipt bound to both plan and manifest SHA-256 digests.
#[derive(Debug, Clone, PartialEq)]
pub struct SealedBatchReceipt {
    /// Schema tag (`seefi.sealed-batch-receipt.v1`).
    pub schema: String,
    /// Queued dataset identifier.
    pub dataset_id: String,
    /// SHA-256 digest of the committed queue plan JSON.
    pub plan_sha256: String,
    /// SHA-256 digest of the batch manifest JSON.
    pub manifest_sha256: String,
    /// Fixed detector identifier (`b7-motion-share`).
    pub detector_id: String,
    /// Whether this receipt was generated on synthetic rehearsal data rather than real unseen files.
    pub is_synthetic_rehearsal: bool,
    /// Detectors tagged exploratory-only on this dataset (e.g. `b1-espectre-mvs` on ESPectre).
    pub exploratory_only_detectors: Vec<String>,
    /// Number of verified unseen files scored.
    pub files_scored: usize,
    /// Per-file deterministic breakdown in manifest order.
    pub per_file: Vec<SealedFileScore>,
    /// 95% interval for `Motion` alarm share (`None` if 0 available motion windows).
    pub motion_ci: Option<ShareInterval95>,
    /// 95% interval for `Empty` alarm share (`None` if 0 available empty windows).
    pub empty_ci: Option<ShareInterval95>,
    /// 95% interval for `Still` alarm share (reported separately; neither hit nor false alarm).
    pub still_ci: Option<ShareInterval95>,
    /// Conservative paired motion-vs-empty difference interval.
    pub paired_delta_ci: Option<PairedMotionDelta95>,
    /// Rising-edge false-alarm count across `Empty` files.
    pub empty_false_alarms: u64,
    /// Exact Garwood 95% upper bound on empty false alarms per hour.
    pub empty_far_upper_95_per_hour: Option<f64>,
    /// Count of `MotionWholeFileAnyAlarm` files scored.
    pub whole_file_walking_files: usize,
    /// Count of `MotionWholeFileAnyAlarm` files that raised at least one alarm.
    pub whole_file_walking_alarmed: usize,
    /// Total abstained (`unavailable`) windows across all files.
    pub unavailable_windows: u64,
    /// Total windows emitted across all files.
    pub total_windows: u64,
    /// Fraction of emitted windows that were available (`0.0` if `total_windows == 0`).
    pub available_coverage: f64,
    /// Final pre-registered verdict.
    pub verdict: SealedVerdict,
    /// Plain-English explanation of why this verdict was assigned.
    pub verdict_reason: String,
    /// Explicit quiet-never-means-empty epistemic disclaimer.
    pub quiet_disclaimer: &'static str,
}

/// Summary of the offline Issue #23 synthetic rehearsal and planted negative-control suite.
#[derive(Debug, Clone, PartialEq)]
pub struct SealedQueueRehearsalReport {
    /// Total verification gates passed (all 8 must pass for `Ok`).
    pub gates_passed: usize,
    /// Total verification gates executed (`8`).
    pub gates_total: usize,
    /// Passing synthetic batch receipt produced by Gate 3.
    pub pass_receipt: SealedBatchReceipt,
    /// Sparse synthetic batch receipt produced by Gate 8 (`INSUFFICIENT_EVIDENCE`).
    pub sparse_receipt: SealedBatchReceipt,
    /// Noisy-empty synthetic batch receipt produced by Gate 8 (`FAIL`).
    pub fail_receipt: SealedBatchReceipt,
    /// One-line summaries of all executed gates.
    pub gate_notes: Vec<String>,
}

/// Returns `true` strictly when `s` is an exact 64-character lowercase hexadecimal SHA-256 digest.
#[must_use]
pub fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Returns `true` if `dataset_id` matches a previously seen design dataset.
#[must_use]
pub fn is_seen_design_dataset(dataset_id: &str) -> bool {
    let lower = dataset_id.to_ascii_lowercase();
    SEEN_DESIGN_DATASETS.iter().any(|seen| lower.contains(seen))
}

fn validate_relative_entry_path(path: &str) -> Result<(), CoreError> {
    if path.is_empty()
        || path.len() > 256
        || path.starts_with('/')
        || path.starts_with('\\')
        || path.contains(':')
        || path.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(CoreError::Format(format!(
            "invalid relative batch entry path '{path}'"
        )));
    }
    for segment in path.split(['/', '\\']) {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(CoreError::Format(format!(
                "path traversal or empty segment rejected in batch entry '{path}'"
            )));
        }
    }
    Ok(())
}

fn parse_file_label(raw: &str) -> Result<SealedFileLabel, CoreError> {
    match raw {
        "empty" => Ok(SealedFileLabel::Empty),
        "still" => Ok(SealedFileLabel::Still),
        "motion" => Ok(SealedFileLabel::Motion),
        "motion_whole_file_any_alarm" => Ok(SealedFileLabel::MotionWholeFileAnyAlarm),
        _ => Err(CoreError::Format(format!(
            "unknown sealed batch label '{raw}' (expected empty, still, motion, or motion_whole_file_any_alarm)"
        ))),
    }
}

fn label_as_str(label: SealedFileLabel) -> &'static str {
    match label {
        SealedFileLabel::Empty => "empty",
        SealedFileLabel::Still => "still",
        SealedFileLabel::Motion => "motion",
        SealedFileLabel::MotionWholeFileAnyAlarm => "motion_whole_file_any_alarm",
    }
}

impl SealedBatchManifest {
    /// Parse and strictly validate an unseen-recording batch manifest against a committed queue plan.
    ///
    /// # Errors
    /// Fails closed on schema mismatch, plan SHA-256 drift, blocked or seen-design dataset,
    /// invalid SHA-256 format, design-recording hash leakage, duplicate recording hash or path,
    /// or path traversal.
    pub fn parse_json(text: &str, plan: &SealedMotionQueuePlan) -> Result<Self, CoreError> {
        if text.len() > MAX_BATCH_MANIFEST_BYTES || text.as_bytes().contains(&0) {
            return Err(CoreError::Format(
                "sealed batch manifest exceeds byte cap or contains NUL byte".to_owned(),
            ));
        }
        let manifest_sha256 = sha256_hex(text.as_bytes());
        let root = Json::parse(text)?;
        let schema = req_nonempty_str(&root, "schema")?;
        if schema != SEALED_BATCH_MANIFEST_SCHEMA {
            return Err(CoreError::Format(format!(
                "unsupported sealed batch manifest schema '{schema}'"
            )));
        }
        let plan_sha256 = req_nonempty_str(&root, "plan_sha256")?;
        if !is_valid_sha256_hex(plan_sha256) {
            return Err(CoreError::Format(
                "batch manifest plan_sha256 must be 64 lowercase hex characters".to_owned(),
            ));
        }
        if plan_sha256 != plan.plan_sha256 {
            return Err(CoreError::Format(format!(
                "batch manifest plan_sha256 mismatch: manifest has {}, active plan has {}",
                plan_sha256, plan.plan_sha256
            )));
        }

        let dataset_id = req_nonempty_str(&root, "dataset_id")?;
        if is_seen_design_dataset(dataset_id) {
            return Err(CoreError::Format(format!(
                "design-data leakage rejected: dataset '{dataset_id}' was seen during b7 design"
            )));
        }
        let ds = plan.dataset(dataset_id).ok_or_else(|| {
            CoreError::Format(format!(
                "batch manifest dataset '{dataset_id}' is not registered in queue plan"
            ))
        })?;
        if !ds.is_go() {
            return Err(CoreError::Format(format!(
                "refusing batch manifest for blocked dataset '{}' (reader={}, license={}, gate={})",
                ds.id,
                ds.reader_status.as_str(),
                ds.license_status.as_str(),
                ds.gate.as_str(),
            )));
        }

        let mut design_recording_sha256s = Vec::new();
        if let Some(deny_val) = root.get("design_recording_sha256s") {
            let arr = deny_val.arr().ok_or_else(|| {
                CoreError::Format("design_recording_sha256s must be a JSON array".to_owned())
            })?;
            if arr.len() > MAX_DESIGN_DENYLIST_HASHES {
                return Err(CoreError::Format(
                    "design_recording_sha256s exceeds cap".to_owned(),
                ));
            }
            for item in arr {
                let hash = item.str().ok_or_else(|| {
                    CoreError::Format("design_recording_sha256s entries must be strings".to_owned())
                })?;
                if !is_valid_sha256_hex(hash) {
                    return Err(CoreError::Format(format!(
                        "invalid design_recording_sha256s entry '{hash}'"
                    )));
                }
                if !design_recording_sha256s.iter().any(|h| h == hash) {
                    design_recording_sha256s.push(hash.to_owned());
                }
            }
        }

        let raw_entries = root
            .get("entries")
            .and_then(Json::arr)
            .ok_or_else(|| CoreError::Format("missing entries array".to_owned()))?;
        if raw_entries.is_empty() || raw_entries.len() > MAX_BATCH_ENTRIES {
            return Err(CoreError::Format(format!(
                "entries array must contain 1..={MAX_BATCH_ENTRIES} recordings"
            )));
        }

        let mut entries = Vec::with_capacity(raw_entries.len());
        let mut seen_paths: Vec<String> = Vec::with_capacity(raw_entries.len());
        let mut seen_hashes: Vec<String> = Vec::with_capacity(raw_entries.len());

        for item in raw_entries {
            let path = req_nonempty_str(item, "path")?;
            validate_relative_entry_path(path)?;
            if seen_paths.iter().any(|p| p == path) {
                return Err(CoreError::Format(format!(
                    "duplicate batch entry path '{path}'"
                )));
            }
            let sha256 = req_nonempty_str(item, "sha256")?;
            if !is_valid_sha256_hex(sha256) {
                return Err(CoreError::Format(format!(
                    "entry '{path}' has invalid sha256 '{sha256}'"
                )));
            }
            if design_recording_sha256s.iter().any(|d| d == sha256) {
                return Err(CoreError::Format(format!(
                    "design-data leakage rejected: entry '{path}' matches a design-set SHA-256"
                )));
            }
            if seen_hashes.iter().any(|h| h == sha256) {
                return Err(CoreError::Format(format!(
                    "duplicate recording SHA-256 rejected in unseen batch: entry '{path}' repeats {sha256}"
                )));
            }
            let label = parse_file_label(req_nonempty_str(item, "label")?)?;
            seen_paths.push(path.to_owned());
            seen_hashes.push(sha256.to_owned());
            entries.push(SealedBatchEntry {
                path: path.to_owned(),
                sha256: sha256.to_owned(),
                label,
            });
        }

        Ok(Self {
            schema: schema.to_owned(),
            plan_sha256: plan_sha256.to_owned(),
            manifest_sha256,
            dataset_id: dataset_id.to_owned(),
            design_recording_sha256s,
            entries,
        })
    }
}

/// Score a validated unseen-recording `.npz` batch under the committed queue plan's frozen rule.
///
/// Enforces every split-integrity and SHA-256 digest check BEFORE invoking the `.npz` parser,
/// computes Wilson / Clopper-Pearson 95% confidence intervals in non-overlapping 4-second units,
/// and reports `INSUFFICIENT_EVIDENCE` whenever available coverage or class counts fall below
/// the configured minimum evidence thresholds.
///
/// # Errors
/// Fails closed if the plan/manifest binding mismatches, the dataset is blocked or seen in design,
/// raw bytes mismatch their manifest SHA-256, design/duplicate bytes are supplied, or `.npz`
/// decoding fails.
pub fn score_sealed_batch_npz(
    plan: &SealedMotionQueuePlan,
    manifest: &SealedBatchManifest,
    file_bytes: &[&[u8]],
    evidence: BatchEvidenceConfig,
    source: SourceKind,
    is_synthetic_rehearsal: bool,
) -> Result<SealedBatchReceipt, CoreError> {
    if manifest.plan_sha256 != plan.plan_sha256 {
        return Err(CoreError::Format(
            "manifest plan_sha256 no longer matches queue plan".to_owned(),
        ));
    }
    if is_seen_design_dataset(&manifest.dataset_id) {
        return Err(CoreError::Format(format!(
            "design-data leakage rejected: dataset '{}'",
            manifest.dataset_id
        )));
    }
    let ds = plan
        .dataset(&manifest.dataset_id)
        .ok_or_else(|| CoreError::Format(format!("unknown dataset '{}'", manifest.dataset_id)))?;
    if !ds.is_go() {
        return Err(CoreError::Format(format!(
            "refusing to score blocked dataset '{}' (reader={}, license={}, gate={})",
            ds.id,
            ds.reader_status.as_str(),
            ds.license_status.as_str(),
            ds.gate.as_str(),
        )));
    }
    if file_bytes.len() != manifest.entries.len() {
        return Err(CoreError::Format(format!(
            "file count mismatch: manifest lists {}, caller supplied {}",
            manifest.entries.len(),
            file_bytes.len()
        )));
    }

    // Step 1: verify EVERY raw file SHA-256, size cap, denylist, and uniqueness BEFORE parsing.
    let mut verified_hashes: Vec<String> = Vec::with_capacity(file_bytes.len());
    for (entry, bytes) in manifest.entries.iter().zip(file_bytes.iter()) {
        if bytes.len() > MAX_BATCH_RECORDING_BYTES {
            return Err(CoreError::Format(format!(
                "recording '{}' exceeds {} byte cap",
                entry.path, MAX_BATCH_RECORDING_BYTES
            )));
        }
        let actual = sha256_hex(bytes);
        if actual != entry.sha256 {
            return Err(CoreError::Format(format!(
                "checksum mismatch before reader ran on '{}': expected {}, got {}",
                entry.path, entry.sha256, actual
            )));
        }
        if manifest
            .design_recording_sha256s
            .iter()
            .any(|d| d == &actual)
        {
            return Err(CoreError::Format(format!(
                "design-data leakage rejected before reader ran on '{}': matches design SHA-256",
                entry.path
            )));
        }
        if verified_hashes.iter().any(|h| h == &actual) {
            return Err(CoreError::Format(format!(
                "duplicate recording bytes rejected before reader ran on '{}'",
                entry.path
            )));
        }
        verified_hashes.push(actual);
    }

    // Step 2: decode each verified .npz archive (MACs/metadata scrubbed at boundary) and score.
    let mut per_file = Vec::with_capacity(manifest.entries.len());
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

    for (entry, bytes) in manifest.entries.iter().zip(file_bytes.iter()) {
        if !looks_like_npz(bytes) {
            return Err(CoreError::Format(format!(
                "file '{}' does not have a valid ZIP/NPZ header",
                entry.path
            )));
        }
        let frames = parse_npz_csi_bytes(bytes, source)?;
        let verdicts = detect_motion(&frames);

        let mut f_avail: u64 = 0;
        let mut f_alarm: u64 = 0;
        let mut f_unavail: u64 = 0;
        let mut prev_empty_alarm = false;
        let mut file_saw_alarm = false;

        for w in &verdicts {
            total_windows = total_windows.saturating_add(1);
            match w.verdict {
                MotionVerdict::Abstain(_) => {
                    f_unavail = f_unavail.saturating_add(1);
                    unavailable_windows = unavailable_windows.saturating_add(1);
                    prev_empty_alarm = false;
                }
                MotionVerdict::ChangeDetected { .. } => {
                    f_avail = f_avail.saturating_add(1);
                    f_alarm = f_alarm.saturating_add(1);
                    file_saw_alarm = true;
                    match entry.label {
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
                    f_avail = f_avail.saturating_add(1);
                    prev_empty_alarm = false;
                    match entry.label {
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

        if matches!(entry.label, SealedFileLabel::MotionWholeFileAnyAlarm) {
            whole_files += 1;
            if file_saw_alarm {
                whole_alarmed += 1;
            }
        }

        per_file.push(SealedFileScore {
            path: entry.path.clone(),
            sha256: entry.sha256.clone(),
            label: entry.label,
            available_windows: f_avail,
            alarm_windows: f_alarm,
            unavailable_windows: f_unavail,
            alarm_share: (f_avail > 0).then_some(f_alarm as f64 / f_avail as f64),
        });
    }

    let motion_ci = compute_share_interval_95(motion_alarm, motion_avail);
    let empty_ci = compute_share_interval_95(empty_alarm, empty_avail);
    let still_ci = compute_share_interval_95(still_alarm, still_avail);
    let paired_delta_ci = match (motion_ci, empty_ci) {
        (Some(m), Some(e)) => Some(compute_paired_motion_delta_95(m, e)),
        _ => None,
    };
    let empty_far_upper_95_per_hour = if empty_avail > 0 {
        let hours = (empty_avail as f64 * WINDOW_HOP_S) / 3_600.0;
        Some(garwood_poisson_rate_ci95(empty_false_alarms, hours).upper)
    } else {
        None
    };

    let available_total = total_windows.saturating_sub(unavailable_windows);
    let available_coverage = if total_windows > 0 {
        available_total as f64 / total_windows as f64
    } else {
        0.0
    };

    let rule = &plan.scoring_rule;
    let has_empty = empty_avail > 0;
    let has_motion = motion_avail > 0 || whole_files > 0;
    let empty_sufficient = empty_avail >= evidence.min_available_windows_per_class;
    let motion_sufficient =
        whole_files > 0 || motion_avail >= evidence.min_available_windows_per_class;
    let coverage_sufficient = available_coverage >= evidence.min_available_coverage;

    let empty_failed =
        empty_ci.is_some_and(|ci| empty_sufficient && ci.share > rule.max_empty_alarm_share);
    let motion_failed = motion_ci
        .is_some_and(|ci| motion_sufficient && ci.share < rule.min_motion_alarm_share)
        || (whole_files > 0 && whole_alarmed < whole_files);

    let (verdict, verdict_reason) = if !has_empty || !has_motion {
        (
            SealedVerdict::Incomplete,
            format!(
                "missing available windows (motion_avail={motion_avail}, empty_avail={empty_avail}, whole_file_walking={whole_files})"
            ),
        )
    } else if empty_failed || motion_failed {
        (
            SealedVerdict::Fail,
            format!(
                "missed frozen b7 thresholds (motion>={:.0}%, empty<={:.0}%)",
                rule.min_motion_alarm_share * 100.0,
                rule.max_empty_alarm_share * 100.0,
            ),
        )
    } else if !empty_sufficient || !motion_sufficient || !coverage_sufficient {
        (
            SealedVerdict::InsufficientEvidence,
            format!(
                "insufficient available evidence (motion_avail={motion_avail}/{}, empty_avail={empty_avail}/{}, coverage={:.1}%/{:.0}%)",
                evidence.min_available_windows_per_class,
                evidence.min_available_windows_per_class,
                available_coverage * 100.0,
                evidence.min_available_coverage * 100.0,
            ),
        )
    } else {
        (
            SealedVerdict::Pass,
            format!(
                "met frozen b7 thresholds with sufficient coverage (motion>={:.0}%, empty<={:.0}%, coverage={:.1}%)",
                rule.min_motion_alarm_share * 100.0,
                rule.max_empty_alarm_share * 100.0,
                available_coverage * 100.0,
            ),
        )
    };

    Ok(SealedBatchReceipt {
        schema: SEALED_BATCH_RECEIPT_SCHEMA.to_owned(),
        dataset_id: manifest.dataset_id.clone(),
        plan_sha256: plan.plan_sha256.clone(),
        manifest_sha256: manifest.manifest_sha256.clone(),
        detector_id: rule.detector_id.clone(),
        is_synthetic_rehearsal,
        exploratory_only_detectors: ds.exploratory_only_detectors.clone(),
        files_scored: per_file.len(),
        per_file,
        motion_ci,
        empty_ci,
        still_ci,
        paired_delta_ci,
        empty_false_alarms,
        empty_far_upper_95_per_hour,
        whole_file_walking_files: whole_files,
        whole_file_walking_alarmed: whole_alarmed,
        unavailable_windows,
        total_windows,
        available_coverage,
        verdict,
        verdict_reason,
        quiet_disclaimer: QUIET_NEVER_EMPTY_DISCLAIMER,
    })
}

impl SealedBatchReceipt {
    /// Format a plain-ASCII human-readable verdict summary.
    #[must_use]
    pub fn format_tabular(&self) -> String {
        let mut s = String::new();
        let mode = if self.is_synthetic_rehearsal {
            "SYNTHETIC REHEARSAL (not unseen field evidence)"
        } else {
            "UNSEEN HELD-OUT BATCH SCORING"
        };
        let _ = writeln!(s, "Mode: {mode}");
        let _ = writeln!(
            s,
            "Dataset: {}  detector={}  files={}  plan_sha256={}  manifest_sha256={}",
            self.dataset_id,
            self.detector_id,
            self.files_scored,
            &self.plan_sha256[..self.plan_sha256.len().min(16)],
            &self.manifest_sha256[..self.manifest_sha256.len().min(16)],
        );
        let _ = writeln!(
            s,
            "Verdict: {} ({})",
            self.verdict.as_str(),
            self.verdict_reason
        );
        if let Some(ci) = self.motion_ci {
            let _ = writeln!(
                s,
                "  Motion:  {:5.1}%  95% CI [{:5.1}%, {:5.1}%] ({}, avail={}, n_eff={:.1})",
                ci.share * 100.0,
                ci.lower_95 * 100.0,
                ci.upper_95 * 100.0,
                ci.method.as_str(),
                ci.available_windows,
                ci.effective_n,
            );
        }
        if let Some(ci) = self.empty_ci {
            let _ = writeln!(
                s,
                "  Empty:   {:5.1}%  95% CI [{:5.1}%, {:5.1}%] ({}, avail={}, n_eff={:.1}, false_alarms={})",
                ci.share * 100.0,
                ci.lower_95 * 100.0,
                ci.upper_95 * 100.0,
                ci.method.as_str(),
                ci.available_windows,
                ci.effective_n,
                self.empty_false_alarms,
            );
        }
        if let Some(ci) = self.still_ci {
            let _ = writeln!(
                s,
                "  Still:   {:5.1}%  95% CI [{:5.1}%, {:5.1}%] ({}, separate: neither hit nor false alarm)",
                ci.share * 100.0,
                ci.lower_95 * 100.0,
                ci.upper_95 * 100.0,
                ci.method.as_str(),
            );
        }
        if let Some(delta) = self.paired_delta_ci {
            let _ = writeln!(
                s,
                "  Delta (motion-empty): {:+5.1} pp  95% CI [{:+5.1}, {:+5.1}] pp  separated={}",
                delta.delta * 100.0,
                delta.lower_95 * 100.0,
                delta.upper_95 * 100.0,
                delta.separated_above_zero,
            );
        }
        let _ = writeln!(
            s,
            "  Coverage: {:.1}% available ({} unavailable / {} total windows)",
            self.available_coverage * 100.0,
            self.unavailable_windows,
            self.total_windows,
        );
        if !self.exploratory_only_detectors.is_empty() {
            let _ = writeln!(
                s,
                "  Exploratory-only detectors: {}",
                self.exploratory_only_detectors.join(", ")
            );
        }
        let _ = writeln!(s, "Note: {}", self.quiet_disclaimer);
        s
    }

    /// Serialize this verdict receipt to deterministic compact JSON (zero external crates).
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut out = String::from("{");
        let _ = write!(
            out,
            "\"schema\":\"{}\",\"dataset_id\":\"{}\",\"plan_sha256\":\"{}\",\"manifest_sha256\":\"{}\",\"detector_id\":\"{}\",\"is_synthetic_rehearsal\":{},\"files_scored\":{},\"verdict\":\"{}\",\"verdict_reason\":\"{}\",",
            escape_json(&self.schema),
            escape_json(&self.dataset_id),
            escape_json(&self.plan_sha256),
            escape_json(&self.manifest_sha256),
            escape_json(&self.detector_id),
            self.is_synthetic_rehearsal,
            self.files_scored,
            self.verdict.as_str(),
            escape_json(&self.verdict_reason),
        );
        write_opt_ci(&mut out, "motion_ci", self.motion_ci);
        out.push(',');
        write_opt_ci(&mut out, "empty_ci", self.empty_ci);
        out.push(',');
        write_opt_ci(&mut out, "still_ci", self.still_ci);
        out.push(',');
        match self.paired_delta_ci {
            Some(d) => {
                let _ = write!(
                    out,
                    "\"paired_delta_ci\":{{\"delta\":{:.6},\"lower_95\":{:.6},\"upper_95\":{:.6},\"separated_above_zero\":{}}}",
                    d.delta, d.lower_95, d.upper_95, d.separated_above_zero
                );
            }
            None => out.push_str("\"paired_delta_ci\":null"),
        }
        let _ = write!(
            out,
            ",\"empty_false_alarms\":{},\"whole_file_walking_files\":{},\"whole_file_walking_alarmed\":{},\"unavailable_windows\":{},\"total_windows\":{},\"available_coverage\":{:.6},\"quiet_disclaimer\":\"{}\",\"per_file\":[",
            self.empty_false_alarms,
            self.whole_file_walking_files,
            self.whole_file_walking_alarmed,
            self.unavailable_windows,
            self.total_windows,
            self.available_coverage,
            escape_json(self.quiet_disclaimer),
        );
        for (idx, f) in self.per_file.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            let share_json = match f.alarm_share {
                Some(v) => format!("{v:.6}"),
                None => "null".to_owned(),
            };
            let _ = write!(
                out,
                "{{\"path\":\"{}\",\"sha256\":\"{}\",\"label\":\"{}\",\"available_windows\":{},\"alarm_windows\":{},\"unavailable_windows\":{},\"alarm_share\":{share_json}}}",
                escape_json(&f.path),
                escape_json(&f.sha256),
                label_as_str(f.label),
                f.available_windows,
                f.alarm_windows,
                f.unavailable_windows,
            );
        }
        out.push_str("]}");
        out
    }
}

fn write_opt_ci(out: &mut String, key: &str, ci: Option<ShareInterval95>) {
    match ci {
        Some(v) => {
            let _ = write!(
                out,
                "\"{key}\":{{\"share\":{:.6},\"lower_95\":{:.6},\"upper_95\":{:.6},\"available_windows\":{},\"alarm_windows\":{},\"effective_n\":{:.3},\"method\":\"{}\"}}",
                v.share,
                v.lower_95,
                v.upper_95,
                v.available_windows,
                v.alarm_windows,
                v.effective_n,
                v.method.as_str(),
            );
        }
        None => {
            let _ = write!(out, "\"{key}\":null");
        }
    }
}

fn escape_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

fn req_nonempty_str<'a>(obj: &'a Json, key: &str) -> Result<&'a str, CoreError> {
    obj.get(key)
        .and_then(Json::str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| CoreError::Format(format!("missing or empty string field '{key}'")))
}

/// Deterministic synthetic `.npz` generator used strictly by offline queue rehearsals.
#[must_use]
pub fn synth_rehearsal_npz(
    frames: usize,
    subcarriers: usize,
    moving: bool,
    step_us: u64,
    seed_init: u64,
) -> Vec<u8> {
    let mut csi = Vec::with_capacity(frames * subcarriers * 2);
    let mut ticks = Vec::with_capacity(frames);
    let mut seed = seed_init;
    for t in 0..frames {
        ticks.push((t as u64).saturating_mul(step_us));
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
            #[allow(clippy::cast_possible_truncation)]
            csi.push(base_i.round().clamp(-120.0, 120.0) as i8);
            #[allow(clippy::cast_possible_truncation)]
            csi.push(base_q.round().clamp(-120.0, 120.0) as i8);
        }
    }
    let npy_csi = encode_npy_i8_2d(frames, subcarriers * 2, &csi);
    let npy_ts = encode_npy_u64_1d(&ticks);
    encode_stored_npz(&[("csi_data.npy", &npy_csi), ("device_ticks_us.npy", &npy_ts)])
}

/// Build a synthetic batch manifest JSON string for offline rehearsal or integration tests.
#[must_use]
pub fn build_batch_manifest_json(
    plan_sha256: &str,
    dataset_id: &str,
    design_hashes: &[&str],
    entries: &[(&str, &str, &str)],
) -> String {
    let mut out = String::from("{");
    let _ = write!(
        out,
        "\"schema\":\"{SEALED_BATCH_MANIFEST_SCHEMA}\",\"plan_sha256\":\"{}\",\"dataset_id\":\"{}\",\"design_recording_sha256s\":[",
        escape_json(plan_sha256),
        escape_json(dataset_id),
    );
    for (idx, h) in design_hashes.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        let _ = write!(out, "\"{}\"", escape_json(h));
    }
    out.push_str("],\"entries\":[");
    for (idx, (path, sha, label)) in entries.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        let _ = write!(
            out,
            "{{\"path\":\"{}\",\"sha256\":\"{}\",\"label\":\"{}\"}}",
            escape_json(path),
            escape_json(sha),
            escape_json(label),
        );
    }
    out.push_str("]}");
    out
}

/// Run the full 8-gate offline synthetic rehearsal and planted negative-control suite for #23.
///
/// Uses synthetic `.npz` recordings only; never opens or downloads any real unseen dataset.
///
/// # Errors
/// Returns [`CoreError::Format`] if any positive gate or planted negative control fails.
pub fn run_sealed_queue_rehearsal(
    committed_plan_json: &str,
) -> Result<SealedQueueRehearsalReport, CoreError> {
    let mut gate_notes = Vec::with_capacity(8);

    // Gate 1: committed plan validates as honest NO-GO with Brescia retained and blocks scoring.
    let committed = SealedMotionQueuePlan::parse_json(committed_plan_json)?;
    if committed.unseen_files_opened
        || committed.ready_count() != 0
        || committed.dataset(BRESCIA_DATASET_ID).is_none()
    {
        return Err(CoreError::Format(
            "gate 1 failed: committed plan must stay NO-GO with unseen_files_opened=false and Brescia retained".to_owned(),
        ));
    }
    let dummy_manifest = build_batch_manifest_json(
        &committed.plan_sha256,
        "espectre-corpus",
        &[],
        &[("empty_01.npz", &"a".repeat(64), "empty")],
    );
    if SealedBatchManifest::parse_json(&dummy_manifest, &committed).is_ok() {
        return Err(CoreError::Format(
            "gate 1 failed: blocked dataset was accepted by batch manifest parser".to_owned(),
        ));
    }
    gate_notes.push("G1 committed plan stays honest NO-GO and refuses blocked datasets".to_owned());

    // Gate 2: tampering plan (dropping Brescia or injecting seen design dataset) fails closed.
    let no_brescia = committed_plan_json.replace(BRESCIA_DATASET_ID, "other-dataset");
    let leaked_design_plan = committed_plan_json.replace("espectre-corpus", "wallhack1.8k-copy");
    if SealedMotionQueuePlan::parse_json(&no_brescia).is_ok()
        || SealedMotionQueuePlan::parse_json(&leaked_design_plan).is_ok()
    {
        return Err(CoreError::Format(
            "gate 2 failed: tampered queue plan was not rejected".to_owned(),
        ));
    }
    gate_notes
        .push("G2 tampered queue plans (missing Brescia, seen design ID) rejected".to_owned());

    // Build an in-memory cleared rehearsal copy of the plan (never touches the committed file).
    let cleared_json = committed_plan_json
        .replace("pending_author_confirmation", "cleared_cc_by_4_0")
        .replace("blocked_on_data_terms", "ready");
    let cleared_plan = SealedMotionQueuePlan::parse_json(&cleared_json)?;

    // Synthesize distinct recordings (distinct seeds -> distinct SHA-256 digests).
    let empty_a = synth_rehearsal_npz(360, 16, false, 50_000, 0x1001);
    let empty_b = synth_rehearsal_npz(360, 16, false, 50_000, 0x1002);
    let motion_a = synth_rehearsal_npz(360, 16, true, 50_000, 0x2001);
    let motion_b = synth_rehearsal_npz(360, 16, true, 50_000, 0x2002);
    let still_a = synth_rehearsal_npz(360, 16, true, 50_000, 0x3001);
    let design_rec = synth_rehearsal_npz(360, 16, true, 50_000, 0xDEAD_BEEF);
    let sparse_a = synth_rehearsal_npz(40, 16, true, 250_000, 0x4001);
    let sparse_empty = synth_rehearsal_npz(40, 16, false, 250_000, 0x4002);

    let h_ea = sha256_hex(&empty_a);
    let h_eb = sha256_hex(&empty_b);
    let h_ma = sha256_hex(&motion_a);
    let h_mb = sha256_hex(&motion_b);
    let h_sa = sha256_hex(&still_a);
    let h_design = sha256_hex(&design_rec);
    let h_sparse = sha256_hex(&sparse_a);
    let h_sparse_empty = sha256_hex(&sparse_empty);

    // Gate 3: clean synthetic batch passes with Wilson/Clopper-Pearson CIs, paired delta, and separate still.
    let pass_json = build_batch_manifest_json(
        &cleared_plan.plan_sha256,
        "espectre-corpus",
        &[&h_design],
        &[
            ("empty_a.npz", &h_ea, "empty"),
            ("empty_b.npz", &h_eb, "empty"),
            ("motion_a.npz", &h_ma, "motion"),
            ("motion_b.npz", &h_mb, "motion"),
            ("still_a.npz", &h_sa, "still"),
        ],
    );
    let pass_manifest = SealedBatchManifest::parse_json(&pass_json, &cleared_plan)?;
    let pass_receipt = score_sealed_batch_npz(
        &cleared_plan,
        &pass_manifest,
        &[&empty_a, &empty_b, &motion_a, &motion_b, &still_a],
        BatchEvidenceConfig::default(),
        SourceKind::Synthetic,
        true,
    )?;
    if pass_receipt.verdict != SealedVerdict::Pass
        || !pass_receipt
            .paired_delta_ci
            .is_some_and(|d| d.separated_above_zero)
        || pass_receipt.still_ci.is_none()
        || pass_receipt.empty_false_alarms != 0
    {
        return Err(CoreError::Format(format!(
            "gate 3 failed: expected synthetic PASS with positive paired delta, got {}",
            pass_receipt.verdict.as_str()
        )));
    }
    gate_notes.push(
        "G3 synthetic batch PASS with 95% CIs, separated motion-empty delta, and separate still"
            .to_owned(),
    );

    // Gate 4: planted negative control - design-recording SHA-256 leaked into unseen queue fails closed.
    let leak_json = build_batch_manifest_json(
        &cleared_plan.plan_sha256,
        "espectre-corpus",
        &[&h_design],
        &[
            ("empty_a.npz", &h_ea, "empty"),
            ("innocent_name.npz", &h_design, "motion"),
        ],
    );
    if SealedBatchManifest::parse_json(&leak_json, &cleared_plan).is_ok() {
        return Err(CoreError::Format(
            "gate 4 failed: design-recording SHA-256 leakage was not rejected".to_owned(),
        ));
    }
    gate_notes
        .push("G4 negative control caught: leaked design-recording SHA-256 rejected".to_owned());

    // Gate 5: planted negative control - duplicate recording SHA-256 in unseen batch fails closed.
    let dup_json = build_batch_manifest_json(
        &cleared_plan.plan_sha256,
        "espectre-corpus",
        &[&h_design],
        &[
            ("motion_a.npz", &h_ma, "motion"),
            ("motion_a_copy.npz", &h_ma, "motion"),
        ],
    );
    if SealedBatchManifest::parse_json(&dup_json, &cleared_plan).is_ok() {
        return Err(CoreError::Format(
            "gate 5 failed: duplicate recording SHA-256 in unseen batch was not rejected"
                .to_owned(),
        ));
    }
    gate_notes.push("G5 negative control caught: duplicate recording SHA-256 rejected".to_owned());

    // Gate 6: planted negative control - 1-byte tampered archive fails closed before reader runs.
    let mut tampered = motion_a.clone();
    if let Some(last) = tampered.last_mut() {
        *last ^= 0xFF;
    }
    let tamper_err = score_sealed_batch_npz(
        &cleared_plan,
        &pass_manifest,
        &[&empty_a, &empty_b, &tampered, &motion_b, &still_a],
        BatchEvidenceConfig::default(),
        SourceKind::Synthetic,
        true,
    );
    if tamper_err.is_ok() {
        return Err(CoreError::Format(
            "gate 6 failed: tampered archive bytes were not rejected".to_owned(),
        ));
    }
    gate_notes.push(
        "G6 negative control caught: tampered archive rejected on SHA-256 before decoding"
            .to_owned(),
    );

    // Gate 7: planted negative control - drifted plan_sha256 or path traversal fails closed.
    let drifted_json = build_batch_manifest_json(
        &"0".repeat(64),
        "espectre-corpus",
        &[],
        &[("empty_a.npz", &h_ea, "empty")],
    );
    let traversal_json = build_batch_manifest_json(
        &cleared_plan.plan_sha256,
        "espectre-corpus",
        &[],
        &[("../escape.npz", &h_ea, "empty")],
    );
    if SealedBatchManifest::parse_json(&drifted_json, &cleared_plan).is_ok()
        || SealedBatchManifest::parse_json(&traversal_json, &cleared_plan).is_ok()
    {
        return Err(CoreError::Format(
            "gate 7 failed: drifted plan_sha256 or traversal path was not rejected".to_owned(),
        ));
    }
    gate_notes.push(
        "G7 negative control caught: drifted plan_sha256 and path traversal rejected".to_owned(),
    );

    // Gate 8: planted negative control - sparse low-rate batch -> INSUFFICIENT_EVIDENCE (or INCOMPLETE)
    // and noisy empty-room batch -> FAIL.
    let short_empty = synth_rehearsal_npz(120, 16, false, 50_000, 0x5001);
    let short_motion = synth_rehearsal_npz(120, 16, true, 50_000, 0x5002);
    let h_se = sha256_hex(&short_empty);
    let h_sm = sha256_hex(&short_motion);
    let sparse_json = build_batch_manifest_json(
        &cleared_plan.plan_sha256,
        "espectre-corpus",
        &[&h_design],
        &[
            ("short_empty.npz", &h_se, "empty"),
            ("short_motion.npz", &h_sm, "motion"),
            ("sparse_motion.npz", &h_sparse, "motion"),
            ("sparse_empty.npz", &h_sparse_empty, "empty"),
        ],
    );
    let sparse_manifest = SealedBatchManifest::parse_json(&sparse_json, &cleared_plan)?;
    let sparse_receipt = score_sealed_batch_npz(
        &cleared_plan,
        &sparse_manifest,
        &[&short_empty, &short_motion, &sparse_a, &sparse_empty],
        BatchEvidenceConfig::default(),
        SourceKind::Synthetic,
        true,
    )?;
    if sparse_receipt.verdict != SealedVerdict::InsufficientEvidence {
        return Err(CoreError::Format(format!(
            "gate 8 failed: sparse low-coverage batch must yield INSUFFICIENT_EVIDENCE, got {}",
            sparse_receipt.verdict.as_str()
        )));
    }

    let noisy_empty = synth_rehearsal_npz(360, 16, true, 50_000, 0x6001);
    let h_ne = sha256_hex(&noisy_empty);
    let fail_json = build_batch_manifest_json(
        &cleared_plan.plan_sha256,
        "espectre-corpus",
        &[&h_design],
        &[
            ("noisy_empty.npz", &h_ne, "empty"),
            ("motion_a.npz", &h_ma, "motion"),
        ],
    );
    let fail_manifest = SealedBatchManifest::parse_json(&fail_json, &cleared_plan)?;
    let fail_receipt = score_sealed_batch_npz(
        &cleared_plan,
        &fail_manifest,
        &[&noisy_empty, &motion_a],
        BatchEvidenceConfig::default(),
        SourceKind::Synthetic,
        true,
    )?;
    if fail_receipt.verdict != SealedVerdict::Fail {
        return Err(CoreError::Format(format!(
            "gate 8 failed: noisy empty room must yield FAIL, got {}",
            fail_receipt.verdict.as_str()
        )));
    }
    gate_notes.push(
        "G8 negative control caught: sparse batch -> INSUFFICIENT_EVIDENCE, noisy empty -> FAIL"
            .to_owned(),
    );

    Ok(SealedQueueRehearsalReport {
        gates_passed: gate_notes.len(),
        gates_total: 8,
        pass_receipt,
        sparse_receipt,
        fail_receipt,
        gate_notes,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    const COMMITTED_PLAN: &str = include_str!("../../../docs/sealed-motion-queue.json");

    #[test]
    fn share_intervals_match_exact_clopper_pearson_at_boundaries_and_wilson_inside() {
        // 0/80 windows -> n_eff = 10.0 -> hi = 1 - 0.05^(1/10) = 0.25886555...
        let zero = compute_share_interval_95(0, 80).unwrap();
        assert_eq!(zero.method, IntervalMethod::ClopperPearsonOneSided95);
        assert_eq!(zero.lower_95, 0.0);
        assert!((zero.upper_95 - (1.0 - 0.05_f64.powf(0.1))).abs() < 1e-9);

        // 80/80 windows -> n_eff = 10.0 -> lo = 0.05^(1/10) = 0.74113444...
        let full = compute_share_interval_95(80, 80).unwrap();
        assert_eq!(full.method, IntervalMethod::ClopperPearsonOneSided95);
        assert_eq!(full.upper_95, 1.0);
        assert!((full.lower_95 - 0.05_f64.powf(0.1)).abs() < 1e-9);

        // Interior 64/80 (80%, n_eff = 10) -> Wilson 95%
        let mid = compute_share_interval_95(64, 80).unwrap();
        assert_eq!(mid.method, IntervalMethod::Wilson95);
        assert!(mid.lower_95 > 0.45 && mid.lower_95 < 0.80);
        assert!(mid.upper_95 > 0.80 && mid.upper_95 < 0.97);

        let delta = compute_paired_motion_delta_95(full, zero);
        assert!(delta.separated_above_zero);
        assert!((delta.delta - 1.0).abs() < 1e-9);

        assert!(compute_share_interval_95(0, 0).is_none());
    }

    #[test]
    fn full_eight_gate_rehearsal_and_json_receipt_serialization_pass() {
        let report = run_sealed_queue_rehearsal(COMMITTED_PLAN).unwrap();
        assert_eq!(report.gates_passed, 8);
        assert_eq!(report.gates_total, 8);
        assert_eq!(report.pass_receipt.verdict, SealedVerdict::Pass);
        assert_eq!(
            report.sparse_receipt.verdict,
            SealedVerdict::InsufficientEvidence
        );
        assert_eq!(report.fail_receipt.verdict, SealedVerdict::Fail);

        let json_text = report.pass_receipt.to_json();
        let parsed = Json::parse(&json_text).unwrap();
        assert_eq!(
            parsed.get("schema").and_then(Json::str),
            Some(SEALED_BATCH_RECEIPT_SCHEMA)
        );
        assert_eq!(parsed.get("verdict").and_then(Json::str), Some("PASS"));
        assert_eq!(
            parsed.get("quiet_disclaimer").and_then(Json::str),
            Some(QUIET_NEVER_EMPTY_DISCLAIMER)
        );
        let tab = report.pass_receipt.format_tabular();
        assert!(tab.contains("SYNTHETIC REHEARSAL"));
        assert!(tab.contains(QUIET_NEVER_EMPTY_DISCLAIMER));
    }

    #[test]
    fn rejects_invalid_sha256_and_duplicate_paths_and_malformed_json() {
        let cleared_json = COMMITTED_PLAN
            .replace("pending_author_confirmation", "cleared_cc_by_4_0")
            .replace("blocked_on_data_terms", "ready");
        let plan = SealedMotionQueuePlan::parse_json(&cleared_json).unwrap();

        assert!(SealedBatchManifest::parse_json("{bad json", &plan).is_err());

        // Uppercase SHA-256 rejected (canonical lowercase only)
        let upper = build_batch_manifest_json(
            &plan.plan_sha256,
            "espectre-corpus",
            &[],
            &[("a.npz", &"A".repeat(64), "empty")],
        );
        assert!(SealedBatchManifest::parse_json(&upper, &plan).is_err());

        // Duplicate logical path with different hashes rejected
        let dup_path = build_batch_manifest_json(
            &plan.plan_sha256,
            "espectre-corpus",
            &[],
            &[
                ("same.npz", &"a".repeat(64), "empty"),
                ("same.npz", &"b".repeat(64), "motion"),
            ],
        );
        assert!(SealedBatchManifest::parse_json(&dup_path, &plan).is_err());

        // Windows drive prefix rejected
        let drive_path = build_batch_manifest_json(
            &plan.plan_sha256,
            "espectre-corpus",
            &[],
            &[("C:\\evil.npz", &"a".repeat(64), "empty")],
        );
        assert!(SealedBatchManifest::parse_json(&drive_path, &plan).is_err());
    }
}
