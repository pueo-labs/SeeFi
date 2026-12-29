//! Bounded offline waterfall change and onset localization across time and frequency.
//!
//! Answers "where does the waterfall change?" directly from the same `SpectrumTimeline`
//! bins and `TimelineEntry::Gap` flags rendered by the 2D waterfall rasterizer, without
//! external dependencies, without modifying default rendering, and without inferring a
//! device, person, or cause.
//!
//! Epistemic guarantees enforced throughout:
//! - Quiet and steady-carrier baselines with complete coverage report
//!   [`ChangeQueryStatus::NoChangeDetected`] with zero false change calls.
//! - Explicit acquisition gaps (`TimelineEntry::Gap`) reset sweep-to-sweep differencing
//!   so no power onset or offset is ever fabricated across unmeasured time, and gaps are
//!   never reported as silence.
//! - When no signal changes are observed on complete sweeps but explicit gaps or
//!   incomplete sweeps are present, the query reports [`ChangeQueryStatus::CoverageGapsOnly`]
//!   with an explicit uncertainty note instead of claiming absence of change.
//! - Empty or single-sweep timelines report [`ChangeQueryStatus::InsufficientCoverage`].
//! - Narrow single-band changes (occupying less than 2% of total bins) and simultaneous
//!   or staggered multi-band changes are clustered independently along frequency.
//! - Provenance (`SourceKind`), power unit (`PowerUnit`), and `CalibrationState` are
//!   preserved at every level, and scanning stops strictly at `until_ms` when set.

use crate::case_file::Case;
use crate::change_nav::{DEFAULT_ACTIVITY_THRESHOLD_DB, MAX_NAV_BINS, MAX_NAV_ENTRIES};
use crate::error::CoreError;
use crate::fixture::Pcg32;
use crate::provenance::SourceKind;
use crate::spectrum::{
    AcquisitionGap, BinSample, GapReason, SpectrumTimeline, SweepRow, TimelineEntry,
};
use crate::units::{
    CalibrationState, FrequencyRange, Hz, MonotonicNs, PowerUnit, TimestampPair,
    TimestampProvenance,
};

/// Default minimum per-bin power step (dB) between consecutive sweeps to mark a change.
pub const DEFAULT_CHANGE_DELTA_DB: f32 = 12.0;

/// Default minimum contiguous changed bins required to emit a localized band event.
pub const DEFAULT_MIN_CLUSTER_BINS: usize = 2;

/// Default maximum bin separation merged within one frequency cluster.
pub const DEFAULT_MERGE_GAP_BINS: usize = 2;

/// Hard upper bound on localized change events retained per query.
pub const MAX_CHANGE_EVENTS: usize = 4_096;

/// Hard upper bound on coverage break records retained per query.
pub const MAX_COVERAGE_BREAKS: usize = 512;

/// Configuration for a bounded time-frequency waterfall change query.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChangeQueryConfig {
    /// Activity floor in the timeline's declared power unit (default `-75.0`).
    pub activity_threshold_db: f32,
    /// Minimum signed step magnitude (dB) between consecutive complete bins (default `12.0`).
    pub delta_db: f32,
    /// Minimum changed bins in a frequency cluster (default `2`).
    pub min_bins: usize,
    /// Maximum unchanged bins bridged inside one frequency cluster (default `2`).
    pub merge_gap_bins: usize,
    /// Maximum localized events retained before marking `truncated = true`.
    pub max_events: usize,
    /// Optional monotonic timestamp ceiling in milliseconds (prevents leaking future scenes).
    pub until_ms: Option<u64>,
}

impl Default for ChangeQueryConfig {
    fn default() -> Self {
        Self {
            activity_threshold_db: DEFAULT_ACTIVITY_THRESHOLD_DB,
            delta_db: DEFAULT_CHANGE_DELTA_DB,
            min_bins: DEFAULT_MIN_CLUSTER_BINS,
            merge_gap_bins: DEFAULT_MERGE_GAP_BINS,
            max_events: MAX_CHANGE_EVENTS,
            until_ms: None,
        }
    }
}

/// Honest four-state epistemic outcome for a waterfall change query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeQueryStatus {
    /// One or more localized time-frequency changes were detected on measured sweeps.
    ChangesDetected,
    /// Complete coverage with zero gaps or incomplete sweeps, and zero detected changes.
    NoChangeDetected,
    /// Zero changes detected on measured sweeps, but gaps or incomplete sweeps mean
    /// unobserved changes could have occurred during missing coverage.
    CoverageGapsOnly,
    /// Timeline had fewer than two comparable sweeps (cannot establish baseline or absence of change).
    InsufficientCoverage,
}

impl ChangeQueryStatus {
    /// Machine-readable slug for JSON output.
    #[must_use]
    pub const fn as_slug(self) -> &'static str {
        match self {
            Self::ChangesDetected => "changes_detected",
            Self::NoChangeDetected => "no_change_detected",
            Self::CoverageGapsOnly => "coverage_gaps_only",
            Self::InsufficientCoverage => "insufficient_coverage",
        }
    }

    /// Plain-language status label.
    #[must_use]
    pub const fn as_label(self) -> &'static str {
        match self {
            Self::ChangesDetected => "changes detected",
            Self::NoChangeDetected => "no change detected (complete coverage)",
            Self::CoverageGapsOnly => {
                "no measured change; coverage gaps or incomplete sweeps present"
            }
            Self::InsufficientCoverage => "insufficient coverage (cannot establish baseline)",
        }
    }
}

/// Neutral classification of a localized time-frequency power transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeEventKind {
    /// Frequency cluster rose from below threshold to active (`>= threshold` and `>= +delta_db`).
    BandOnset,
    /// Frequency cluster fell from active to below threshold (`<= -delta_db`).
    BandOffset,
    /// Already-active frequency cluster surged sharply (`>= +delta_db`).
    BandSurge,
    /// Active frequency cluster dropped sharply while remaining above threshold (`<= -delta_db`).
    BandDrop,
}

