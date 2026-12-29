//! Peak-preserving waterfall margin summary and duration-honest cell inspection (#47).
//!
//! When a long spectrum replay is compressed vertically into fewer display pixel rows than
//! recorded sweeps, nearest-sweep row selection can skip isolated single-sweep flashes.
//! Painting the peak into the waterfall plot fills an entire pixel row and can exaggerate
//! a 10 ms flash into a 200+ ms block.
//!
//! This module computes a bounded, single-pass summary (`FlashMarginSummary`) aligned to the
//! exact waterfall row geometry of `render.rs`:
//! - Retains up to `MAX_EVENTS_PER_ROW` distinct measured events per display row with exact
//!   monotonic start/end timestamps, contiguous sweep count, half-open frequency bin `[low, high)`,
//!   and explicit row-span duration comparison so a 1-sweep flash is never misread as lasting
//!   an entire pixel row.
//! - Tracks exact per-row counts of `BinSample::Value` (measured), `BinSample::Missing`, and
//!   `BinSample::Clipped` cells.
//! - Never attributes a peak to a `Missing` or `Clipped` cell, never bridges a burst across an
//!   `AcquisitionGap` or cadence break, and never leaks sweeps past `freeze_at_ms` / `playhead_ms`.
//! - Renders optional 6-pixel ticks strictly in the dedicated right-margin gutter
//!   (`plot_x + plot_w + 3 .. plot_x + plot_w + 9`), leaving every waterfall plot pixel, gap band,
//!   and 1D trace pixel untouched.

use crate::error::CoreError;
use crate::palette::{PaletteKind, PaletteLut, Rgb8, tokens};
use crate::provenance::SourceKind;
use crate::render::{FrameBuffer, RenderConfig, plot_x_bounds, waterfall_y_bounds};
use crate::spectrum::{AcquisitionGap, BinSample, SpectrumTimeline, SweepRow, TimelineEntry};
use crate::units::{CalibrationState, FrequencyRange, Hz, PowerUnit};

/// Maximum distinct measured events retained per display row (ordered by peak power, then time, then frequency).
pub const MAX_EVENTS_PER_ROW: usize = 8;

/// Horizontal offset in pixels from the right edge of the waterfall plot (`plot_x + plot_w`) to the flash margin gutter.
pub const FLASH_MARGIN_OFFSET_PX: i32 = 3;

/// Width in pixels of each right-margin flash tick (occupies `plot_x + plot_w + 3 .. + 9`, clear of the colorbar caret).
pub const FLASH_MARGIN_WIDTH_PX: i32 = 6;

/// Honest duration classification relative to one compressed waterfall display row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlashDurationClass {
    /// Isolated single-sweep flash (`sweep_count == 1`).
    SingleSweepFlash,
    /// Multi-sweep contiguous burst shorter than one display pixel row.
    ShortBurst,
    /// Contiguous run lasting at least one full display pixel row.
    SustainedRun,
}

impl FlashDurationClass {
    /// Plain-language neutral label describing duration without inferring a transmitter or cause.
    #[must_use]
    pub const fn as_label(self) -> &'static str {
        match self {
            Self::SingleSweepFlash => "single-sweep flash",
            Self::ShortBurst => "short burst",
            Self::SustainedRun => "sustained run",
        }
    }
}

/// One measured above-threshold contiguous event anchored to its exact source sweep and frequency bin.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlashEvent {
    /// Peak finite measured level in the timeline's declared power unit.
    pub peak_db: f32,
    /// Exact monotonic timestamp (ns) of the sweep where `peak_db` occurred.
    pub peak_ts_ns: u64,
    /// Exact monotonic timestamp (ns) of the first contiguous sweep in this event.
    pub start_ns: u64,
    /// Exact monotonic timestamp (ns) of the last contiguous sweep in this event.
    pub end_ns: u64,
    /// Number of contiguous measured sweeps in this event (never bridged across gaps).
    pub sweep_count: usize,
    /// Estimated contiguous event duration in nanoseconds (`sweep_count * cadence_ns`).
    pub estimated_duration_ns: u64,
    /// Time span represented by one vertical display pixel row in nanoseconds.
    pub row_span_ns: u64,
    /// Source 0-based bin index inside `SweepRow::bins()`.
    pub bin_index: usize,
    /// Exact lower frequency edge of the source bin in Hz (inclusive).
    pub bin_low_hz: u64,
    /// Exact upper frequency edge of the source bin in Hz (exclusive).
    pub bin_high_hz: u64,
    /// True when this event touches an acquisition gap or shares a display row with a gap.
    pub adjacent_gap: bool,
    /// Honest duration class comparing contiguous event duration against one display pixel row.
    pub duration_class: FlashDurationClass,
}

impl FlashEvent {
    /// Fraction of one display pixel row actually occupied by this contiguous event (`0.0..=1.0`).
    #[must_use]
    pub fn row_duty_fraction(&self) -> f32 {
        let denom = self.row_span_ns.max(1) as f64;
        ((self.estimated_duration_ns as f64) / denom).clamp(0.0, 1.0) as f32
    }

