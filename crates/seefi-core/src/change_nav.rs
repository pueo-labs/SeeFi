//! Bounded keyboard-accessible waterfall change-timeline and sub-band navigation model.
//!
//! Derives a three-level representation strictly from the same `SpectrumTimeline` bins and
//! `TimelineEntry::Gap` flags drawn by the 2D waterfall rasterizer:
//! 1. **Overview** (`ChangeOverview`): source provenance, declared power unit and calibration
//!    state, visible time/frequency span, and counts of active, quiet, gap, and incomplete coverage.
//! 2. **Linked change intervals & frequency sub-bands** (`ChangeInterval`, `FreqBandSummary`):
//!    time-first contiguous runs (`Quiet`, `Active`, `HighActivity`, `Gap`, `Incomplete`) and
//!    frequency-first sub-bands across the visible span, with on-demand neighbor comparisons that
//!    never treat a gap as silence or compare across missing coverage.
//! 3. **Exact cell inspection** (`CellInspection`): exact monotonic timestamp, inclusive/exclusive
//!    frequency bounds, and retained `BinSample` (or explicit unknown power on a gap).
//!
//! Epistemic rules enforced throughout:
//! - Never reports an acquisition gap or `BinSample::Missing` as silence or `0.0`.
//! - Never infers a device, person, or cause, and never leaks timestamps past `until_ms`.
//! - Preserves `SourceKind`, `PowerUnit`, `CalibrationState`, and missing coverage at every level.

use crate::provenance::SourceKind;
use crate::spectrum::{BinSample, GapReason, SpectrumTimeline, TimelineEntry};
use crate::units::{CalibrationState, PowerUnit};

/// Default uncalibrated activity threshold in `dBFS (uncal)` matching `case_rows`.
pub const DEFAULT_ACTIVITY_THRESHOLD_DB: f32 = -75.0;
/// Maximum timeline entries scanned per bounded navigation build.
pub const MAX_NAV_ENTRIES: usize = 4_096;
/// Maximum frequency bins per sweep scanned per bounded navigation build.
pub const MAX_NAV_BINS: usize = 4_096;
/// Maximum grouped time intervals retained in a bounded timeline.
pub const MAX_NAV_INTERVALS: usize = 256;
/// Number of linked frequency-first sub-bands across the visible band.
pub const DEFAULT_FREQ_BANDS: usize = 8;

/// Objective activity or coverage class of a contiguous time interval.
///
/// Labels describe only measured occupancy and coverage state, never a device or cause.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntervalKind {
    /// Complete sweeps with fewer than 5% of valid bins at or above the activity threshold.
    Quiet,
    /// Complete sweeps with moderate occupancy (`5%..30%` of bins at or above threshold).
    Active,
    /// Complete sweeps with high occupancy (`>= 30%`) or strong peak (`>= threshold + 25 dB`).
    HighActivity,
    /// Explicit unmeasured acquisition gap (`TimelineEntry::Gap`). Power is unknown.
    Gap,
    /// Sweeps containing `BinSample::Missing` or `BinSample::Clipped` cells.
    Incomplete,
}

impl IntervalKind {
    /// Machine-readable kind slug for JSON serialization.
    #[must_use]
    pub const fn as_slug(self) -> &'static str {
        match self {
            Self::Quiet => "quiet",
            Self::Active => "active",
            Self::HighActivity => "high_activity",
            Self::Gap => "gap",
            Self::Incomplete => "incomplete",
        }
    }

    /// Plain-language neutral label (no device or cause inference).
    #[must_use]
    pub const fn as_label(self) -> &'static str {
        match self {
            Self::Quiet => "Quiet interval",
            Self::Active => "Active interval",
            Self::HighActivity => "High-activity burst",
            Self::Gap => "Explicit gap (no data)",
            Self::Incomplete => "Incomplete coverage",
        }
    }

    /// True when this interval represents missing or incomplete coverage rather than complete quiet/active data.
    #[must_use]
    pub const fn has_coverage_break(self) -> bool {
        matches!(self, Self::Gap | Self::Incomplete)
    }
}

/// Level 1 overview of the visible waterfall window.
#[derive(Debug, Clone, PartialEq)]
pub struct ChangeOverview {
    /// Timeline provenance (`SYNTHETIC`, `REPLAY`, or `LIVE`).
    pub source: SourceKind,
    /// Power unit declared by calibration state (`dBFS (uncal)` or `dBm`).
    pub unit: PowerUnit,
    /// Explicit calibration state (`Uncalibrated` vs `Calibrated`).
    pub calibration: CalibrationState,
    /// Threshold used to count active bins per sweep.
    pub threshold_db: f32,
    /// First visible timestamp in milliseconds.
    pub start_ms: u64,
    /// Last visible timestamp in milliseconds (clamped by `until_ms` if provided).
    pub end_ms: u64,
    /// Lower frequency bound in Hz (if at least one sweep is visible).
    pub low_hz: u64,
    /// Upper frequency bound in Hz (if at least one sweep is visible).
    pub high_hz: u64,
    /// Number of bins per sweep.
    pub bin_count: usize,
    /// Total visible entries (sweeps + explicit gaps) scanned.
    pub entry_count: usize,
    /// Total visible sweeps scanned.
    pub sweep_count: usize,
    /// Number of grouped `Active` or `HighActivity` intervals.
    pub active_interval_count: usize,
    /// Number of grouped `Quiet` intervals.
    pub quiet_interval_count: usize,
    /// Number of explicit `Gap` intervals.
    pub gap_interval_count: usize,
    /// Number of grouped `Incomplete` intervals.
    pub incomplete_interval_count: usize,
    /// Total `BinSample::Missing` cells observed across visible sweeps.
    pub missing_bin_count: usize,
    /// Total `BinSample::Clipped` cells observed across visible sweeps.
    pub clipped_bin_count: usize,
    /// True if scanning stopped at `MAX_NAV_ENTRIES` or `MAX_NAV_INTERVALS`.
    pub truncated: bool,
}