impl ChangeEventKind {
    /// Machine-readable slug for JSON serialization.
    #[must_use]
    pub const fn as_slug(self) -> &'static str {
        match self {
            Self::BandOnset => "band_onset",
            Self::BandOffset => "band_offset",
            Self::BandSurge => "band_surge",
            Self::BandDrop => "band_drop",
        }
    }

    /// Plain-language neutral label (never infers a device, person, or cause).
    #[must_use]
    pub const fn as_label(self) -> &'static str {
        match self {
            Self::BandOnset => "Band onset",
            Self::BandOffset => "Band offset",
            Self::BandSurge => "Band surge",
            Self::BandDrop => "Band drop",
        }
    }

    /// True for rising transitions (`BandOnset` or `BandSurge`).
    #[must_use]
    pub const fn is_rise(self) -> bool {
        matches!(self, Self::BandOnset | Self::BandSurge)
    }
}

/// One localized time-frequency transition between consecutive measured sweeps.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalizedChange {
    /// Zero-based event index in chronological then frequency order.
    pub index: usize,
    /// Neutral transition kind.
    pub kind: ChangeEventKind,
    /// Previous compared sweep timestamp in milliseconds.
    pub prev_ms: u64,
    /// Timestamp where the transition occurred in milliseconds.
    pub at_ms: u64,
    /// First 1-based frequency bin in the changed cluster.
    pub first_bin: usize,
    /// Last 1-based frequency bin (inclusive) in the changed cluster.
    pub last_bin: usize,
    /// Inclusive lower frequency bound of the changed cluster in Hz.
    pub low_hz: u64,
    /// Exclusive upper frequency bound of the changed cluster in Hz.
    pub high_hz: u64,
    /// 1-based frequency bin with the largest power step magnitude in this cluster.
    pub peak_bin: usize,
    /// Center frequency of `peak_bin` in Hz.
    pub peak_hz: u64,
    /// Power level at `peak_bin` before the transition.
    pub before_db: f32,
    /// Power level at `peak_bin` after the transition.
    pub after_db: f32,
    /// Signed power step (`after_db - before_db`) at `peak_bin`.
    pub delta_db: f32,
    /// Neutral human-readable description.
    pub label: String,
}

impl LocalizedChange {
    /// Number of bins spanned by this changed frequency cluster.
    #[must_use]
    pub const fn bin_span(&self) -> usize {
        self.last_bin.saturating_sub(self.first_bin) + 1
    }

    /// Salience score combining bin width and power step magnitude for ranking major events.
    #[must_use]
    pub fn salience(&self) -> f64 {
        (self.bin_span() as f64) * f64::from(self.delta_db.abs())
    }
}

/// Kind of missing or degraded coverage encountered during a change query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverageBreakKind {
    /// Explicit unmeasured acquisition gap (`TimelineEntry::Gap`). Power is unknown.
    ExplicitGap,
    /// Sweep containing `BinSample::Missing` or `BinSample::Clipped` cells.
    IncompleteSweep,
}

impl CoverageBreakKind {
    /// Machine-readable slug for JSON output.
    #[must_use]
    pub const fn as_slug(self) -> &'static str {
        match self {
            Self::ExplicitGap => "explicit_gap",
            Self::IncompleteSweep => "incomplete_sweep",
        }
    }
}

/// Explicit record of an acquisition gap or incomplete sweep kept separate from signal changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoverageBreak {
    /// Kind of coverage break.
    pub kind: CoverageBreakKind,
    /// Start timestamp in milliseconds.
    pub start_ms: u64,
    /// End timestamp in milliseconds (clamped to `until_ms` if provided).
    pub end_ms: u64,
    /// Explicit gap reason when `kind == CoverageBreakKind::ExplicitGap`.
    pub gap_reason: Option<GapReason>,
    /// Number of missing bins in this sweep (`0` for explicit gaps).
    pub missing_bins: usize,
    /// Number of clipped bins in this sweep (`0` for explicit gaps).
    pub clipped_bins: usize,
    /// Plain-language neutral label stating that power is unknown across missing coverage.
    pub label: String,
}

/// Bounded time-frequency waterfall change query report.
#[derive(Debug, Clone, PartialEq)]
pub struct ChangeQueryReport {
    /// Provenance of the queried timeline (`SYNTHETIC`, `REPLAY`, or `LIVE`).
    pub source: SourceKind,
    /// Declared power unit (`dBFS (uncal)` or `dBm`).
    pub unit: PowerUnit,
    /// Calibration state preserved from the timeline.
    pub calibration: CalibrationState,
    /// Honest four-state epistemic query status.
    pub status: ChangeQueryStatus,
    /// Configuration used for this query.
    pub config: ChangeQueryConfig,
    /// First visible timestamp in milliseconds.
    pub start_ms: u64,
    /// Last visible timestamp in milliseconds (clamped to `until_ms` when set).
    pub end_ms: u64,
    /// Lower frequency bound in Hz.
    pub low_hz: u64,
    /// Upper frequency bound in Hz.
    pub high_hz: u64,
    /// Total visible sweeps scanned.
    pub sweeps_scanned: usize,
    /// Total sweeps with zero missing and zero clipped bins.
    pub complete_sweeps: usize,
    /// Total sweep-to-sweep comparisons performed (never crossing explicit gaps).
    pub compared_pairs: usize,
    /// Chronological then frequency-ordered localized change events.
    pub changes: Vec<LocalizedChange>,
    /// Explicit acquisition gaps and incomplete sweeps encountered.
    pub coverage_breaks: Vec<CoverageBreak>,
    /// True if any scan or event cap was hit.
    pub truncated: bool,
    /// Explicit uncertainty disclosure whenever coverage breaks or insufficient coverage occurred.
    pub uncertainty_note: Option<String>,
}