    /// Format a plain-language, aperture-honest inspection readout for this event.
    ///
    /// States the exact timestamp, half-open bin frequency bounds, peak level with declared
    /// power unit and calibration state, contiguous sweep count vs display-row duration, and
    /// explicit gap adjacency when present.
    #[must_use]
    pub fn format_inspection_readout(
        &self,
        unit: PowerUnit,
        calibration: &CalibrationState,
    ) -> String {
        let dur_ms = (self.estimated_duration_ns as f64) / 1_000_000.0;
        let row_ms = (self.row_span_ns as f64) / 1_000_000.0;
        let start_s = (self.start_ns as f64) / 1_000_000_000.0;
        let end_s = (self.end_ns as f64) / 1_000_000_000.0;
        let lo_mhz = (self.bin_low_hz as f64) / 1_000_000.0;
        let hi_mhz = (self.bin_high_hz as f64) / 1_000_000.0;
        let sweep_word = if self.sweep_count == 1 {
            "sweep"
        } else {
            "sweeps"
        };
        let time_part = if self.start_ns == self.end_ns {
            format!("t={start_s:.3} s")
        } else {
            format!("t={start_s:.3}..{end_s:.3} s")
        };
        let span_part = if self.duration_class == FlashDurationClass::SustainedRun {
            format!("spanning >=1 row of {row_ms:.1} ms")
        } else {
            format!("within {row_ms:.1} ms row")
        };
        let cal_note = match calibration {
            CalibrationState::Uncalibrated => "uncalibrated".to_owned(),
            CalibrationState::Calibrated { id, .. } => format!("calibrated [{}]", id.as_str()),
        };
        let gap_note = if self.adjacent_gap {
            "; adjacent to acquisition gap (no samples in gap)"
        } else {
            ""
        };
        format!(
            "{} ({} {}, ~{dur_ms:.1} ms {span_part}) at {time_part}, [{lo_mhz:.3}, {hi_mhz:.3}) MHz (bin {}), peak {:.1} {} ({cal_note}){gap_note}",
            self.duration_class.as_label(),
            self.sweep_count,
            sweep_word,
            self.bin_index,
            self.peak_db,
            unit.display_label(),
        )
    }
}

/// Summary of all sweeps, gaps, cell states, and retained above-threshold events mapped to one display row.
#[derive(Debug, Clone, PartialEq)]
pub struct MarginRowSummary {
    /// Display row index (`0` = newest top row, `row_count - 1` = oldest bottom row).
    pub row_index: usize,
    /// Older monotonic time edge of this display row in nanoseconds.
    pub row_start_ns: u64,
    /// Newer monotonic time edge of this display row in nanoseconds.
    pub row_end_ns: u64,
    /// Exact count of finite measured `BinSample::Value` cells mapped into this row.
    pub measured_cells: usize,
    /// Exact count of `BinSample::Missing` cells mapped into this row.
    pub missing_cells: usize,
    /// Exact count of `BinSample::Clipped` cells mapped into this row.
    pub clipped_cells: usize,
    /// True when an explicit `AcquisitionGap` overlaps this display row.
    pub has_gap: bool,
    /// Retained measured events starting in this row (bounded to `MAX_EVENTS_PER_ROW`).
    pub events: Vec<FlashEvent>,
    /// Number of additional measured events in this row omitted after `MAX_EVENTS_PER_ROW`.
    pub truncated_events: usize,
}

impl MarginRowSummary {
    /// True when at least one measured event is anchored to this row.
    #[must_use]
    pub fn has_events(&self) -> bool {
        !self.events.is_empty()
    }

    /// Strongest retained measured event in this row, if any.
    #[must_use]
    pub fn primary_event(&self) -> Option<&FlashEvent> {
        self.events.first()
    }
}

/// Complete waterfall margin summary for one rendered time window.
#[derive(Debug, Clone, PartialEq)]
pub struct FlashMarginSummary {
    /// Source provenance of the summarized timeline.
    pub source: SourceKind,
    /// Calibration state and declared power unit of the timeline.
    pub calibration: CalibrationState,
    /// Finite measured threshold in the timeline's declared power unit.
    pub threshold_db: f32,
    /// Number of vertical display pixel rows (`wf_h`).
    pub row_count: usize,
    /// Oldest visible monotonic timestamp in nanoseconds.
    pub t_start_ns: u64,
    /// Newest visible monotonic timestamp in nanoseconds.
    pub t_end_ns: u64,
    /// Estimated sweep cadence in nanoseconds (`>= 1_000_000`).
    pub cadence_ns: u64,
    /// Nominal time span per display pixel row in nanoseconds.
    pub row_span_ns: u64,
    /// Per-row summaries ordered from top (`0`, newest) to bottom (`row_count - 1`, oldest).
    pub rows: Vec<MarginRowSummary>,
}

impl FlashMarginSummary {
    /// Total retained measured events across all display rows.
    #[must_use]
    pub fn total_events(&self) -> usize {
        self.rows.iter().map(|r| r.events.len()).sum()
    }

    /// Total excess events truncated beyond `MAX_EVENTS_PER_ROW` across all rows.
    #[must_use]
    pub fn total_truncated_events(&self) -> usize {
        self.rows.iter().map(|r| r.truncated_events).sum()
    }

    /// Total finite measured cells counted across all display rows.
    #[must_use]
    pub fn total_measured_cells(&self) -> usize {
        self.rows.iter().map(|r| r.measured_cells).sum()
    }

    /// Total `BinSample::Missing` cells counted across all display rows.
    #[must_use]
    pub fn total_missing_cells(&self) -> usize {
        self.rows.iter().map(|r| r.missing_cells).sum()
    }

    /// Total `BinSample::Clipped` cells counted across all display rows.
    #[must_use]
    pub fn total_clipped_cells(&self) -> usize {
        self.rows.iter().map(|r| r.clipped_cells).sum()
    }

    /// Inspect the summary for a specific vertical waterfall row index (`0..row_count`).
    #[must_use]
    pub fn inspect_row(&self, row_index: usize) -> Option<&MarginRowSummary> {
        self.rows.get(row_index)
    }

    /// Locate a retained source event by display row index and peak rank (`0` = strongest).
    #[must_use]
    pub fn locate_event(&self, row_index: usize, rank: usize) -> Option<&FlashEvent> {
        self.rows.get(row_index)?.events.get(rank)
    }

    /// Map a monotonic timestamp in nanoseconds to its nearest vertical display row (`0` = top/newest).
    #[must_use]
    pub fn row_for_timestamp_ns(&self, t_ns: u64) -> usize {
        timestamp_to_row(t_ns, self.t_start_ns, self.t_end_ns, self.row_count)
    }
}