impl ChangeOverview {
    /// Format a concise single-paragraph overview preserving source, unit, calibration, and coverage.
    #[must_use]
    pub fn format_summary(&self) -> String {
        let cal_text = match &self.calibration {
            CalibrationState::Uncalibrated => "uncalibrated relative power".to_owned(),
            CalibrationState::Calibrated { id, .. } => format!("calibrated [{}]", id.as_str()),
        };
        let lo_mhz = (self.low_hz as f64) / 1_000_000.0;
        let hi_mhz = (self.high_hz as f64) / 1_000_000.0;
        format!(
            "{} ({}, {}). {:.1} to {:.1} s, {:.3} to {:.3} MHz ({} bins, {} sweeps). {} active/burst, {} quiet, {} explicit gap, {} incomplete intervals ({} missing bins, {} clipped bins).",
            self.source.badge(),
            self.unit.display_label(),
            cal_text,
            (self.start_ms as f64) / 1000.0,
            (self.end_ms as f64) / 1000.0,
            lo_mhz,
            hi_mhz,
            self.bin_count,
            self.sweep_count,
            self.active_interval_count,
            self.quiet_interval_count,
            self.gap_interval_count,
            self.incomplete_interval_count,
            self.missing_bin_count,
            self.clipped_bin_count,
        )
    }
}

/// One sweep or explicit gap entry aligned 1:1 with the flat sweep table.
#[derive(Debug, Clone, PartialEq)]
pub struct NavRow {
    /// Index in the visible timeline row list (`0..rows.len()`).
    pub row_index: usize,
    /// Monotonic timestamp in milliseconds (gap start for a gap).
    pub ms: u64,
    /// Gap end timestamp in milliseconds clamped to `until_ms`, if this row is an explicit gap.
    pub gap_until_ms: Option<u64>,
    /// Gap reason if this row is an explicit gap.
    pub gap_reason: Option<GapReason>,
    /// Objective interval kind for this row.
    pub kind: IntervalKind,
    /// Count of valid bins at or above threshold (0 for gaps).
    pub above_count: usize,
    /// Count of valid non-missing, non-clipped bins (0 for gaps).
    pub valid_count: usize,
    /// Count of missing bins in this sweep.
    pub missing_count: usize,
    /// Count of clipped bins in this sweep.
    pub clipped_count: usize,
    /// Peak complete cell `(1-based bin index, center_hz, db)` if any valid bin exists.
    pub peak: Option<(usize, u64, f32)>,
    /// Inclusive lower active frequency bound (first bin >= threshold) in Hz, if any.
    pub active_low_hz: Option<u64>,
    /// Exclusive upper active frequency bound (last bin >= threshold) in Hz, if any.
    pub active_high_hz: Option<u64>,
}

impl NavRow {
    /// Percentage of valid bins at or above threshold (`None` for gaps or zero valid bins).
    #[must_use]
    pub fn active_share_pct(&self) -> Option<f64> {
        if self.gap_until_ms.is_some() || self.valid_count == 0 {
            None
        } else {
            Some(100.0 * (self.above_count as f64) / (self.valid_count as f64))
        }
    }
}

/// Level 2 time-first contiguous change interval.
#[derive(Debug, Clone, PartialEq)]
pub struct ChangeInterval {
    /// Zero-based interval index.
    pub index: usize,
    /// Objective interval class (`Quiet`, `Active`, `HighActivity`, `Gap`, `Incomplete`).
    pub kind: IntervalKind,
    /// Inclusive start time in milliseconds.
    pub start_ms: u64,
    /// Inclusive end time in milliseconds (clamped to `until_ms` for trailing gaps).
    pub end_ms: u64,
    /// First row index in `ChangeTimeline::rows` belonging to this interval.
    pub first_row_index: usize,
    /// Last row index in `ChangeTimeline::rows` belonging to this interval.
    pub last_row_index: usize,
    /// Representative row index for jumping directly onto the canvas (peak row for active/quiet, gap row for gap).
    pub focus_row_index: usize,
    /// Number of sweeps covered (`0` for an explicit gap).
    pub sweep_count: usize,
    /// Mean percentage of valid bins at or above threshold (`None` for `Gap` or zero valid bins).
    pub mean_active_share_pct: Option<f64>,
    /// Peak complete cell `(1-based bin index, center_hz, db)` within this interval (`None` for `Gap`).
    pub peak: Option<(usize, u64, f32)>,
    /// Frequency span of bins at or above threshold within this interval, if any.
    pub active_freq_span_hz: Option<(u64, u64)>,
    /// Total missing bins inside this interval.
    pub missing_bins: usize,
    /// Total clipped bins inside this interval.
    pub clipped_bins: usize,
    /// Explicit gap reason when `kind == IntervalKind::Gap`.
    pub gap_reason: Option<GapReason>,
    /// Plain-language neutral label for native lists/tables.
    pub label: String,
}

/// Strongest complete cell within a sub-band: `(row_index, ms, 1-based bin, center_hz, db)`.
pub type BandPeak = (usize, u64, usize, u64, f32);