impl ChangeQueryReport {
    /// Ask `timeline` where it changes in time and frequency under `config`.
    #[must_use]
    pub fn query(timeline: &SpectrumTimeline, config: &ChangeQueryConfig) -> Self {
        let source = timeline.source();
        let calibration = timeline.calibration().clone();
        let unit = calibration.power_unit();
        let delta_min = if config.delta_db.is_finite() && config.delta_db > 0.0 {
            config.delta_db
        } else {
            DEFAULT_CHANGE_DELTA_DB
        };
        let threshold = if config.activity_threshold_db.is_finite() {
            config.activity_threshold_db
        } else {
            DEFAULT_ACTIVITY_THRESHOLD_DB
        };
        let min_bins = config.min_bins.max(1);
        let merge_gap = config.merge_gap_bins;
        let max_events = config.max_events.min(MAX_CHANGE_EVENTS);

        let mut start_ms = u64::MAX;
        let mut end_ms = 0u64;
        let mut low_hz = 0u64;
        let mut high_hz = 0u64;
        let mut sweeps_scanned = 0usize;
        let mut complete_sweeps = 0usize;
        let mut compared_pairs = 0usize;
        let mut truncated = false;
        let mut changes: Vec<LocalizedChange> = Vec::new();
        let mut coverage_breaks: Vec<CoverageBreak> = Vec::new();

        let mut prev_sweep: Option<(u64, &SweepRow)> = None;

        for (raw_idx, entry) in timeline.entries().iter().enumerate() {
            if raw_idx >= MAX_NAV_ENTRIES {
                truncated = true;
                break;
            }
            match entry {
                TimelineEntry::Gap(gap) => {
                    let g_start = gap.start().as_ns() / 1_000_000;
                    if let Some(limit) = config.until_ms
                        && g_start > limit
                    {
                        break;
                    }
                    let g_end_raw = gap.end().as_ns() / 1_000_000;
                    let g_end = config
                        .until_ms
                        .map_or(g_end_raw, |limit| g_end_raw.min(limit));
                    start_ms = start_ms.min(g_start);
                    end_ms = end_ms.max(g_end);
                    // Reset baseline across explicit gaps so power changes are never
                    // fabricated across unmeasured intervals.
                    prev_sweep = None;

                    if coverage_breaks.len() < MAX_COVERAGE_BREAKS {
                        let dur_s = (g_end.saturating_sub(g_start) as f64) / 1000.0;
                        let label = format!(
                            "{:.1} to {:.1} s ({dur_s:.1} s): Explicit gap ({}), no sweeps recorded, power is unknown across the band.",
                            (g_start as f64) / 1000.0,
                            (g_end as f64) / 1000.0,
                            gap.reason().as_label(),
                        );
                        coverage_breaks.push(CoverageBreak {
                            kind: CoverageBreakKind::ExplicitGap,
                            start_ms: g_start,
                            end_ms: g_end,
                            gap_reason: Some(gap.reason()),
                            missing_bins: 0,
                            clipped_bins: 0,
                            label,
                        });
                    } else {
                        truncated = true;
                    }
                }
                TimelineEntry::Sweep(sweep) => {
                    let ms = sweep.timestamp().monotonic.as_ns() / 1_000_000;
                    if let Some(limit) = config.until_ms
                        && ms > limit
                    {
                        break;
                    }
                    let bins = sweep.bins();
                    if bins.is_empty() || bins.len() > MAX_NAV_BINS {
                        truncated = true;
                        break;
                    }
                    if sweeps_scanned == 0 {
                        low_hz = sweep.range().low().as_hz();
                        high_hz = sweep.range().high().as_hz();
                    }
                    start_ms = start_ms.min(ms);
                    end_ms = end_ms.max(ms);
                    sweeps_scanned += 1;

                    let mut missing_bins = 0usize;
                    let mut clipped_bins = 0usize;
                    for sample in bins {
                        match sample {
                            BinSample::Missing => missing_bins += 1,
                            BinSample::Clipped(_) => clipped_bins += 1,
                            BinSample::Value(_) => {}
                        }
                    }
                    if missing_bins == 0 && clipped_bins == 0 {
                        complete_sweeps += 1;
                    } else if coverage_breaks.len() < MAX_COVERAGE_BREAKS {
                        let label = format!(
                            "{:.1} s: Incomplete sweep ({missing_bins} missing, {clipped_bins} clipped bins); missing cells are excluded from change detection.",
                            (ms as f64) / 1000.0,
                        );
                        coverage_breaks.push(CoverageBreak {
                            kind: CoverageBreakKind::IncompleteSweep,
                            start_ms: ms,
                            end_ms: ms,
                            gap_reason: None,
                            missing_bins,
                            clipped_bins,
                            label,
                        });
                    } else {
                        truncated = true;
                    }

                    if let Some((prev_ms, prev_row)) = prev_sweep
                        && prev_row.bins().len() == bins.len()
                        && prev_row.range() == sweep.range()
                        && prev_row.bin_width() == sweep.bin_width()
                    {
                        compared_pairs += 1;
                        let step_hz = sweep.bin_width().as_hz();
                        let s_low_hz = sweep.range().low().as_hz();
                        detect_sweep_pair_changes(
                            prev_ms,
                            prev_row.bins(),
                            ms,
                            bins,
                            s_low_hz,
                            step_hz,
                            threshold,
                            delta_min,
                            min_bins,
                            merge_gap,
                            max_events,
                            unit,
                            &mut changes,
                            &mut truncated,
                        );
                    }

                    prev_sweep = Some((ms, sweep));
                }
            }
        }

        if start_ms == u64::MAX {
            start_ms = 0;
        }

        let explicit_gaps = coverage_breaks
            .iter()
            .filter(|b| b.kind == CoverageBreakKind::ExplicitGap)
            .count();
        let incomplete_sweeps = coverage_breaks
            .iter()
            .filter(|b| b.kind == CoverageBreakKind::IncompleteSweep)
            .count();

        let status = if !changes.is_empty() {
            ChangeQueryStatus::ChangesDetected
        } else if compared_pairs == 0 {
            ChangeQueryStatus::InsufficientCoverage
        } else if !coverage_breaks.is_empty() {
            ChangeQueryStatus::CoverageGapsOnly
        } else {
            ChangeQueryStatus::NoChangeDetected
        };

        let uncertainty_note = match status {
            ChangeQueryStatus::InsufficientCoverage => Some(format!(
                "Insufficient coverage: {sweeps_scanned} sweeps scanned ({compared_pairs} consecutive pairs, {explicit_gaps} explicit gaps, {incomplete_sweeps} incomplete sweeps). Cannot claim absence of change."
            )),
            ChangeQueryStatus::CoverageGapsOnly => Some(format!(
                "Uncertain over missing coverage: no signal change detected on {compared_pairs} compared sweep pairs, but {explicit_gaps} explicit gap(s) and {incomplete_sweeps} incomplete sweep(s) mean unobserved changes could have occurred while unmeasured."
            )),
            ChangeQueryStatus::ChangesDetected if !coverage_breaks.is_empty() => Some(format!(
                "Coverage note: {explicit_gaps} explicit gap(s) and {incomplete_sweeps} incomplete sweep(s) were skipped during differencing; power is unknown during gaps and no transition is inferred across them."
            )),
            ChangeQueryStatus::ChangesDetected | ChangeQueryStatus::NoChangeDetected => None,
        };

        Self {
            source,
            unit,
            calibration,
            status,
            config: *config,
            start_ms,
            end_ms,
            low_hz,
            high_hz,
            sweeps_scanned,
            complete_sweeps,
            compared_pairs,
            changes,
            coverage_breaks,
            truncated,
            uncertainty_note,
        }
    }