/// Map a monotonic timestamp in nanoseconds to its nearest vertical waterfall row (`0` = top/newest).
///
/// Matches `render_instrument`'s `row_t_ns` geometry exactly: `t_end_ns` maps to row `0`,
/// `t_start_ns` maps to row `row_count - 1`, and intermediate timestamps round to nearest row.
#[must_use]
pub fn timestamp_to_row(t_ns: u64, t_start_ns: u64, t_end_ns: u64, row_count: usize) -> usize {
    if row_count <= 1 {
        return 0;
    }
    let span = t_end_ns.saturating_sub(t_start_ns).max(1);
    let clamped = t_ns.clamp(t_start_ns, t_end_ns);
    let age = t_end_ns.saturating_sub(clamped);
    let last_row = (row_count - 1) as u64;
    let half_span = span / 2;
    let row = if let Some(prod) = age.checked_mul(last_row)
        && let Some(num) = prod.checked_add(half_span)
    {
        (num / span) as usize
    } else {
        let num = u128::from(age) * u128::from(last_row) + u128::from(half_span);
        (num / u128::from(span)) as usize
    };
    row.min(row_count - 1)
}

fn max_timestamp_for_row(
    row_index: usize,
    t_start_ns: u64,
    t_end_ns: u64,
    row_count: usize,
) -> u64 {
    if row_index == 0 || row_count <= 1 {
        return t_end_ns;
    }
    let span = t_end_ns.saturating_sub(t_start_ns).max(1);
    let last_row = (row_count - 1) as u64;
    let half_span = span / 2;
    let rhs = u128::from(row_index as u64)
        .saturating_mul(u128::from(span))
        .saturating_sub(u128::from(half_span));
    let min_age = rhs.div_ceil(u128::from(last_row));
    let min_age_u64 = u64::try_from(min_age).unwrap_or(u64::MAX);
    t_end_ns.saturating_sub(min_age_u64)
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn start_active_run(
    active: &mut Vec<Option<ActiveRun>>,
    active_count: &mut usize,
    n_vis: usize,
    ws: usize,
    rel_i: usize,
    sweep: &SweepRow,
    t_ns: u64,
    db: f32,
    last_gap_end_ns: Option<u64>,
    max_contiguous_step_ns: u64,
) {
    if active.len() < n_vis {
        active.resize(n_vis, None);
    }
    let bin_index = ws + rel_i;
    let bw = sweep.bin_width().as_hz();
    let bin_low_hz = sweep
        .range()
        .low()
        .as_hz()
        .saturating_add((bin_index as u64).saturating_mul(bw));
    let near_gap =
        last_gap_end_ns.is_some_and(|ge| t_ns.saturating_sub(ge) <= max_contiguous_step_ns);
    active[rel_i] = Some(ActiveRun {
        peak_db: db,
        peak_ts_ns: t_ns,
        start_ns: t_ns,
        end_ns: t_ns,
        sweep_count: 1,
        bin_index,
        bin_low_hz,
        bin_high_hz: bin_low_hz.saturating_add(bw),
        adjacent_gap: near_gap,
    });
    *active_count += 1;
}

#[derive(Clone, Copy)]
struct ActiveRun {
    peak_db: f32,
    peak_ts_ns: u64,
    start_ns: u64,
    end_ns: u64,
    sweep_count: usize,
    bin_index: usize,
    bin_low_hz: u64,
    bin_high_hz: u64,
    adjacent_gap: bool,
}

#[derive(Clone, Copy)]
struct RowGeom {
    t_start_ns: u64,
    t_end_ns: u64,
    cadence_ns: u64,
    row_span_ns: u64,
}

fn push_event(rows: &mut [MarginRowSummary], run: ActiveRun, geom: RowGeom) {
    let row_count = rows.len();
    if row_count == 0 {
        return;
    }
    let j = timestamp_to_row(run.start_ns, geom.t_start_ns, geom.t_end_ns, row_count);
    let estimated_duration_ns = (run.sweep_count as u64).saturating_mul(geom.cadence_ns);
    let duration_class = if run.sweep_count <= 1 {
        FlashDurationClass::SingleSweepFlash
    } else if estimated_duration_ns < geom.row_span_ns {
        FlashDurationClass::ShortBurst
    } else {
        FlashDurationClass::SustainedRun
    };
    let ev = FlashEvent {
        peak_db: run.peak_db,
        peak_ts_ns: run.peak_ts_ns,
        start_ns: run.start_ns,
        end_ns: run.end_ns,
        sweep_count: run.sweep_count,
        estimated_duration_ns,
        row_span_ns: geom.row_span_ns,
        bin_index: run.bin_index,
        bin_low_hz: run.bin_low_hz,
        bin_high_hz: run.bin_high_hz,
        adjacent_gap: run.adjacent_gap,
        duration_class,
    };
    let row = &mut rows[j];
    row.events.push(ev);
    row.events.sort_by(|a, b| {
        b.peak_db
            .total_cmp(&a.peak_db)
            .then_with(|| a.start_ns.cmp(&b.start_ns))
            .then_with(|| a.bin_low_hz.cmp(&b.bin_low_hz))
    });
    if row.events.len() > MAX_EVENTS_PER_ROW {
        row.events.truncate(MAX_EVENTS_PER_ROW);
        row.truncated_events = row.truncated_events.saturating_add(1);
    }
}

fn flush_all_active(
    active: &mut [Option<ActiveRun>],
    active_count: &mut usize,
    rows: &mut [MarginRowSummary],
    geom: RowGeom,
    mark_gap_edge_ns: Option<u64>,
) {
    if *active_count == 0 {
        return;
    }
    for slot in active.iter_mut() {
        if let Some(mut run) = slot.take() {
            if let Some(gap_start_ns) = mark_gap_edge_ns
                && gap_start_ns.saturating_sub(run.end_ns) <= geom.cadence_ns.saturating_mul(2)
            {
                run.adjacent_gap = true;
            }
            push_event(rows, run, geom);
        }
    }
    *active_count = 0;
}

fn resolve_bin_window(row: &SweepRow, active_range: Option<FrequencyRange>) -> (usize, usize) {
    let total = row.bins().len();
    let Some(view) = active_range else {
        return (0, total);
    };
    let full = row.range();
    if view.low() <= full.low() && view.high() >= full.high() {
        return (0, total);
    }
    let span = full.span().as_hz().max(1);
    let lo_off = view.low().as_hz().saturating_sub(full.low().as_hz());
    let hi_off = view.high().as_hz().saturating_sub(full.low().as_hz());
    let b0 = ((u128::from(lo_off) * (total as u128)) / u128::from(span)) as usize;
    let b1 = ((u128::from(hi_off) * (total as u128)) / u128::from(span)) as usize;
    let start = b0.min(total.saturating_sub(1));
    let end = b1.max(start + 1).min(total);
    (start, end)
}

fn estimate_cadence_ns(timeline: &SpectrumTimeline, horizon_ns: Option<u64>) -> u64 {
    let mut deltas = Vec::new();
    let mut prev: Option<u64> = None;
    for entry in timeline.entries() {
        match entry {
            TimelineEntry::Gap(_) => prev = None,
            TimelineEntry::Sweep(row) => {
                let t = row.timestamp().monotonic.as_ns();
                if horizon_ns.is_some_and(|h| t > h) {
                    continue;
                }
                if let Some(p) = prev {
                    let d = t.saturating_sub(p);
                    if d > 0 {
                        deltas.push(d);
                    }
                }
                prev = Some(t);
            }
        }
    }
    if deltas.is_empty() {
        return 100_000_000;
    }
    deltas.sort_unstable();
    deltas[deltas.len() / 2].max(1_000_000)
}

fn row_time_bounds(
    row_index: usize,
    row_count: usize,
    t_start_ns: u64,
    t_end_ns: u64,
) -> (u64, u64) {
    let span = t_end_ns.saturating_sub(t_start_ns);
    let rc = (row_count as u64).max(1);
    let top_offset = (u128::from(span) * u128::from(row_index as u64)) / u128::from(rc);
    let bot_offset = (u128::from(span) * u128::from((row_index + 1) as u64)) / u128::from(rc);
    let row_end = t_end_ns.saturating_sub(top_offset as u64);
    let row_start = t_end_ns.saturating_sub(bot_offset as u64);
    (row_start, row_end)
}

/// Internal fast-path summarizer using the exact time bounds, cadence, and frequency view already
/// resolved by `render_instrument`, avoiding redundant timeline scans.
#[allow(clippy::too_many_arguments)]
pub(crate) fn summarize_flash_margin_with_bounds(
    timeline: &SpectrumTimeline,
    horizon_ns: Option<u64>,
    active_range: Option<FrequencyRange>,
    row_count: usize,
    t_start_ns: u64,
    t_end_ns: u64,
    cadence_ns: u64,
    threshold_db: f32,
) -> Result<FlashMarginSummary, CoreError> {
    if !threshold_db.is_finite() {
        return Err(CoreError::Render(
            "flash margin threshold must be finite".to_owned(),
        ));
    }
    let row_count = row_count.max(1);
    let cadence_ns = cadence_ns.max(1_000_000);
    let t_span_ns = t_end_ns.saturating_sub(t_start_ns).max(1);
    let row_span_ns = (t_span_ns / (row_count as u64)).max(1);
    let geom = RowGeom {
        t_start_ns,
        t_end_ns,
        cadence_ns,
        row_span_ns,
    };
    let max_contiguous_step_ns = cadence_ns.saturating_mul(2);

    let mut rows = Vec::with_capacity(row_count);
    for row_index in 0..row_count {
        let (row_start_ns, row_end_ns) =
            row_time_bounds(row_index, row_count, t_start_ns, t_end_ns);
        rows.push(MarginRowSummary {
            row_index,
            row_start_ns,
            row_end_ns,
            measured_cells: 0,
            missing_cells: 0,
            clipped_cells: 0,
            has_gap: false,
            events: Vec::new(),
            truncated_events: 0,
        });
    }

    let mut active: Vec<Option<ActiveRun>> = Vec::new();
    let mut active_count: usize = 0;
    let mut prev_sweep_ns: Option<u64> = None;
    let mut last_gap_end_ns: Option<u64> = None;
    let mut cached_window: Option<(FrequencyRange, usize, usize, usize)> = None;
    let mut cached_row: Option<(usize, u64, u64)> = None;

    for entry in timeline.entries() {
        match entry {
            TimelineEntry::Gap(gap) => {
                let g_start = gap.start().as_ns();
                let mut g_end = gap.end().as_ns();
                if let Some(h_ns) = horizon_ns {
                    if g_start >= h_ns {
                        continue;
                    }
                    g_end = g_end.min(h_ns);
                }
                flush_all_active(
                    &mut active,
                    &mut active_count,
                    &mut rows,
                    geom,
                    Some(g_start),
                );
                prev_sweep_ns = None;
                last_gap_end_ns = Some(g_end);
                mark_gap_rows(&mut rows, *gap, g_end, t_start_ns, t_end_ns, row_count);
            }
            TimelineEntry::Sweep(sweep) => {
                let t_ns = sweep.timestamp().monotonic.as_ns();
                if horizon_ns.is_some_and(|h_ns| t_ns > h_ns) {
                    continue;
                }
                if let Some(prev_t) = prev_sweep_ns
                    && (t_ns < prev_t || t_ns.saturating_sub(prev_t) > max_contiguous_step_ns)
                {
                    flush_all_active(&mut active, &mut active_count, &mut rows, geom, None);
                }
                prev_sweep_ns = Some(t_ns);

                let all_bins = sweep.bins();
                let (ws, visible_bins) = if active_range.is_none() {
                    (0, all_bins)
                } else {
                    let total_bins = all_bins.len();
                    let (s, e) = match cached_window {
                        Some((r, n, s, e)) if r == sweep.range() && n == total_bins => (s, e),
                        _ => {
                            let (s, e) = resolve_bin_window(sweep, active_range);
                            cached_window = Some((sweep.range(), total_bins, s, e));
                            (s, e)
                        }
                    };
                    (s, &all_bins[s..e])
                };
                let n_vis = visible_bins.len();
                let j = match cached_row {
                    Some((rj, lo_t, hi_t)) if t_ns >= lo_t && t_ns <= hi_t => rj,
                    _ => {
                        let rj = timestamp_to_row(t_ns, t_start_ns, t_end_ns, row_count);
                        let hi_t = max_timestamp_for_row(rj, t_start_ns, t_end_ns, row_count);
                        cached_row = Some((rj, t_ns, hi_t));
                        rj
                    }
                };
                let mut measured: usize = 0;
                let mut missing: usize = 0;
                let mut clipped: usize = 0;

                if active_count == 0 {
                    // Fast path: 99%+ of sweeps in sparse replays have no active run and never
                    // allocate or touch `active`.
                    for (rel_i, sample) in visible_bins.iter().enumerate() {
                        match *sample {
                            BinSample::Value(db) => {
                                measured += 1;
                                if db >= threshold_db {
                                    start_active_run(
                                        &mut active,
                                        &mut active_count,
                                        n_vis,
                                        ws,
                                        rel_i,
                                        sweep,
                                        t_ns,
                                        db,
                                        last_gap_end_ns,
                                        max_contiguous_step_ns,
                                    );
                                }
                            }
                            BinSample::Missing => missing += 1,
                            BinSample::Clipped(_) => clipped += 1,
                        }
                    }
                } else {
                    if active.len() < n_vis {
                        active.resize(n_vis, None);
                    }
                    for (rel_i, sample) in visible_bins.iter().enumerate() {
                        match *sample {
                            BinSample::Value(db) => {
                                measured += 1;
                                if db >= threshold_db {
                                    if let Some(run) = &mut active[rel_i] {
                                        run.end_ns = t_ns;
                                        run.sweep_count += 1;
                                        if db > run.peak_db {
                                            run.peak_db = db;
                                            run.peak_ts_ns = t_ns;
                                        }
                                    } else {
                                        start_active_run(
                                            &mut active,
                                            &mut active_count,
                                            n_vis,
                                            ws,
                                            rel_i,
                                            sweep,
                                            t_ns,
                                            db,
                                            last_gap_end_ns,
                                            max_contiguous_step_ns,
                                        );
                                    }
                                } else if let Some(run) = active[rel_i].take() {
                                    active_count -= 1;
                                    push_event(&mut rows, run, geom);
                                }
                            }
                            BinSample::Missing => {
                                missing += 1;
                                if let Some(run) = active[rel_i].take() {
                                    active_count -= 1;
                                    push_event(&mut rows, run, geom);
                                }
                            }
                            BinSample::Clipped(_) => {
                                clipped += 1;
                                if let Some(run) = active[rel_i].take() {
                                    active_count -= 1;
                                    push_event(&mut rows, run, geom);
                                }
                            }
                        }
                    }
                }

                rows[j].measured_cells += measured;
                rows[j].missing_cells += missing;
                rows[j].clipped_cells += clipped;
            }
        }
    }

    flush_all_active(&mut active, &mut active_count, &mut rows, geom, None);

    for row in &mut rows {
        if row.has_gap {
            for ev in &mut row.events {
                ev.adjacent_gap = true;
            }
        }
    }

    Ok(FlashMarginSummary {
        source: timeline.source(),
        calibration: timeline.calibration().clone(),
        threshold_db,
        row_count,
        t_start_ns,
        t_end_ns,
        cadence_ns,
        row_span_ns,
        rows,
    })
}

fn mark_gap_rows(
    rows: &mut [MarginRowSummary],
    gap: AcquisitionGap,
    g_end_clamped: u64,
    t_start_ns: u64,
    t_end_ns: u64,
    row_count: usize,
) {
    let g_start = gap.start().as_ns();
    if g_end_clamped <= g_start || g_end_clamped <= t_start_ns || g_start >= t_end_ns {
        return;
    }
    let last_gap_ns = g_end_clamped.saturating_sub(1);
    let r_top = timestamp_to_row(last_gap_ns, t_start_ns, t_end_ns, row_count);
    let r_bot = timestamp_to_row(g_start, t_start_ns, t_end_ns, row_count);
    let (lo, hi) = if r_top <= r_bot {
        (r_top, r_bot)
    } else {
        (r_bot, r_top)
    };
    for row in &mut rows[lo..=hi] {
        row.has_gap = true;
    }
}

/// Summarize all above-threshold measured events in `timeline` for the exact waterfall geometry of `config`.
///
/// Respects `config.freeze_at_ms`, `config.playhead_ms`, `config.freq_view`, and `config.height`.
/// Never bridges acquisition gaps and never attributes a peak to missing or clipped cells.
pub fn summarize_flash_margin(
    timeline: &SpectrumTimeline,
    config: RenderConfig,
    threshold_db: f32,
) -> Result<FlashMarginSummary, CoreError> {
    if config.width < 320 || config.height < 240 {
        return Err(CoreError::Render(
            "viewport must be at least 320x240 pixels".to_owned(),
        ));
    }
    let (_, wf_h) = waterfall_y_bounds_for_config(config);
    let horizon_ms = config.freeze_at_ms.or(config.playhead_ms);
    let horizon_ns = horizon_ms.map(|ms| ms.saturating_mul(1_000_000));

    let mut min_t_ns: Option<u64> = None;
    let mut max_t_ns: u64 = 0;
    let mut first_range: Option<FrequencyRange> = None;
    for entry in timeline.entries() {
        match entry {
            TimelineEntry::Sweep(row) => {
                let t_ns = row.timestamp().monotonic.as_ns();
                if horizon_ns.is_some_and(|h_ns| t_ns > h_ns) {
                    continue;
                }
                if first_range.is_none() {
                    first_range = Some(row.range());
                }
                min_t_ns = Some(min_t_ns.map_or(t_ns, |m| m.min(t_ns)));
                max_t_ns = max_t_ns.max(t_ns);
            }
            TimelineEntry::Gap(gap) => {
                let g_start = gap.start().as_ns();
                let mut g_end = gap.end().as_ns();
                if let Some(h_ns) = horizon_ns {
                    if g_start >= h_ns {
                        continue;
                    }
                    g_end = g_end.min(h_ns);
                }
                min_t_ns = Some(min_t_ns.map_or(g_start, |m| m.min(g_start)));
                max_t_ns = max_t_ns.max(g_end);
            }
        }
    }

    let t_start_ns = min_t_ns.unwrap_or(0);
    let t_end_ns = horizon_ms
        .map_or(max_t_ns, |ms| max_t_ns.max(ms.saturating_mul(1_000_000)))
        .max(t_start_ns.saturating_add(1_000_000));
    let cadence_ns = estimate_cadence_ns(timeline, horizon_ns);
    let active_range = first_range.map(|full| match config.freq_view {
        Some(view) => {
            let lo = view.low().as_hz().max(full.low().as_hz());
            let hi = view.high().as_hz().min(full.high().as_hz());
            if lo < hi {
                FrequencyRange::try_new(Hz::from_hz(lo), Hz::from_hz(hi)).unwrap_or(full)
            } else {
                full
            }
        }
        None => full,
    });

    summarize_flash_margin_with_bounds(
        timeline,
        horizon_ns,
        active_range,
        wf_h as usize,
        t_start_ns,
        t_end_ns,
        cadence_ns,
        threshold_db,
    )
}

fn waterfall_y_bounds_for_config(config: RenderConfig) -> (i32, i32) {
    let (wf_y, wf_h_no_csi) = waterfall_y_bounds(config.height);
    if config.csi_strip.is_some() {
        let h = config.height as i32;
        let avail = (h - wf_y - 34 - 26).max(16);
        (wf_y, avail.min((h - wf_y).max(16)))
    } else {
        (wf_y, wf_h_no_csi)
    }
}

/// Paint right-margin flash ticks into `fb` strictly outside the waterfall plot area.
///
/// Every pixel in `0..(plot_x + plot_w)` is guaranteed untouched. When a row has multiple
/// retained events, the right two pixels of the 6-pixel tick display the secondary peak color
/// so overlapping flashes are visually distinct from single-event rows. When a row shares a
/// boundary with an acquisition gap, the leftmost pixel carries a subtle gap-edge accent cue.
pub fn draw_flash_margin_overlay(
    fb: &mut FrameBuffer,
    config: RenderConfig,
    summary: &FlashMarginSummary,
) {
    let (plot_x, plot_w) = plot_x_bounds(config.width);
    let (wf_y, wf_h) = waterfall_y_bounds_for_config(config);
    let left_col = plot_x + plot_w + FLASH_MARGIN_OFFSET_PX;
    let right_col = left_col + FLASH_MARGIN_WIDTH_PX;
    if left_col < 0 || right_col > fb.width as i32 {
        return;
    }

    let lut = PaletteLut::cached(config.palette);
    let span_db = (config.scale.max_db - config.scale.min_db).max(1e-6);
    let inv_span_db = 1.0 / span_db;
    let min_db = config.scale.min_db;
    let gap_cue = match config.palette {
        PaletteKind::RadioLight => tokens::AMBER_ACCENT,
        PaletteKind::Mono => tokens::TEXT_PRIMARY,
    };
    let fb_w = fb.width as usize;
    let fb_h = fb.height as usize;

    for (j, row) in summary.rows.iter().take(wf_h as usize).enumerate() {
        let Some(first) = row.events.first() else {
            continue;
        };
        let py = (wf_y as usize).saturating_add(j);
        if py >= fb_h {
            break;
        }
        let c1 = sample_lut(lut, first.peak_db, min_db, inv_span_db);
        let c2 = row
            .events
            .get(1)
            .map(|second| sample_lut(lut, second.peak_db, min_db, inv_span_db));
        let row_base = py * fb_w;
        for dx in 0..FLASH_MARGIN_WIDTH_PX {
            let color = if dx == 0 && row.has_gap {
                gap_cue
            } else if dx >= FLASH_MARGIN_WIDTH_PX - 2 {
                c2.unwrap_or(c1)
            } else {
                c1
            };
            let col = (left_col + dx) as usize;
            let off = (row_base + col) * 3;
            if off + 3 <= fb.rgb.len() {
                fb.rgb[off] = color.r;
                fb.rgb[off + 1] = color.g;
                fb.rgb[off + 2] = color.b;
            }
        }
    }
}

fn sample_lut(lut: &PaletteLut, db: f32, min_db: f32, inv_span_db: f32) -> Rgb8 {
    let v = ((db - min_db) * inv_span_db).clamp(0.0, 1.0);
    lut.sample(v)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::render::{render_instrument, render_instrument_with_flash_margin};
    use crate::spectrum::GapReason;
    use crate::units::{MonotonicNs, TimestampPair, TimestampProvenance};

    const LOW_HZ: u64 = 2_400_000_000;
    const STEP_HZ: u64 = 125_000;
    const BINS: usize = 16;
    const PERIOD_MS: u64 = 10;
    const THRESHOLD_DB: f32 = -55.0;

    fn cfg_for_wf_rows(wf_rows: usize, threshold_db: Option<f32>) -> RenderConfig {
        let height = (240..1200)
            .find(|&h| waterfall_y_bounds(h).1 == wf_rows as i32)
            .expect("valid viewport height for waterfall row count");
        RenderConfig {
            width: 640,
            height,
            flash_margin_threshold_db: threshold_db,
            ..RenderConfig::default()
        }
    }

    fn build_synthetic_timeline(
        n_sweeps: usize,
        gap_range: Option<(usize, usize)>,
        pulses: &[(usize, usize, BinSample)],
    ) -> SpectrumTimeline {
        let cal = CalibrationState::Uncalibrated;
        let mut tl = SpectrumTimeline::new(SourceKind::Synthetic, cal.clone());
        let range = FrequencyRange::try_new(
            Hz::from_hz(LOW_HZ),
            Hz::from_hz(LOW_HZ + STEP_HZ * BINS as u64),
        )
        .unwrap();

        for t in 0..n_sweeps {
            if let Some((gs, ge)) = gap_range {
                if t == gs {
                    tl.push_gap(
                        AcquisitionGap::try_new(
                            MonotonicNs::from_ms(gs as u64 * PERIOD_MS),
                            MonotonicNs::from_ms(ge as u64 * PERIOD_MS),
                            GapReason::IntentionalFixture,
                        )
                        .unwrap(),
                    );
                }
                if (gs..ge).contains(&t) {
                    continue;
                }
            }
            let mut cells = vec![BinSample::Value(-92.0); BINS];
            if (3550..4000).contains(&t) {
                cells[7] = BinSample::Value(-65.0);
            }
            if t % 217 == 0 {
                cells[0] = BinSample::Clipped(-38.0);
            }
            if t % 71 == 0 {
                cells[1] = BinSample::Missing;
            }
            for &(pt, bin, sample) in pulses {
                if pt == t {
                    cells[bin] = sample;
                }
            }
            tl.push_sweep(
                SweepRow::try_new(
                    TimestampPair {
                        monotonic: MonotonicNs::from_ms(t as u64 * PERIOD_MS),
                        wall_utc: None,
                        provenance: TimestampProvenance::SyntheticDeterministic,
                    },
                    range,
                    Hz::from_hz(STEP_HZ),
                    &cal,
                    None,
                    cells,
                )
                .unwrap(),
            )
            .unwrap();
        }
        tl
    }

    #[test]
    fn default_render_is_byte_identical_and_quiet_control_has_zero_false_marks() {
        let quiet = build_synthetic_timeline(6_600, Some((3000, 3300)), &[]);
        for wf_rows in [100, 300, 600] {
            let plain_cfg = cfg_for_wf_rows(wf_rows, None);
            let marked_cfg = cfg_for_wf_rows(wf_rows, Some(THRESHOLD_DB));
            let plain = render_instrument(&quiet, plain_cfg).unwrap();
            let (marked, summary) =
                render_instrument_with_flash_margin(&quiet, marked_cfg).unwrap();
            let summary = summary.expect("summary present when threshold is Some");

            assert_eq!(
                summary.total_events(),
                0,
                "quiet control must emit 0 events"
            );
            assert_eq!(summary.total_truncated_events(), 0);
            assert_eq!(
                summary.total_measured_cells()
                    + summary.total_missing_cells()
                    + summary.total_clipped_cells(),
                6_300 * BINS
            );
            assert!(summary.total_missing_cells() > 0);
            assert!(summary.total_clipped_cells() > 0);
            assert_eq!(
                plain.rgb, marked.rgb,
                "quiet control must not alter any pixel"
            );
        }
    }

    #[test]
    fn planted_negative_controls_reject_clipped_missing_and_gap_bridging() {
        // Planted negative controls:
        // 1. Clipped sample at -20 dBFS (above -55 dBFS threshold) -> MUST NOT emit event.
        // 2. Missing cell splitting a burst -> MUST split into two separate 1-sweep flashes.
        // 3. Acquisition gap splitting a 3-sweep burst -> MUST stay two 3-sweep bursts (30 ms each).
        let pulses = vec![
            (500, 4, BinSample::Clipped(-20.0)),
            (1000, 5, BinSample::Value(-42.0)),
            (1001, 5, BinSample::Missing),
            (1002, 5, BinSample::Value(-42.0)),
            (3002, 9, BinSample::Value(-46.0)),
            (3003, 9, BinSample::Value(-46.0)),
            (3004, 9, BinSample::Value(-46.0)),
            (3305, 9, BinSample::Value(-46.0)),
            (3306, 9, BinSample::Value(-46.0)),
            (3307, 9, BinSample::Value(-46.0)),
        ];
        let tl = build_synthetic_timeline(6_600, Some((3005, 3305)), &pulses);
        let cfg = cfg_for_wf_rows(300, Some(THRESHOLD_DB));
        let summary = summarize_flash_margin(&tl, cfg, THRESHOLD_DB).unwrap();

        // Clipped spike at t=500 must produce zero events in its row.
        let r_clip = summary.row_for_timestamp_ns(500 * PERIOD_MS * 1_000_000);
        let row_clip = summary.inspect_row(r_clip).unwrap();
        assert_eq!(row_clip.events.len(), 0);
        assert!(row_clip.clipped_cells > 0);

        // Missing cell at t=1001 must split t=1000 and t=1002 into two 1-sweep flashes.
        let r_split = summary.row_for_timestamp_ns(1000 * PERIOD_MS * 1_000_000);
        let split_events: Vec<&FlashEvent> = summary
            .inspect_row(r_split)
            .unwrap()
            .events
            .iter()
            .filter(|e| e.bin_index == 5)
            .collect();
        assert_eq!(split_events.len(), 2);
        for ev in split_events {
            assert_eq!(ev.sweep_count, 1);
            assert_eq!(ev.duration_class, FlashDurationClass::SingleSweepFlash);
        }

        // Gap-split bursts on bin 9 must stay two separate 30 ms ShortBursts, never bridged.
        let gap_bursts: Vec<&FlashEvent> = summary
            .rows
            .iter()
            .flat_map(|r| r.events.iter())
            .filter(|e| e.bin_index == 9)
            .collect();
        assert_eq!(gap_bursts.len(), 2);
        for ev in gap_bursts {
            assert_eq!(ev.sweep_count, 3);
            assert_eq!(ev.estimated_duration_ns, 30_000_000);
            assert_eq!(ev.duration_class, FlashDurationClass::ShortBurst);
            assert!(ev.adjacent_gap);
        }
    }

    #[test]
    fn single_sweep_flash_duration_honesty_and_plot_pixel_invariance() {
        let pulses = vec![
            (1500, 6, BinSample::Value(-42.0)),
            (1502, 10, BinSample::Value(-48.0)), // overlaps same bucket at 100/300/600 rows
            (3004, 12, BinSample::Value(-42.0)), // gap-edge pre-gap
            (3305, 14, BinSample::Value(-42.0)), // gap-edge post-gap
        ];
        let tl = build_synthetic_timeline(6_600, Some((3005, 3305)), &pulses);

        for wf_rows in [100, 300, 600] {
            let plain_cfg = cfg_for_wf_rows(wf_rows, None);
            let marked_cfg = cfg_for_wf_rows(wf_rows, Some(THRESHOLD_DB));
            let plain = render_instrument(&tl, plain_cfg).unwrap();
            let (marked, summary) = render_instrument_with_flash_margin(&tl, marked_cfg).unwrap();
            let summary = summary.expect("summary present");

            // Plot RGB (0 .. plot_x + plot_w) must be 100% byte-for-byte identical.
            let (plot_x, plot_w) = plot_x_bounds(marked_cfg.width);
            let row_stride = marked_cfg.width as usize * 3;
            let plot_end = (plot_x + plot_w) as usize * 3;
            for py in 0..(marked_cfg.height as usize) {
                let off = py * row_stride;
                assert_eq!(
                    &plain.rgb[off..off + plot_end],
                    &marked.rgb[off..off + plot_end],
                    "plot RGB mutated at wf_rows={wf_rows} py={py}"
                );
            }

            // All 4 pulses must be located with exact timestamps, half-open bin bounds, and 10 ms duration.
            assert_eq!(summary.total_events(), 4);
            let r_ov = summary.row_for_timestamp_ns(1500 * PERIOD_MS * 1_000_000);
            let ov_row = summary.inspect_row(r_ov).unwrap();
            assert_eq!(ov_row.events.len(), 2, "both overlapping flashes retained");
            let e0 = summary.locate_event(r_ov, 0).unwrap();
            let e1 = summary.locate_event(r_ov, 1).unwrap();
            assert_eq!(e0.bin_index, 6);
            assert_eq!(e0.bin_low_hz, LOW_HZ + 6 * STEP_HZ);
            assert_eq!(e0.bin_high_hz, LOW_HZ + 7 * STEP_HZ);
            assert_eq!(e0.sweep_count, 1);
            assert_eq!(e0.estimated_duration_ns, 10_000_000);
            assert_eq!(e0.duration_class, FlashDurationClass::SingleSweepFlash);
            assert!(
                e0.row_duty_fraction() < 0.15,
                "10 ms flash must be <15% of row span at wf_rows={wf_rows}"
            );
            let readout = e0
                .format_inspection_readout(summary.calibration.power_unit(), &summary.calibration);
            assert!(readout.contains("single-sweep flash"));
            assert!(readout.contains("10.0 ms within"));
            assert!(readout.contains("dBFS (uncal)"));
            assert_eq!(e1.bin_index, 10);
            assert_eq!(e1.peak_db, -48.0);
        }
    }

    #[test]
    fn row_overflow_reports_exact_truncation_and_horizon_prevents_future_leak() {
        // Plant 12 distinct single-sweep flashes inside the first row at 100 rows (~66 sweeps/row)
        // plus 1 flash after freeze_at_ms = 20_000 ms (must not leak when frozen).
        let mut pulses = Vec::new();
        for k in 0..12usize {
            let db = -40.0 - (k as f32) * 0.5;
            pulses.push((100 + k, 2 + (k % 12), BinSample::Value(db)));
        }
        pulses.push((2500, 8, BinSample::Value(-41.0))); // t = 25,000 ms > 20,000 ms horizon
        let tl = build_synthetic_timeline(3_000, None, &pulses);

        let mut cfg = cfg_for_wf_rows(100, Some(THRESHOLD_DB));
        cfg.freeze_at_ms = Some(20_000);
        let summary = summarize_flash_margin(&tl, cfg, THRESHOLD_DB).unwrap();

        assert_eq!(summary.total_events(), MAX_EVENTS_PER_ROW);
        assert_eq!(summary.total_truncated_events(), 4);
        // Verify the frozen horizon never leaked the t=25_000 ms flash.
        for row in &summary.rows {
            for ev in &row.events {
                assert!(ev.end_ns <= 20_000 * 1_000_000);
            }
        }
    }

    #[test]
    fn freq_view_zoom_filters_events_to_visible_bins_only() {
        let pulses = vec![
            (1000, 3, BinSample::Value(-42.0)), // 2400.375 MHz (outside zoomed view)
            (1000, 12, BinSample::Value(-43.0)), // 2401.500 MHz (inside zoomed view)
        ];
        let tl = build_synthetic_timeline(2_000, None, &pulses);
        let mut cfg = cfg_for_wf_rows(100, Some(THRESHOLD_DB));
        cfg.freq_view = Some(
            FrequencyRange::try_new(
                Hz::from_hz(LOW_HZ + 8 * STEP_HZ),
                Hz::from_hz(LOW_HZ + 16 * STEP_HZ),
            )
            .unwrap(),
        );
        let summary = summarize_flash_margin(&tl, cfg, THRESHOLD_DB).unwrap();
        assert_eq!(summary.total_events(), 1);
        let ev = summary.rows.iter().find_map(|r| r.primary_event()).unwrap();
        assert_eq!(ev.bin_index, 12);
    }

    #[test]
    fn monotonic_row_bound_matches_timestamp_to_row_exactly() {
        let t_start = 0u64;
        let t_end = 65_990_000_000u64;
        for row_count in [100usize, 300, 600] {
            let mut cached: Option<(usize, u64, u64)> = None;
            for tick in 0..6_600u64 {
                let t_ns = tick * 10_000_000;
                let exact = timestamp_to_row(t_ns, t_start, t_end, row_count);
                let fast = match cached {
                    Some((rj, lo_t, hi_t)) if t_ns >= lo_t && t_ns <= hi_t => rj,
                    _ => {
                        let rj = timestamp_to_row(t_ns, t_start, t_end, row_count);
                        let hi_t = max_timestamp_for_row(rj, t_start, t_end, row_count);
                        cached = Some((rj, t_ns, hi_t));
                        rj
                    }
                };
                assert_eq!(fast, exact, "mismatch at row_count={row_count} tick={tick}");
            }
        }
    }
}