/// Level 2 frequency-first sub-band summary linked to the exact same sweeps and gaps.
#[derive(Debug, Clone, PartialEq)]
pub struct FreqBandSummary {
    /// Zero-based sub-band index.
    pub index: usize,
    /// Inclusive lower frequency bound in Hz.
    pub low_hz: u64,
    /// Exclusive upper frequency bound in Hz.
    pub high_hz: u64,
    /// First 1-based bin index in this sub-band.
    pub first_bin: usize,
    /// Last 1-based bin index in this sub-band.
    pub last_bin: usize,
    /// Number of complete visible sweeps where at least one bin in this sub-band reached threshold.
    pub active_sweeps: usize,
    /// Total complete visible sweeps covering this sub-band.
    pub complete_sweeps: usize,
    /// Number of explicit acquisition gaps in the visible window (power unknown across all bands).
    pub gap_count: usize,
    /// Count of missing bins inside this sub-band across visible sweeps.
    pub missing_bins: usize,
    /// Count of clipped bins inside this sub-band across visible sweeps.
    pub clipped_bins: usize,
    /// Strongest complete cell in this sub-band: `(row_index, ms, 1-based bin, center_hz, db)`.
    pub peak: Option<BandPeak>,
    /// First visible timestamp where this sub-band reached threshold, if any.
    pub first_active_ms: Option<u64>,
    /// Last visible timestamp where this sub-band reached threshold, if any.
    pub last_active_ms: Option<u64>,
    /// Plain-language neutral label for native controls.
    pub label: String,
}

/// Level 3 exact cell inspection result derived directly from the retained sweep or gap.
#[derive(Debug, Clone, PartialEq)]
pub struct CellInspection {
    /// Row index in `ChangeTimeline::rows`.
    pub row_index: usize,
    /// Monotonic timestamp in milliseconds.
    pub ms: u64,
    /// Gap end timestamp in milliseconds if this row is an explicit gap.
    pub gap_until_ms: Option<u64>,
    /// Selected 1-based bin index (`None` for a gap or out-of-range bin).
    pub bin: Option<usize>,
    /// Inclusive lower frequency bound of the selected bin in Hz.
    pub low_hz: Option<u64>,
    /// Exclusive upper frequency bound of the selected bin in Hz.
    pub high_hz: Option<u64>,
    /// Center frequency of the selected bin in Hz (`None` for gap/missing/clipped).
    pub center_hz: Option<u64>,
    /// Exact retained bin sample (`None` for an explicit gap).
    pub sample: Option<BinSample>,
    /// Provenance badge.
    pub source: SourceKind,
    /// Declared power unit.
    pub unit: PowerUnit,
    /// Calibration state.
    pub calibration: CalibrationState,
    /// Concise honest readout text for screen readers and status strip.
    pub text: String,
}

/// Bounded three-level waterfall change navigation model.
#[derive(Debug, Clone, PartialEq)]
pub struct ChangeTimeline {
    /// Level 1 overview.
    pub overview: ChangeOverview,
    /// Flat per-entry rows (aligned with the underlying sweep/gap order up to `until_ms`).
    pub rows: Vec<NavRow>,
    /// Level 2 time-first contiguous change intervals.
    pub intervals: Vec<ChangeInterval>,
    /// Level 2 frequency-first sub-band summaries.
    pub bands: Vec<FreqBandSummary>,
}