    /// Return up to `limit` most salient localized changes ranked by `(bin_span * |delta_db|)`.
    #[must_use]
    pub fn strongest_changes(&self, limit: usize) -> Vec<&LocalizedChange> {
        let mut ranked: Vec<&LocalizedChange> = self.changes.iter().collect();
        ranked.sort_by(|a, b| {
            b.salience()
                .total_cmp(&a.salience())
                .then_with(|| a.at_ms.cmp(&b.at_ms))
                .then_with(|| a.first_bin.cmp(&b.first_bin))
        });
        ranked.truncate(limit);
        ranked
    }

    /// Format a screen-reader-friendly plain-text report preserving provenance, units,
    /// calibration, localized time-frequency changes, and explicit coverage gaps.
    #[must_use]
    pub fn format_text(&self) -> String {
        let cal_text = match &self.calibration {
            CalibrationState::Uncalibrated => "uncalibrated relative power".to_owned(),
            CalibrationState::Calibrated { id, .. } => format!("calibrated [{}]", id.as_str()),
        };
        let mut out = String::new();
        out.push_str(&format!(
            "Waterfall change query [{} | {} | {}]\n",
            self.source.badge(),
            self.unit.display_label(),
            cal_text,
        ));
        out.push_str(&format!(
            "Window: {:.1} to {:.1} s, {:.3} to {:.3} MHz ({} sweeps scanned, {} complete, {} compared pairs)\n",
            (self.start_ms as f64) / 1000.0,
            (self.end_ms as f64) / 1000.0,
            (self.low_hz as f64) / 1e6,
            (self.high_hz as f64) / 1e6,
            self.sweeps_scanned,
            self.complete_sweeps,
            self.compared_pairs,
        ));
        out.push_str(&format!(
            "Status: {} ({} localized changes, {} coverage breaks{})\n",
            self.status.as_label(),
            self.changes.len(),
            self.coverage_breaks.len(),
            if self.truncated { ", truncated" } else { "" },
        ));
        if let Some(note) = &self.uncertainty_note {
            out.push_str(&format!("Uncertainty: {note}\n"));
        }
        if !self.coverage_breaks.is_empty() {
            out.push_str("Coverage breaks (never treated as silence):\n");
            for cb in &self.coverage_breaks {
                out.push_str(&format!("  - {}\n", cb.label));
            }
        }
        if self.changes.is_empty() {
            out.push_str("Localized changes: none.\n");
        } else {
            let preview_limit = 20usize;
            if self.changes.len() <= preview_limit {
                out.push_str("Localized changes:\n");
                for ev in &self.changes {
                    out.push_str(&format!("  - {}\n", ev.label));
                }
            } else {
                out.push_str(&format!(
                    "Strongest localized changes (top {preview_limit} of {} total):\n",
                    self.changes.len()
                ));
                for ev in self.strongest_changes(preview_limit) {
                    out.push_str(&format!("  - {}\n", ev.label));
                }
            }
        }
        out
    }

    /// Serialize this change query report to compact, dependency-free JSON.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(2048);
        out.push('{');
        push_kv_str(&mut out, "source", self.source.badge(), true);
        push_kv_str(&mut out, "unit", self.unit.display_label(), false);
        push_kv_str(
            &mut out,
            "calibration",
            match &self.calibration {
                CalibrationState::Uncalibrated => "uncalibrated",
                CalibrationState::Calibrated { .. } => "calibrated",
            },
            false,
        );
        push_kv_str(&mut out, "status", self.status.as_slug(), false);
        push_kv_u64(&mut out, "start_ms", self.start_ms);
        push_kv_u64(&mut out, "end_ms", self.end_ms);
        push_kv_u64(&mut out, "low_hz", self.low_hz);
        push_kv_u64(&mut out, "high_hz", self.high_hz);
        push_kv_u64(&mut out, "sweeps_scanned", self.sweeps_scanned as u64);
        push_kv_u64(&mut out, "complete_sweeps", self.complete_sweeps as u64);
        push_kv_u64(&mut out, "compared_pairs", self.compared_pairs as u64);
        push_kv_u64(&mut out, "truncated", u64::from(self.truncated));
        if let Some(note) = &self.uncertainty_note {
            push_kv_str(&mut out, "uncertainty_note", note, false);
        }
        out.push_str(",\"changes\":[");
        for (idx, ev) in self.changes.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push('{');
            push_kv_u64_first(&mut out, "index", ev.index as u64);
            push_kv_str(&mut out, "kind", ev.kind.as_slug(), false);
            push_kv_u64(&mut out, "prev_ms", ev.prev_ms);
            push_kv_u64(&mut out, "at_ms", ev.at_ms);
            push_kv_u64(&mut out, "first_bin", ev.first_bin as u64);
            push_kv_u64(&mut out, "last_bin", ev.last_bin as u64);
            push_kv_u64(&mut out, "low_hz", ev.low_hz);
            push_kv_u64(&mut out, "high_hz", ev.high_hz);
            push_kv_u64(&mut out, "peak_bin", ev.peak_bin as u64);
            push_kv_u64(&mut out, "peak_hz", ev.peak_hz);
            push_kv_f32(&mut out, "before_db", ev.before_db);
            push_kv_f32(&mut out, "after_db", ev.after_db);
            push_kv_f32(&mut out, "delta_db", ev.delta_db);
            push_kv_str(&mut out, "label", &ev.label, false);
            out.push('}');
        }
        out.push_str("],\"coverage_breaks\":[");
        for (idx, cb) in self.coverage_breaks.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push('{');
            push_kv_str(&mut out, "kind", cb.kind.as_slug(), true);
            push_kv_u64(&mut out, "start_ms", cb.start_ms);
            push_kv_u64(&mut out, "end_ms", cb.end_ms);
            push_kv_u64(&mut out, "missing_bins", cb.missing_bins as u64);
            push_kv_u64(&mut out, "clipped_bins", cb.clipped_bins as u64);
            push_kv_str(&mut out, "label", &cb.label, false);
            out.push('}');
        }
        out.push_str("]}");
        out
    }
}