impl ChangeTimeline {
    /// Build a bounded three-level change-navigation timeline from `timeline` up to `until_ms`.
    #[must_use]
    pub fn from_timeline(
        timeline: &SpectrumTimeline,
        until_ms: Option<u64>,
        threshold_db: f32,
    ) -> Self {
        let source = timeline.source();
        let calibration = timeline.calibration().clone();
        let unit = calibration.power_unit();
        let high_peak_db = threshold_db + 25.0;

        let mut rows: Vec<NavRow> = Vec::new();
        let mut low_hz = 0u64;
        let mut high_hz = 0u64;
        let mut bin_count = 0usize;
        let mut sweep_count = 0usize;
        let mut total_missing = 0usize;
        let mut total_clipped = 0usize;
        let mut start_ms = u64::MAX;
        let mut end_ms = 0u64;
        let mut truncated = false;

        // Frequency-first accumulators (initialized on first sweep)
        let mut band_count = 0usize;
        let mut band_active_sweeps = [0usize; DEFAULT_FREQ_BANDS];
        let mut band_complete_sweeps = [0usize; DEFAULT_FREQ_BANDS];
        let mut band_missing = [0usize; DEFAULT_FREQ_BANDS];
        let mut band_clipped = [0usize; DEFAULT_FREQ_BANDS];
        let mut band_first_active: [Option<u64>; DEFAULT_FREQ_BANDS] = [None; DEFAULT_FREQ_BANDS];
        let mut band_last_active: [Option<u64>; DEFAULT_FREQ_BANDS] = [None; DEFAULT_FREQ_BANDS];
        let mut band_peak: [Option<BandPeak>; DEFAULT_FREQ_BANDS] = [None; DEFAULT_FREQ_BANDS];
        let mut band_bounds: [(u64, u64, usize, usize); DEFAULT_FREQ_BANDS] =
            [(0, 0, 0, 0); DEFAULT_FREQ_BANDS];
        let mut visible_gaps = 0usize;

        for (raw_idx, entry) in timeline.entries().iter().enumerate() {
            if raw_idx >= MAX_NAV_ENTRIES {
                truncated = true;
                break;
            }
            match entry {
                TimelineEntry::Gap(gap) => {
                    let g_start = gap.start().as_ns() / 1_000_000;
                    if let Some(limit) = until_ms
                        && g_start > limit
                    {
                        break;
                    }
                    let g_end_raw = gap.end().as_ns() / 1_000_000;
                    let g_end = until_ms.map_or(g_end_raw, |limit| g_end_raw.min(limit));
                    start_ms = start_ms.min(g_start);
                    end_ms = end_ms.max(g_end);
                    visible_gaps += 1;
                    let row_index = rows.len();
                    rows.push(NavRow {
                        row_index,
                        ms: g_start,
                        gap_until_ms: Some(g_end),
                        gap_reason: Some(gap.reason()),
                        kind: IntervalKind::Gap,
                        above_count: 0,
                        valid_count: 0,
                        missing_count: 0,
                        clipped_count: 0,
                        peak: None,
                        active_low_hz: None,
                        active_high_hz: None,
                    });
                }
                TimelineEntry::Sweep(sweep) => {
                    let ms = sweep.timestamp().monotonic.as_ns() / 1_000_000;
                    if let Some(limit) = until_ms
                        && ms > limit
                    {
                        break;
                    }
                    let bins = sweep.bins();
                    if bins.is_empty() || bins.len() > MAX_NAV_BINS {
                        truncated = true;
                        break;
                    }
                    if bin_count == 0 {
                        bin_count = bins.len();
                        low_hz = sweep.range().low().as_hz();
                        high_hz = sweep.range().high().as_hz();
                        let step = sweep.bin_width().as_hz();
                        band_count = DEFAULT_FREQ_BANDS.min(bin_count).max(1);
                        for (bi, slot) in band_bounds.iter_mut().enumerate().take(band_count) {
                            let b0 = (bi * bin_count) / band_count;
                            let b1 = (((bi + 1) * bin_count) / band_count)
                                .max(b0 + 1)
                                .min(bin_count);
                            let blo = low_hz.saturating_add((b0 as u64) * step);
                            let bhi = low_hz.saturating_add((b1 as u64) * step);
                            *slot = (blo, bhi, b0 + 1, b1);
                        }
                    }
                    start_ms = start_ms.min(ms);
                    end_ms = end_ms.max(ms);
                    sweep_count += 1;

                    let step = sweep.bin_width().as_hz();
                    let s_low = sweep.range().low().as_hz();
                    let row_index = rows.len();

                    let mut above = 0usize;
                    let mut missing = 0usize;
                    let mut clipped = 0usize;
                    let mut peak: Option<(usize, u64, f32)> = None;
                    let mut active_lo: Option<u64> = None;
                    let mut active_hi: Option<u64> = None;

                    // Track per-band activity on this sweep
                    let mut band_had_active = [false; DEFAULT_FREQ_BANDS];
                    let mut band_had_incomplete = [false; DEFAULT_FREQ_BANDS];

                    for (i, cell) in bins.iter().enumerate() {
                        let bi = ((i * band_count) / bins.len()).min(band_count - 1);
                        let bin_lo = s_low.saturating_add((i as u64) * step);
                        let bin_hi = bin_lo.saturating_add(step);
                        match *cell {
                            BinSample::Missing => {
                                missing += 1;
                                band_missing[bi] += 1;
                                band_had_incomplete[bi] = true;
                            }
                            BinSample::Clipped(_) => {
                                clipped += 1;
                                band_clipped[bi] += 1;
                                band_had_incomplete[bi] = true;
                            }
                            BinSample::Value(v) => {
                                if v >= threshold_db {
                                    above += 1;
                                    band_had_active[bi] = true;
                                    active_lo =
                                        Some(active_lo.map_or(bin_lo, |prev| prev.min(bin_lo)));
                                    active_hi =
                                        Some(active_hi.map_or(bin_hi, |prev| prev.max(bin_hi)));
                                }
                                let center = bin_lo.saturating_add(step / 2);
                                if peak.is_none_or(|(_, _, best)| v > best) {
                                    peak = Some((i + 1, center, v));
                                }
                                if band_peak[bi].is_none_or(|(_, _, _, _, best)| v > best) {
                                    band_peak[bi] = Some((row_index, ms, i + 1, center, v));
                                }
                            }
                        }
                    }

                    for bi in 0..band_count {
                        if !band_had_incomplete[bi] {
                            band_complete_sweeps[bi] += 1;
                        }
                        if band_had_active[bi] {
                            band_active_sweeps[bi] += 1;
                            if band_first_active[bi].is_none() {
                                band_first_active[bi] = Some(ms);
                            }
                            band_last_active[bi] = Some(ms);
                        }
                    }

                    total_missing += missing;
                    total_clipped += clipped;
                    let valid = bins.len().saturating_sub(missing + clipped);
                    let kind = if missing > 0 || clipped > 0 || valid == 0 {
                        IntervalKind::Incomplete
                    } else {
                        let share = 100.0 * (above as f64) / (valid as f64);
                        let peak_db = peak.map_or(f32::NEG_INFINITY, |(_, _, db)| db);
                        if share >= 30.0 || (share >= 5.0 && peak_db >= high_peak_db) {
                            IntervalKind::HighActivity
                        } else if share >= 5.0 {
                            IntervalKind::Active
                        } else {
                            IntervalKind::Quiet
                        }
                    };

                    rows.push(NavRow {
                        row_index,
                        ms,
                        gap_until_ms: None,
                        gap_reason: None,
                        kind,
                        above_count: above,
                        valid_count: valid,
                        missing_count: missing,
                        clipped_count: clipped,
                        peak,
                        active_low_hz: active_lo,
                        active_high_hz: active_hi,
                    });
                }
            }
        }

        if start_ms == u64::MAX {
            start_ms = 0;
        }

        // Group contiguous rows of the same IntervalKind into bounded ChangeIntervals.
        // Gaps are never merged across sweeps or into Quiet intervals.
        let mut intervals: Vec<ChangeInterval> = Vec::new();
        let mut i = 0usize;
        while i < rows.len() {
            if intervals.len() >= MAX_NAV_INTERVALS {
                truncated = true;
                break;
            }
            let first = &rows[i];
            let kind = first.kind;
            let mut j = i;
            if kind != IntervalKind::Gap {
                while j + 1 < rows.len() && rows[j + 1].kind == kind {
                    j += 1;
                }
            }

            let slice = &rows[i..=j];
            let iv_start = slice[0].ms;
            let iv_end = if kind == IntervalKind::Gap {
                slice[0].gap_until_ms.unwrap_or(iv_start)
            } else {
                slice[slice.len() - 1].ms
            };

            let mut sum_share = 0.0_f64;
            let mut share_n = 0usize;
            let mut iv_peak: Option<(usize, u64, f32)> = None;
            let mut focus_row_index = slice[0].row_index;
            let mut span_lo: Option<u64> = None;
            let mut span_hi: Option<u64> = None;
            let mut iv_missing = 0usize;
            let mut iv_clipped = 0usize;

            for r in slice {
                iv_missing += r.missing_count;
                iv_clipped += r.clipped_count;
                if let Some(sh) = r.active_share_pct() {
                    sum_share += sh;
                    share_n += 1;
                }
                if let (Some(lo), Some(hi)) = (r.active_low_hz, r.active_high_hz) {
                    span_lo = Some(span_lo.map_or(lo, |p| p.min(lo)));
                    span_hi = Some(span_hi.map_or(hi, |p| p.max(hi)));
                }
                if let Some((b, hz, db)) = r.peak
                    && iv_peak.is_none_or(|(_, _, best)| db > best)
                {
                    iv_peak = Some((b, hz, db));
                    focus_row_index = r.row_index;
                }
            }

            let mean_share = (share_n > 0).then(|| sum_share / (share_n as f64));
            let active_freq_span_hz = span_lo.zip(span_hi);
            let sw_count = if kind == IntervalKind::Gap {
                0
            } else {
                slice.len()
            };
            let idx = intervals.len();
            let label = format_interval_label(
                kind, iv_start, iv_end, mean_share, iv_peak, unit, iv_missing, iv_clipped,
            );
            intervals.push(ChangeInterval {
                index: idx,
                kind,
                start_ms: iv_start,
                end_ms: iv_end,
                first_row_index: slice[0].row_index,
                last_row_index: slice[slice.len() - 1].row_index,
                focus_row_index,
                sweep_count: sw_count,
                mean_active_share_pct: mean_share,
                peak: iv_peak,
                active_freq_span_hz,
                missing_bins: iv_missing,
                clipped_bins: iv_clipped,
                gap_reason: slice[0].gap_reason,
                label,
            });
            i = j + 1;
        }

        // Build Level 2 frequency-first sub-band summaries.
        let mut bands = Vec::with_capacity(band_count);
        for bi in 0..band_count {
            let (blo, bhi, first_bin, last_bin) = band_bounds[bi];
            let peak = band_peak[bi];
            let label = match peak {
                Some((_, p_ms, p_bin, p_hz, p_db)) => format!(
                    "{:.1} to {:.1} MHz: {} of {} sweeps active, peak {:.1} {} at {:.1} s (bin {}, {:.3} MHz), {} gaps",
                    (blo as f64) / 1e6,
                    (bhi as f64) / 1e6,
                    band_active_sweeps[bi],
                    band_complete_sweeps[bi],
                    p_db,
                    unit.display_label(),
                    (p_ms as f64) / 1000.0,
                    p_bin,
                    (p_hz as f64) / 1e6,
                    visible_gaps,
                ),
                None => format!(
                    "{:.1} to {:.1} MHz: no complete cells ({} missing, {} clipped, {} gaps)",
                    (blo as f64) / 1e6,
                    (bhi as f64) / 1e6,
                    band_missing[bi],
                    band_clipped[bi],
                    visible_gaps,
                ),
            };
            bands.push(FreqBandSummary {
                index: bi,
                low_hz: blo,
                high_hz: bhi,
                first_bin,
                last_bin,
                active_sweeps: band_active_sweeps[bi],
                complete_sweeps: band_complete_sweeps[bi],
                gap_count: visible_gaps,
                missing_bins: band_missing[bi],
                clipped_bins: band_clipped[bi],
                peak,
                first_active_ms: band_first_active[bi],
                last_active_ms: band_last_active[bi],
                label,
            });
        }

        let active_interval_count = intervals
            .iter()
            .filter(|iv| matches!(iv.kind, IntervalKind::Active | IntervalKind::HighActivity))
            .count();
        let quiet_interval_count = intervals
            .iter()
            .filter(|iv| iv.kind == IntervalKind::Quiet)
            .count();
        let gap_interval_count = intervals
            .iter()
            .filter(|iv| iv.kind == IntervalKind::Gap)
            .count();
        let incomplete_interval_count = intervals
            .iter()
            .filter(|iv| iv.kind == IntervalKind::Incomplete)
            .count();

        let overview = ChangeOverview {
            source,
            unit,
            calibration,
            threshold_db,
            start_ms,
            end_ms,
            low_hz,
            high_hz,
            bin_count,
            entry_count: rows.len(),
            sweep_count,
            active_interval_count,
            quiet_interval_count,
            gap_interval_count,
            incomplete_interval_count,
            missing_bin_count: total_missing,
            clipped_bin_count: total_clipped,
            truncated,
        };

        Self {
            overview,
            rows,
            intervals,
            bands,
        }
    }

    /// Find the interval index containing or immediately preceding `ms`.
    #[must_use]
    pub fn interval_at_ms(&self, ms: u64) -> Option<usize> {
        if self.intervals.is_empty() {
            return None;
        }
        if let Some(iv) = self
            .intervals
            .iter()
            .find(|iv| ms >= iv.start_ms && ms <= iv.end_ms)
        {
            return Some(iv.index);
        }
        self.intervals
            .iter()
            .rfind(|iv| iv.start_ms <= ms)
            .map(|iv| iv.index)
            .or(Some(0))
    }

    /// Format a short on-demand comparison of interval `index` against the intervals on either side.
    ///
    /// Preserves source, unit, calibration, and missing coverage. Never compares power across
    /// an explicit gap or incomplete interval, and never describes a gap as silence.
    #[must_use]
    pub fn compare_interval(&self, index: usize) -> Option<String> {
        let cur = self.intervals.get(index)?;
        let unit = self.overview.unit.display_label();
        let thr = self.overview.threshold_db;
        let cur_desc = match cur.kind {
            IntervalKind::Gap => format!(
                "{} ({:.1} to {:.1} s, {:.1} s duration): no sweeps recorded, power is unknown across the band.",
                cur.kind.as_label(),
                (cur.start_ms as f64) / 1000.0,
                (cur.end_ms as f64) / 1000.0,
                ((cur.end_ms.saturating_sub(cur.start_ms)) as f64) / 1000.0,
            ),
            IntervalKind::Incomplete => format!(
                "{} ({:.1} to {:.1} s, {} sweeps): {} missing, {} clipped bins.",
                cur.kind.as_label(),
                (cur.start_ms as f64) / 1000.0,
                (cur.end_ms as f64) / 1000.0,
                cur.sweep_count,
                cur.missing_bins,
                cur.clipped_bins,
            ),
            IntervalKind::Quiet | IntervalKind::Active | IntervalKind::HighActivity => {
                let share = cur.mean_active_share_pct.unwrap_or(0.0);
                let peak_str = cur.peak.map_or_else(
                    || "no complete peak".to_owned(),
                    |(b, hz, db)| {
                        format!(
                            "peak {db:.1} {unit} at {:.3} MHz (bin {b})",
                            (hz as f64) / 1e6
                        )
                    },
                );
                format!(
                    "{} ({:.1} to {:.1} s, {} sweeps): mean {share:.1}% bins >= {thr:.0} {unit}, {peak_str}.",
                    cur.kind.as_label(),
                    (cur.start_ms as f64) / 1000.0,
                    (cur.end_ms as f64) / 1000.0,
                    cur.sweep_count,
                )
            }
        };

        let describe_neighbor = |dir: &str, nb_opt: Option<&ChangeInterval>| -> String {
            let Some(nb) = nb_opt else {
                return format!("{dir}: boundary of visible window.");
            };
            if cur.kind.has_coverage_break() || nb.kind.has_coverage_break() {
                return format!(
                    "{dir}: {} ({:.1} to {:.1} s). No power comparison across missing or incomplete coverage.",
                    nb.kind.as_label(),
                    (nb.start_ms as f64) / 1000.0,
                    (nb.end_ms as f64) / 1000.0,
                );
            }
            let nb_share = nb.mean_active_share_pct.unwrap_or(0.0);
            let cur_share = cur.mean_active_share_pct.unwrap_or(0.0);
            let d_share = cur_share - nb_share;
            let peak_cmp = match (cur.peak, nb.peak) {
                (Some((_, _, c_db)), Some((_, _, n_db))) => {
                    format!(
                        ", peak {n_db:.1} vs {c_db:.1} {unit} ({:+.1} dB)",
                        c_db - n_db
                    )
                }
                _ => String::new(),
            };
            format!(
                "{dir}: {} ({:.1} to {:.1} s), mean {nb_share:.1}% vs {cur_share:.1}% ({d_share:+.1} pp){peak_cmp}.",
                nb.kind.as_label(),
                (nb.start_ms as f64) / 1000.0,
                (nb.end_ms as f64) / 1000.0,
            )
        };

        let prev = index.checked_sub(1).and_then(|p| self.intervals.get(p));
        let next = self.intervals.get(index + 1);
        Some(format!(
            "[{} | {}] {} {} {}",
            self.overview.source.badge(),
            unit,
            cur_desc,
            describe_neighbor("Before", prev),
            describe_neighbor("After", next),
        ))
    }