#[allow(clippy::too_many_arguments)]
fn detect_sweep_pair_changes(
    prev_ms: u64,
    prev_bins: &[BinSample],
    cur_ms: u64,
    cur_bins: &[BinSample],
    low_hz: u64,
    step_hz: u64,
    threshold_db: f32,
    delta_min: f32,
    min_bins: usize,
    merge_gap: usize,
    max_events: usize,
    unit: PowerUnit,
    out: &mut Vec<LocalizedChange>,
    truncated: &mut bool,
) {
    // Classify each bin independently as None, Rise (+delta), or Fall (-delta).
    // Any Missing or Clipped cell on either side yields None (never coerced to 0.0).
    let n = prev_bins.len().min(cur_bins.len());
    let mut dir = vec![0i8; n];
    for i in 0..n {
        if let (BinSample::Value(a), BinSample::Value(b)) = (prev_bins[i], cur_bins[i]) {
            let d = b - a;
            if d >= delta_min && b >= threshold_db {
                dir[i] = 1;
            } else if d <= -delta_min && a >= threshold_db {
                dir[i] = -1;
            }
        }
    }

    // Extract contiguous clusters for rises (+1) and falls (-1) separately so an
    // adjacent rise and fall never merge into one ambiguous cluster.
    for sign in [1i8, -1i8] {
        let mut i = 0usize;
        while i < n {
            if dir[i] != sign {
                i += 1;
                continue;
            }
            let start = i;
            let mut last_match = i;
            let mut changed_count = 1usize;
            i += 1;
            while i < n {
                if dir[i] == sign {
                    last_match = i;
                    changed_count += 1;
                    i += 1;
                } else if i.saturating_sub(last_match) <= merge_gap && dir[i] == 0 {
                    i += 1;
                } else {
                    break;
                }
            }

            if changed_count < min_bins {
                continue;
            }
            if out.len() >= max_events {
                *truncated = true;
                return;
            }

            // Determine peak bin and whether the cluster crossed threshold or surged/dropped.
            let mut peak_idx = start;
            let mut peak_before = 0.0_f32;
            let mut peak_after = 0.0_f32;
            let mut peak_abs_delta = -1.0_f32;
            let mut crossed_threshold = 0usize;
            for k in start..=last_match {
                if dir[k] != sign {
                    continue;
                }
                if let (BinSample::Value(a), BinSample::Value(b)) = (prev_bins[k], cur_bins[k]) {
                    if (sign > 0 && a < threshold_db && b >= threshold_db)
                        || (sign < 0 && a >= threshold_db && b < threshold_db)
                    {
                        crossed_threshold += 1;
                    }
                    let abs_d = (b - a).abs();
                    if abs_d > peak_abs_delta {
                        peak_abs_delta = abs_d;
                        peak_idx = k;
                        peak_before = a;
                        peak_after = b;
                    }
                }
            }

            let kind = if sign > 0 {
                if crossed_threshold * 2 >= changed_count {
                    ChangeEventKind::BandOnset
                } else {
                    ChangeEventKind::BandSurge
                }
            } else if crossed_threshold * 2 >= changed_count {
                ChangeEventKind::BandOffset
            } else {
                ChangeEventKind::BandDrop
            };

            let cl_low_hz = low_hz.saturating_add((start as u64).saturating_mul(step_hz));
            let cl_high_hz =
                low_hz.saturating_add(((last_match + 1) as u64).saturating_mul(step_hz));
            let peak_hz = low_hz
                .saturating_add((peak_idx as u64).saturating_mul(step_hz))
                .saturating_add(step_hz / 2);
            let delta_db = peak_after - peak_before;
            let index = out.len();
            let label = format!(
                "{:.1} s (from {:.1} s): {} at {:.3} to {:.3} MHz (bins {}..={}, peak {:.3} MHz: {:.1} to {:.1} {}, {:+.1} dB)",
                (cur_ms as f64) / 1000.0,
                (prev_ms as f64) / 1000.0,
                kind.as_label(),
                (cl_low_hz as f64) / 1e6,
                (cl_high_hz as f64) / 1e6,
                start + 1,
                last_match + 1,
                (peak_hz as f64) / 1e6,
                peak_before,
                peak_after,
                unit.display_label(),
                delta_db,
            );
            out.push(LocalizedChange {
                index,
                kind,
                prev_ms,
                at_ms: cur_ms,
                first_bin: start + 1,
                last_bin: last_match + 1,
                low_hz: cl_low_hz,
                high_hz: cl_high_hz,
                peak_bin: peak_idx + 1,
                peak_hz,
                before_db: peak_before,
                after_db: peak_after,
                delta_db,
                label,
            });
        }
    }
}

/// One verification gate result from [`verify_change_query_suite`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeQueryGateResult {
    /// Gate identifier.
    pub name: &'static str,
    /// True when the gate passed all assertions.
    pub passed: bool,
    /// Concise evidence summary.
    pub detail: String,
}

/// Complete offline verification report for waterfall change localization and planted negative controls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeQuerySuiteReport {
    /// Ordered gate results.
    pub gates: Vec<ChangeQueryGateResult>,
    /// True only if every gate passed.
    pub all_passed: bool,
}