    /// Inspect an exact `(row_index, bin)` cell directly from `timeline` (`bin == 0` selects the sweep's peak).
    #[must_use]
    pub fn inspect_cell(
        &self,
        timeline: &SpectrumTimeline,
        row_index: usize,
        bin: usize,
    ) -> Option<CellInspection> {
        let row = self.rows.get(row_index)?;
        let source = self.overview.source;
        let calibration = self.overview.calibration.clone();
        let unit = self.overview.unit;

        if let Some(gap_until) = row.gap_until_ms {
            let reason = row.gap_reason.map_or("GAP", GapReason::as_label);
            let text = format!(
                "[{} | {}] Explicit gap from {:.1} to {:.1} s ({reason}). No sweeps recorded; power is unknown across the band.",
                source.badge(),
                unit.display_label(),
                (row.ms as f64) / 1000.0,
                (gap_until as f64) / 1000.0,
            );
            return Some(CellInspection {
                row_index,
                ms: row.ms,
                gap_until_ms: Some(gap_until),
                bin: None,
                low_hz: None,
                high_hz: None,
                center_hz: None,
                sample: None,
                source,
                unit,
                calibration,
                text,
            });
        }

        // Locate the exact matching SweepRow by monotonic timestamp.
        let sweep = timeline.entries().iter().find_map(|e| match e {
            TimelineEntry::Sweep(s) if s.timestamp().monotonic.as_ns() / 1_000_000 == row.ms => {
                Some(s)
            }
            _ => None,
        })?;
        let bins = sweep.bins();
        let chosen_1based = if bin == 0 {
            row.peak.map(|(b, _, _)| b)
        } else if bin <= bins.len() {
            Some(bin)
        } else {
            None
        };

        let Some(b1) = chosen_1based else {
            return Some(CellInspection {
                row_index,
                ms: row.ms,
                gap_until_ms: None,
                bin: None,
                low_hz: None,
                high_hz: None,
                center_hz: None,
                sample: None,
                source,
                unit,
                calibration,
                text: format!(
                    "[{} | {}] {:.1} s: no complete cell selected ({} missing, {} clipped).",
                    source.badge(),
                    unit.display_label(),
                    (row.ms as f64) / 1000.0,
                    row.missing_count,
                    row.clipped_count,
                ),
            });
        };

        let sample = *bins.get(b1 - 1)?;
        let step = sweep.bin_width().as_hz();
        let lo = sweep
            .range()
            .low()
            .as_hz()
            .saturating_add(((b1 - 1) as u64) * step);
        let hi = lo.saturating_add(step);
        let (center_hz, val_text) = match sample {
            BinSample::Value(db) => (
                Some(lo.saturating_add(step / 2)),
                format!("{db:.2} {}", unit.display_label()),
            ),
            BinSample::Clipped(db) => (None, format!("clipped ({db:.2} {})", unit.display_label())),
            BinSample::Missing => (None, "missing (no measurement)".to_owned()),
        };
        let text = format!(
            "[{} | {}] {:.1} s, bin {b1} ({:.3} to {:.3} MHz): {val_text}. Sweep: {} of {} valid bins >= {:.0} dB ({} missing, {} clipped).",
            source.badge(),
            unit.display_label(),
            (row.ms as f64) / 1000.0,
            (lo as f64) / 1e6,
            (hi as f64) / 1e6,
            row.above_count,
            row.valid_count,
            self.overview.threshold_db,
            row.missing_count,
            row.clipped_count,
        );

        Some(CellInspection {
            row_index,
            ms: row.ms,
            gap_until_ms: None,
            bin: Some(b1),
            low_hz: Some(lo),
            high_hz: Some(hi),
            center_hz,
            sample: Some(sample),
            source,
            unit,
            calibration,
            text,
        })
    }

    /// Serialize this bounded change timeline into compact, dependency-free JSON for `seefi-web`.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(4096);
        let ov = &self.overview;
        out.push_str("{\"overview\":{");
        push_kv_str(&mut out, "source", ov.source.badge(), true);
        push_kv_str(&mut out, "unit", ov.unit.display_label(), false);
        push_kv_str(
            &mut out,
            "calibration",
            match &ov.calibration {
                CalibrationState::Uncalibrated => "uncalibrated",
                CalibrationState::Calibrated { .. } => "calibrated",
            },
            false,
        );
        push_kv_str(&mut out, "summary", &ov.format_summary(), false);
        push_kv_u64(&mut out, "start_ms", ov.start_ms);
        push_kv_u64(&mut out, "end_ms", ov.end_ms);
        push_kv_u64(&mut out, "low_hz", ov.low_hz);
        push_kv_u64(&mut out, "high_hz", ov.high_hz);
        push_kv_u64(&mut out, "bin_count", ov.bin_count as u64);
        push_kv_u64(&mut out, "sweep_count", ov.sweep_count as u64);
        push_kv_u64(
            &mut out,
            "active_intervals",
            ov.active_interval_count as u64,
        );
        push_kv_u64(&mut out, "quiet_intervals", ov.quiet_interval_count as u64);
        push_kv_u64(&mut out, "gap_intervals", ov.gap_interval_count as u64);
        push_kv_u64(
            &mut out,
            "incomplete_intervals",
            ov.incomplete_interval_count as u64,
        );
        push_kv_u64(&mut out, "missing_bins", ov.missing_bin_count as u64);
        push_kv_u64(&mut out, "clipped_bins", ov.clipped_bin_count as u64);
        out.push_str("},\"intervals\":[");

        for (idx, iv) in self.intervals.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push('{');
            push_kv_u64_first(&mut out, "index", iv.index as u64);
            push_kv_str(&mut out, "kind", iv.kind.as_slug(), false);
            push_kv_u64(&mut out, "start_ms", iv.start_ms);
            push_kv_u64(&mut out, "end_ms", iv.end_ms);
            push_kv_u64(&mut out, "row_index", iv.focus_row_index as u64);
            push_kv_u64(&mut out, "first_row", iv.first_row_index as u64);
            push_kv_u64(&mut out, "last_row", iv.last_row_index as u64);
            push_kv_u64(&mut out, "sweeps", iv.sweep_count as u64);
            push_kv_u64(&mut out, "is_gap", u64::from(iv.kind == IntervalKind::Gap));
            push_kv_u64(
                &mut out,
                "peak_bin",
                iv.peak.map_or(0, |(b, _, _)| b as u64),
            );
            push_kv_u64(&mut out, "peak_hz", iv.peak.map_or(0, |(_, hz, _)| hz));
            push_kv_str(&mut out, "label", &iv.label, false);
            out.push('}');
        }

        out.push_str("],\"bands\":[");
        for (idx, b) in self.bands.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push('{');
            push_kv_u64_first(&mut out, "index", b.index as u64);
            push_kv_u64(&mut out, "low_hz", b.low_hz);
            push_kv_u64(&mut out, "high_hz", b.high_hz);
            push_kv_u64(&mut out, "active_sweeps", b.active_sweeps as u64);
            push_kv_u64(&mut out, "complete_sweeps", b.complete_sweeps as u64);
            push_kv_u64(&mut out, "gap_count", b.gap_count as u64);
            push_kv_u64(
                &mut out,
                "peak_row",
                b.peak.map_or(0, |(r, _, _, _, _)| r as u64),
            );
            push_kv_u64(&mut out, "peak_ms", b.peak.map_or(0, |(_, ms, _, _, _)| ms));
            push_kv_u64(
                &mut out,
                "peak_bin",
                b.peak.map_or(0, |(_, _, bin, _, _)| bin as u64),
            );
            push_kv_u64(&mut out, "has_peak", u64::from(b.peak.is_some()));
            push_kv_str(&mut out, "label", &b.label, false);
            out.push('}');
        }

        out.push_str("]}");
        out
    }
}