impl ChangeQuerySuiteReport {
    /// Format a concise multi-line report for `seefi verify-change-query`.
    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        out.push_str("SeeFi Waterfall Change Query Verification Suite (#45)\n");
        for gate in &self.gates {
            let tag = if gate.passed { "PASS" } else { "FAIL" };
            out.push_str(&format!("  [{tag}] {}: {}\n", gate.name, gate.detail));
        }
        let passed_n = self.gates.iter().filter(|g| g.passed).count();
        out.push_str(&format!(
            "Summary: {passed_n}/{} gates passed ({})\n",
            self.gates.len(),
            if self.all_passed { "PASS" } else { "FAIL" },
        ));
        out
    }
}

fn build_synthetic_timeline(
    total_ms: u64,
    step_ms: u64,
    gap: Option<(u64, u64)>,
    mut fill: impl FnMut(u64, &mut [BinSample], &mut Pcg32),
) -> Result<SpectrumTimeline, CoreError> {
    let cal = CalibrationState::Uncalibrated;
    let range = FrequencyRange::try_new(Hz::from_mhz(2_400), Hz::from_mhz(2_488))?;
    let n_bins = 704usize;
    let step_hz = 125_000u64;
    let mut tl = SpectrumTimeline::new(SourceKind::Synthetic, cal.clone());
    let mut rng = Pcg32::new(0x0045_C0DE, 97);

    let mut ms = 0u64;
    while ms <= total_ms {
        if let Some((g0, g1)) = gap {
            if ms == g0 {
                tl.push_gap(AcquisitionGap::try_new(
                    MonotonicNs::from_ms(g0),
                    MonotonicNs::from_ms(g1),
                    GapReason::IntentionalFixture,
                )?);
            }
            if (g0..g1).contains(&ms) {
                ms = ms.saturating_add(step_ms);
                continue;
            }
        }
        let mut bins = vec![BinSample::Value(-92.0); n_bins];
        fill(ms, &mut bins, &mut rng);
        tl.push_sweep(SweepRow::try_new(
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
        )?)?;
        ms = ms.saturating_add(step_ms);
    }
    Ok(tl)
}

fn contains_forbidden_spoiler(text: &str) -> Option<&'static str> {
    const FORBIDDEN: &[&str] = &[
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
    let lower = text.to_ascii_lowercase();
    for token in lower.split(|c: char| !c.is_ascii_alphanumeric()) {
        if let Some(&word) = FORBIDDEN.iter().find(|&&w| w == token) {
            return Some(word);
        }
    }
    None
}

/// Run the full deterministic offline verification suite and planted negative controls for #45.
pub fn verify_change_query_suite() -> Result<ChangeQuerySuiteReport, CoreError> {
    let mut gates = Vec::with_capacity(8);

    // Gate 1: Case 001 (Movie Night) scene-capped + full localization and zero spoiler leakage.
    {
        let (_, tl) = Case::open()?;
        let capped = ChangeQueryReport::query(
            &tl,
            &ChangeQueryConfig {
                until_ms: Some(84_000),
                ..ChangeQueryConfig::default()
            },
        );
        let full = ChangeQueryReport::query(&tl, &ChangeQueryConfig::default());
        let no_future_leak = capped.end_ms <= 84_000
            && capped.changes.iter().all(|c| c.at_ms <= 84_000)
            && capped.coverage_breaks.is_empty();
        // Major Movie Night interruption starts at 92,000 ms across 2430..2474 MHz.
        let found_major_onset = full.changes.iter().any(|c| {
            c.kind.is_rise()
                && c.at_ms == 92_000
                && c.low_hz <= 2_458_000_000
                && c.high_hz >= 2_456_000_000
                && c.delta_db >= 20.0
        });
        // Explicit 130..144 s gap preserved, with zero transitions crossing it.
        let found_explicit_gap = full.coverage_breaks.iter().any(|b| {
            b.kind == CoverageBreakKind::ExplicitGap && b.start_ms == 130_000 && b.end_ms == 144_000
        });
        let no_cross_gap_event = full
            .changes
            .iter()
            .all(|c| !(c.prev_ms < 130_000 && c.at_ms >= 144_000));
        let combined_text = format!(
            "{} {} {} {}",
            capped.format_text(),
            full.format_text(),
            capped.to_json(),
            full.to_json()
        );
        let spoiler = contains_forbidden_spoiler(&combined_text);
        let passed = no_future_leak
            && found_major_onset
            && found_explicit_gap
            && no_cross_gap_event
            && spoiler.is_none()
            && full.status == ChangeQueryStatus::ChangesDetected;
        gates.push(ChangeQueryGateResult {
            name: "movie_night_case_001_localization_and_no_spoilers",
            passed,
            detail: format!(
                "capped_end_ms={}, full_changes={}, major_92s_onset={}, gap_130_144s={}, cross_gap_clean={}, spoiler={:?}",
                capped.end_ms,
                full.changes.len(),
                found_major_onset,
                found_explicit_gap,
                no_cross_gap_event,
                spoiler
            ),
        });
    }

    // Gate 2: Two-burst / quiet / explicit 12 s gap synthetic replay.
    {
        let tl = build_synthetic_timeline(120_000, 500, Some((70_000, 82_000)), |ms, bins, _| {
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
        })?;
        let rep = ChangeQueryReport::query(&tl, &ChangeQueryConfig::default());
        let expected_hits = rep.changes.len() == 4
            && rep.changes[0].kind == ChangeEventKind::BandOnset
            && rep.changes[0].at_ms == 25_000
            && rep.changes[0].low_hz == 2_420_000_000
            && rep.changes[0].high_hz == 2_430_000_000
            && rep.changes[1].kind == ChangeEventKind::BandOffset
            && rep.changes[1].at_ms == 35_000
            && rep.changes[2].kind == ChangeEventKind::BandOnset
            && rep.changes[2].at_ms == 95_000
            && rep.changes[2].low_hz == 2_460_000_000
            && rep.changes[2].high_hz == 2_470_000_000
            && rep.changes[3].kind == ChangeEventKind::BandOffset
            && rep.changes[3].at_ms == 108_000;
        let gap_ok = rep.coverage_breaks.len() == 1
            && rep.coverage_breaks[0].kind == CoverageBreakKind::ExplicitGap
            && rep.coverage_breaks[0].start_ms == 70_000
            && rep.coverage_breaks[0].end_ms == 82_000;
        let passed = expected_hits && gap_ok && rep.uncertainty_note.is_some();
        gates.push(ChangeQueryGateResult {
            name: "two_burst_quiet_gap_exact_localization",
            passed,
            detail: format!(
                "events={}, gap_ok={}, status={}",
                rep.changes.len(),
                gap_ok,
                rep.status.as_slug()
            ),
        });
    }

    // Gate 3: Planted negative control: quiet baseline with deterministic thermal noise.
    {
        let tl = build_synthetic_timeline(60_000, 500, None, |_, bins, rng| {
            for b in bins.iter_mut() {
                let jitter = (rng.next_f64_open0() - 0.5) * 5.0; // +/-2.5 dB thermal noise
                *b = BinSample::Value((-92.0 + jitter) as f32);
            }
        })?;
        let rep = ChangeQueryReport::query(&tl, &ChangeQueryConfig::default());
        let passed = rep.status == ChangeQueryStatus::NoChangeDetected
            && rep.changes.is_empty()
            && rep.coverage_breaks.is_empty()
            && rep.uncertainty_note.is_none();
        gates.push(ChangeQueryGateResult {
            name: "negative_control_quiet_baseline_zero_false_calls",
            passed,
            detail: format!(
                "status={}, false_changes={}, breaks={}",
                rep.status.as_slug(),
                rep.changes.len(),
                rep.coverage_breaks.len()
            ),
        });
    }

    // Gate 4: Planted negative control: steady unchanging carrier baseline.
    {
        let tl = build_synthetic_timeline(60_000, 500, None, |_, bins, rng| {
            for (idx, b) in bins.iter_mut().enumerate() {
                let jitter = (rng.next_f64_open0() - 0.5) * 3.0;
                let base = if (300..340).contains(&idx) {
                    -54.0
                } else {
                    -92.0
                };
                *b = BinSample::Value((base + jitter) as f32);
            }
        })?;
        let rep = ChangeQueryReport::query(&tl, &ChangeQueryConfig::default());
        let passed = rep.status == ChangeQueryStatus::NoChangeDetected && rep.changes.is_empty();
        gates.push(ChangeQueryGateResult {
            name: "negative_control_steady_carrier_zero_false_calls",
            passed,
            detail: format!(
                "status={}, false_changes={}",
                rep.status.as_slug(),
                rep.changes.len()
            ),
        });
    }

    // Gate 5: Planted negative control: quiet + explicit gap must report uncertainty, never NoChangeDetected.
    {
        let tl = build_synthetic_timeline(60_000, 500, Some((20_000, 30_000)), |_, bins, rng| {
            for b in bins.iter_mut() {
                let jitter = (rng.next_f64_open0() - 0.5) * 4.0;
                *b = BinSample::Value((-92.0 + jitter) as f32);
            }
        })?;
        let rep = ChangeQueryReport::query(&tl, &ChangeQueryConfig::default());
        let passed = rep.status == ChangeQueryStatus::CoverageGapsOnly
            && rep.changes.is_empty()
            && rep.coverage_breaks.len() == 1
            && rep
                .uncertainty_note
                .as_deref()
                .is_some_and(|n| n.contains("explicit gap"));
        gates.push(ChangeQueryGateResult {
            name: "negative_control_gap_only_reports_uncertainty",
            passed,
            detail: format!(
                "status={}, changes={}, breaks={}",
                rep.status.as_slug(),
                rep.changes.len(),
                rep.coverage_breaks.len()
            ),
        });
    }

    // Gate 6: Planted negative control: empty / all-gap timeline reports InsufficientCoverage.
    {
        let mut empty_tl =
            SpectrumTimeline::new(SourceKind::Synthetic, CalibrationState::Uncalibrated);
        empty_tl.push_gap(AcquisitionGap::try_new(
            MonotonicNs::from_ms(0),
            MonotonicNs::from_ms(10_000),
            GapReason::IntentionalFixture,
        )?);
        let rep = ChangeQueryReport::query(&empty_tl, &ChangeQueryConfig::default());
        let passed = rep.status == ChangeQueryStatus::InsufficientCoverage
            && rep.changes.is_empty()
            && rep.coverage_breaks.len() == 1
            && rep.uncertainty_note.is_some();
        gates.push(ChangeQueryGateResult {
            name: "negative_control_all_gap_insufficient_coverage",
            passed,
            detail: format!(
                "status={}, breaks={}",
                rep.status.as_slug(),
                rep.coverage_breaks.len()
            ),
        });
    }

    // Gate 7: Planted narrow single-band change (<1% of spectrum: 6 bins = 0.75 MHz at 2440 MHz).
    {
        // Bins 320..326 => 2440.000 to 2440.750 MHz (0.85% of 704 bins).
        let tl = build_synthetic_timeline(50_000, 500, None, |ms, bins, _| {
            if (20_000..30_000).contains(&ms) {
                for b in bins.iter_mut().take(326).skip(320) {
                    *b = BinSample::Value(-55.0);
                }
            }
        })?;
        let rep = ChangeQueryReport::query(&tl, &ChangeQueryConfig::default());
        let passed = rep.status == ChangeQueryStatus::ChangesDetected
            && rep.changes.len() == 2
            && rep.changes[0].kind == ChangeEventKind::BandOnset
            && rep.changes[0].at_ms == 20_000
            && rep.changes[0].low_hz == 2_440_000_000
            && rep.changes[0].high_hz == 2_440_750_000
            && rep.changes[1].kind == ChangeEventKind::BandOffset
            && rep.changes[1].at_ms == 30_000
            && rep.changes[1].low_hz == 2_440_000_000
            && rep.changes[1].high_hz == 2_440_750_000;
        gates.push(ChangeQueryGateResult {
            name: "planted_narrow_single_band_change_localization",
            passed,
            detail: format!(
                "events={}, onset_ms={:?}, offset_ms={:?}",
                rep.changes.len(),
                rep.changes.first().map(|c| c.at_ms),
                rep.changes.get(1).map(|c| c.at_ms)
            ),
        });
    }

    // Gate 8: Planted multi-band simultaneous + staggered changes + incomplete sweep guard.
    {
        // Band A: bins 120..152 (2415..2419 MHz) active 10..30 s
        // Band B: bins 544..576 (2468..2472 MHz) active 10..20 s (simultaneous onset with A)
        //         and 25..35 s (staggered onset while A is already active)
        // Sweep at 40 s has missing bins (bins 200..210) -> must be recorded as IncompleteSweep,
        // never as a signal onset or offset.
        let tl = build_synthetic_timeline(50_000, 500, None, |ms, bins, _| {
            if (10_000..30_000).contains(&ms) {
                for b in bins.iter_mut().take(152).skip(120) {
                    *b = BinSample::Value(-50.0);
                }
            }
            if (10_000..20_000).contains(&ms) || (25_000..35_000).contains(&ms) {
                for b in bins.iter_mut().take(576).skip(544) {
                    *b = BinSample::Value(-48.0);
                }
            }
            if ms == 40_000 {
                for b in bins.iter_mut().take(210).skip(200) {
                    *b = BinSample::Missing;
                }
            }
        })?;
        let rep = ChangeQueryReport::query(&tl, &ChangeQueryConfig::default());
        let sim_onsets_at_10s = rep
            .changes
            .iter()
            .filter(|c| c.kind == ChangeEventKind::BandOnset && c.at_ms == 10_000)
            .count();
        let band_b_staggered_onset = rep.changes.iter().any(|c| {
            c.kind == ChangeEventKind::BandOnset
                && c.at_ms == 25_000
                && c.low_hz == 2_468_000_000
                && c.high_hz == 2_472_000_000
        });
        let band_a_offset = rep.changes.iter().any(|c| {
            c.kind == ChangeEventKind::BandOffset
                && c.at_ms == 30_000
                && c.low_hz == 2_415_000_000
                && c.high_hz == 2_419_000_000
        });
        let band_b_final_offset = rep.changes.iter().any(|c| {
            c.kind == ChangeEventKind::BandOffset
                && c.at_ms == 35_000
                && c.low_hz == 2_468_000_000
                && c.high_hz == 2_472_000_000
        });
        let no_false_change_at_missing_40s = rep
            .changes
            .iter()
            .all(|c| c.at_ms != 40_000 && c.at_ms != 40_500);
        let incomplete_recorded = rep.coverage_breaks.len() == 1
            && rep.coverage_breaks[0].kind == CoverageBreakKind::IncompleteSweep
            && rep.coverage_breaks[0].start_ms == 40_000
            && rep.coverage_breaks[0].missing_bins == 10;
        let passed = rep.changes.len() == 6
            && sim_onsets_at_10s == 2
            && band_b_staggered_onset
            && band_a_offset
            && band_b_final_offset
            && no_false_change_at_missing_40s
            && incomplete_recorded;
        gates.push(ChangeQueryGateResult {
            name: "planted_multi_band_simultaneous_staggered_and_missing_guard",
            passed,
            detail: format!(
                "events={}, sim_10s={}, staggered_25s={}, incomplete_40s={}, missing_clean={}",
                rep.changes.len(),
                sim_onsets_at_10s,
                band_b_staggered_onset,
                incomplete_recorded,
                no_false_change_at_missing_40s
            ),
        });
    }

    let all_passed = gates.iter().all(|g| g.passed);
    Ok(ChangeQuerySuiteReport { gates, all_passed })
}