#[allow(clippy::too_many_arguments)]
fn format_interval_label(
    kind: IntervalKind,
    start_ms: u64,
    end_ms: u64,
    mean_share: Option<f64>,
    peak: Option<(usize, u64, f32)>,
    unit: PowerUnit,
    missing: usize,
    clipped: usize,
) -> String {
    let s0 = (start_ms as f64) / 1000.0;
    let s1 = (end_ms as f64) / 1000.0;
    match kind {
        IntervalKind::Gap => {
            format!("{s0:.1} to {s1:.1} s: Explicit gap (no sweeps, power unknown)")
        }
        IntervalKind::Incomplete => format!(
            "{s0:.1} to {s1:.1} s: Incomplete coverage ({missing} missing, {clipped} clipped)"
        ),
        IntervalKind::Quiet | IntervalKind::Active | IntervalKind::HighActivity => {
            let share = mean_share.unwrap_or(0.0);
            let peak_part = peak.map_or_else(String::new, |(b, hz, db)| {
                format!(
                    ", peak {db:.1} {} at {:.2} MHz (bin {b})",
                    unit.display_label(),
                    (hz as f64) / 1e6
                )
            });
            format!(
                "{s0:.1} to {s1:.1} s: {} ({share:.1}% active{peak_part})",
                kind.as_label()
            )
        }
    }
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::{ChangeTimeline, DEFAULT_ACTIVITY_THRESHOLD_DB, IntervalKind};
    use crate::case_file::Case;
    use crate::provenance::SourceKind;
    use crate::spectrum::{AcquisitionGap, BinSample, GapReason, SpectrumTimeline, SweepRow};
    use crate::units::{
        CalibrationState, FrequencyRange, Hz, MonotonicNs, TimestampPair, TimestampProvenance,
    };

    #[test]
    fn two_burst_quiet_gap_replay_preserves_boundaries_and_never_reports_gap_as_silence() {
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

        let nav = ChangeTimeline::from_timeline(&tl, None, DEFAULT_ACTIVITY_THRESHOLD_DB);
        assert_eq!(nav.intervals.len(), 7);
        assert_eq!(nav.intervals[0].kind, IntervalKind::Quiet);
        assert_eq!(
            (nav.intervals[0].start_ms, nav.intervals[0].end_ms),
            (0, 24_500)
        );
        assert_eq!(nav.intervals[1].kind, IntervalKind::Active);
        assert_eq!(
            (nav.intervals[1].start_ms, nav.intervals[1].end_ms),
            (25_000, 34_500)
        );
        assert_eq!(nav.intervals[2].kind, IntervalKind::Quiet);
        assert_eq!(
            (nav.intervals[2].start_ms, nav.intervals[2].end_ms),
            (35_000, 69_500)
        );
        assert_eq!(nav.intervals[3].kind, IntervalKind::Gap);
        assert_eq!(
            (nav.intervals[3].start_ms, nav.intervals[3].end_ms),
            (70_000, 82_000)
        );
        assert!(nav.intervals[3].peak.is_none());
        assert!(nav.intervals[3].mean_active_share_pct.is_none());
        assert_eq!(nav.intervals[4].kind, IntervalKind::Quiet);
        assert_eq!(
            (nav.intervals[4].start_ms, nav.intervals[4].end_ms),
            (82_000, 94_500)
        );
        assert_eq!(nav.intervals[5].kind, IntervalKind::HighActivity);
        assert_eq!(
            (nav.intervals[5].start_ms, nav.intervals[5].end_ms),
            (95_000, 107_500)
        );
        assert_eq!(nav.intervals[6].kind, IntervalKind::Quiet);
        assert_eq!(
            (nav.intervals[6].start_ms, nav.intervals[6].end_ms),
            (108_000, 120_000)
        );

        // Neighbor comparison around the gap never reports the gap as silence.
        let gap_cmp = nav.compare_interval(3).unwrap();
        assert!(gap_cmp.contains("power is unknown"));
        assert!(gap_cmp.contains("No power comparison across missing"));
        assert!(gap_cmp.contains("SYNTHETIC"));
        assert!(gap_cmp.contains("dBFS (uncal)"));
        assert!(!gap_cmp.to_ascii_lowercase().contains("silence"));

        // Exact cell inspection on the gap returns no bin and unknown power.
        let gap_cell = nav
            .inspect_cell(&tl, nav.intervals[3].focus_row_index, 0)
            .unwrap();
        assert!(gap_cell.bin.is_none());
        assert!(gap_cell.sample.is_none());
        assert!(gap_cell.text.contains("power is unknown"));

        // JSON output parses structurally and contains both time intervals and frequency bands.
        let json = nav.to_json();
        assert!(json.contains("\"intervals\":["));
        assert!(json.contains("\"bands\":["));
        assert!(json.contains("\"gap_intervals\":1"));
    }

    #[test]
    fn movie_night_timeline_never_leaks_future_scenes_or_device_names() {
        let (_, tl) = Case::open().unwrap();
        let before =
            ChangeTimeline::from_timeline(&tl, Some(84_000), DEFAULT_ACTIVITY_THRESHOLD_DB);
        assert_eq!(before.overview.gap_interval_count, 0);
        assert!(before.overview.end_ms <= 84_000);

        let full = ChangeTimeline::from_timeline(&tl, None, DEFAULT_ACTIVITY_THRESHOLD_DB);
        assert_eq!(full.overview.gap_interval_count, 1);
        assert!(
            full.intervals
                .iter()
                .any(|iv| iv.kind == IntervalKind::HighActivity
                    && iv.start_ms == 92_000
                    && iv.end_ms == 129_500)
        );
        assert!(full.intervals.iter().any(|iv| iv.kind == IntervalKind::Gap
            && iv.start_ms == 130_000
            && iv.end_ms == 144_000));

        // Verify zero device/person/cause leaks across every text field.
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
            "dBm",
        ];
        let mut all_text = full.overview.format_summary();
        for iv in &full.intervals {
            all_text.push(' ');
            all_text.push_str(&iv.label);
            if let Some(cmp) = full.compare_interval(iv.index) {
                all_text.push(' ');
                all_text.push_str(&cmp);
            }
        }
        for b in &full.bands {
            all_text.push(' ');
            all_text.push_str(&b.label);
        }
        let lower = all_text.to_ascii_lowercase();
        for word in forbidden {
            assert!(
                !lower.contains(&word.to_ascii_lowercase()),
                "change timeline leaked forbidden term '{word}'"
            );
        }
    }
}