fn push_escaped_json_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out.push('"');
}

fn push_kv_str(out: &mut String, key: &str, val: &str, first: bool) {
    if !first {
        out.push(',');
    }
    push_escaped_json_str(out, key);
    out.push(':');
    push_escaped_json_str(out, val);
}

fn push_kv_u64_first(out: &mut String, key: &str, val: u64) {
    push_escaped_json_str(out, key);
    out.push(':');
    out.push_str(&val.to_string());
}

fn push_kv_u64(out: &mut String, key: &str, val: u64) {
    out.push(',');
    push_kv_u64_first(out, key, val);
}

fn push_kv_f32(out: &mut String, key: &str, val: f32) {
    out.push(',');
    push_escaped_json_str(out, key);
    out.push(':');
    if val.is_finite() {
        out.push_str(&format!("{val:.2}"));
    } else {
        out.push_str("null");
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn full_change_query_verification_suite_passes_all_eight_gates() {
        let suite = verify_change_query_suite().unwrap();
        assert_eq!(suite.gates.len(), 8);
        for gate in &suite.gates {
            assert!(gate.passed, "gate '{}' failed: {}", gate.name, gate.detail);
        }
        assert!(suite.all_passed);
        let text = suite.format_text();
        assert!(text.contains("8/8 gates passed (PASS)"));
    }

    #[test]
    fn surge_and_drop_on_active_carrier_are_localized_distinct_from_onset_and_offset() {
        // Carrier starts active at -65 dB, surges to -40 dB at 10 s, drops back to -65 dB at 20 s.
        let tl = build_synthetic_timeline(30_000, 500, None, |ms, bins, _| {
            let level = if (10_000..20_000).contains(&ms) {
                -40.0
            } else {
                -65.0
            };
            for b in bins.iter_mut().take(420).skip(400) {
                *b = BinSample::Value(level);
            }
        })
        .unwrap();
        let rep = ChangeQueryReport::query(&tl, &ChangeQueryConfig::default());
        assert_eq!(rep.status, ChangeQueryStatus::ChangesDetected);
        assert_eq!(rep.changes.len(), 2);
        assert_eq!(rep.changes[0].kind, ChangeEventKind::BandSurge);
        assert_eq!(rep.changes[0].at_ms, 10_000);
        assert!((rep.changes[0].delta_db - 25.0).abs() < 0.1);
        assert_eq!(rep.changes[1].kind, ChangeEventKind::BandDrop);
        assert_eq!(rep.changes[1].at_ms, 20_000);
        assert!((rep.changes[1].delta_db + 25.0).abs() < 0.1);
    }

    #[test]
    fn strongest_changes_surfaces_wide_high_power_movie_night_interruption() {
        let (_, tl) = Case::open().unwrap();
        let rep = ChangeQueryReport::query(&tl, &ChangeQueryConfig::default());
        let top = rep.strongest_changes(10);
        assert!(!top.is_empty());
        assert!(
            top.iter().any(|c| c.at_ms == 92_000 && c.kind.is_rise()),
            "expected 92 s major interruption in top 10 strongest changes: {top:?}"
        );
    }
}
