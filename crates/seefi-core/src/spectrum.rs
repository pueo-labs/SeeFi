//! Spectrum sweep samples, explicit acquisition gaps, and monotonic timeline invariants.
//!
//! Missing samples (`BinSample::Missing`) cannot be used directly as numeric `f32` values:
//!
//! ```compile_fail
//! use seefi_core::spectrum::BinSample;
//!
//! let sample = BinSample::Missing;
//! let _sum: f32 = sample + 1.0;
//! ```

use crate::error::CoreError;
use crate::provenance::{GainConfig, SourceKind};
use crate::units::{CalibrationState, FrequencyRange, Hz, MonotonicNs, PowerUnit, TimestampPair};

/// Orthogonal observation state of one spectral bin.
///
/// Missing bins are strictly separated from low-power measurements and never coerce to `0.0`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BinSample {
    /// Finite measured spectral level in the row's declared `PowerUnit`.
    Value(f32),
    /// Finite level recorded while ADC/front-end clipping or overload occurred.
    Clipped(f32),
    /// Missing bin (unmeasured sub-band, dropped packet, or invalid/non-finite input).
    Missing,
}

impl BinSample {
    /// Construct a measured bin sample, rejecting `NaN` or `±Inf`.
    pub fn try_value(db: f32) -> Result<Self, CoreError> {
        if !db.is_finite() {
            return Err(CoreError::NonFiniteValue("BinSample::Value"));
        }
        Ok(Self::Value(db))
    }

    /// Construct a clipped bin sample, rejecting `NaN` or `±Inf`.
    pub fn try_clipped(db: f32) -> Result<Self, CoreError> {
        if !db.is_finite() {
            return Err(CoreError::NonFiniteValue("BinSample::Clipped"));
        }
        Ok(Self::Clipped(db))
    }

    /// Return `true` if this bin represents missing data rather than a numeric measurement.
    #[must_use]
    pub const fn is_missing(self) -> bool {
        matches!(self, Self::Missing)
    }

    /// Return `true` if this bin is marked clipped/saturated.
    #[must_use]
    pub const fn is_clipped(self) -> bool {
        matches!(self, Self::Clipped(_))
    }

    /// Extract the finite dB value if measured (or clipped); returns `None` for `Missing`.
    #[must_use]
    pub const fn as_finite_db(self) -> Option<f32> {
        match self {
            Self::Value(v) | Self::Clipped(v) => Some(v),
            Self::Missing => None,
        }
    }
}

/// Explicit cause of a blank time-gap band in a spectrum timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GapReason {
    /// Deliberate blackout window inserted into a synthetic acceptance fixture.
    IntentionalFixture,
    /// Radio hardware disconnected or exited mid-session.
    DeviceDisconnect,
    /// Bounded ingestion channel filled and dropped sweeps rather than silently stalling.
    Backpressure,
    /// Out-of-order (`t_k < t_{k-1}`) input quarantined rather than silently rewritten.
    NonMonotonicQuarantine,
    /// Input stream stalled past the expected cadence threshold.
    StalledStream,
    /// Hardware gain staging changed mid-session.
    GainReconfiguration,
}

impl GapReason {
    /// Compact label for gap band overlays and experiment receipts.
    #[must_use]
    pub const fn as_label(self) -> &'static str {
        match self {
            Self::IntentionalFixture => "FIXTURE GAP",
            Self::DeviceDisconnect => "DEVICE DISCONNECT",
            Self::Backpressure => "BACKPRESSURE DROP",
            Self::NonMonotonicQuarantine => "NON-MONOTONIC QUARANTINE",
            Self::StalledStream => "STREAM STALL",
            Self::GainReconfiguration => "GAIN CHANGE",
        }
    }
}

/// Explicit missing acquisition interval `[start, end)` rendered as a blank band, never noise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AcquisitionGap {
    start: MonotonicNs,
    end: MonotonicNs,
    reason: GapReason,
}

impl AcquisitionGap {
    /// Construct a validated acquisition gap requiring `end > start`.
    pub fn try_new(
        start: MonotonicNs,
        end: MonotonicNs,
        reason: GapReason,
    ) -> Result<Self, CoreError> {
        if end.as_ns() <= start.as_ns() {
            return Err(CoreError::InvalidGapInterval {
                start_ns: start.as_ns(),
                end_ns: end.as_ns(),
            });
        }
        Ok(Self { start, end, reason })
    }

    /// Inclusive start of the gap.
    #[must_use]
    pub const fn start(self) -> MonotonicNs {
        self.start
    }

    /// Exclusive end of the gap.
    #[must_use]
    pub const fn end(self) -> MonotonicNs {
        self.end
    }

    /// Duration of the gap in nanoseconds.
    #[must_use]
    pub const fn duration_ns(self) -> u64 {
        self.end.as_ns() - self.start.as_ns()
    }

    /// Structured reason for the missing window.
    #[must_use]
    pub const fn reason(self) -> GapReason {
        self.reason
    }
}

/// Per-sweep data-quality summary surfaced alongside every rendered row and receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct QualityFlags {
    /// Number of bins flagged `BinSample::Clipped`.
    pub clipped_bins: u32,
    /// Number of bins flagged `BinSample::Missing`.
    pub missing_bins: u32,
    /// True when hardware gain staging changed relative to the preceding sweep.
    pub gain_changed: bool,
    /// True when one or more non-monotonic rows were quarantined before this sweep.
    pub non_monotonic_quarantined: bool,
}

/// One validated spectrum sweep row in aggregate frequency-bin space (never raw I/Q).
#[derive(Debug, Clone, PartialEq)]
pub struct SweepRow {
    timestamp: TimestampPair,
    range: FrequencyRange,
    bin_width: Hz,
    unit: PowerUnit,
    gain: Option<GainConfig>,
    bins: Vec<BinSample>,
    quality: QualityFlags,
}

impl SweepRow {
    /// Construct a validated `SweepRow`, enforcing non-empty finite bins and valid metadata.
    pub fn try_new(
        timestamp: TimestampPair,
        range: FrequencyRange,
        bin_width: Hz,
        calibration: &CalibrationState,
        gain: Option<GainConfig>,
        bins: Vec<BinSample>,
    ) -> Result<Self, CoreError> {
        if bin_width.as_hz() == 0 || bin_width.as_hz() > range.span().as_hz() {
            return Err(CoreError::InvalidBinWidthHz(bin_width.as_hz()));
        }
        if bins.is_empty() {
            return Err(CoreError::EmptySweepBins);
        }
        let mut clipped_bins: u32 = 0;
        let mut missing_bins: u32 = 0;
        for &bin in &bins {
            match bin {
                BinSample::Value(v) => {
                    if !v.is_finite() {
                        return Err(CoreError::NonFiniteValue("SweepRow::bins"));
                    }
                }
                BinSample::Clipped(v) => {
                    if !v.is_finite() {
                        return Err(CoreError::NonFiniteValue("SweepRow::bins"));
                    }
                    clipped_bins = clipped_bins.saturating_add(1);
                }
                BinSample::Missing => {
                    missing_bins = missing_bins.saturating_add(1);
                }
            }
        }
        let unit = calibration.power_unit();
        Ok(Self {
            timestamp,
            range,
            bin_width,
            unit,
            gain,
            bins,
            quality: QualityFlags {
                clipped_bins,
                missing_bins,
                gain_changed: false,
                non_monotonic_quarantined: false,
            },
        })
    }

    /// Timestamp pair for this sweep.
    #[must_use]
    pub const fn timestamp(&self) -> TimestampPair {
        self.timestamp
    }

    /// Frequency coverage `[low, high)` of this sweep.
    #[must_use]
    pub const fn range(&self) -> FrequencyRange {
        self.range
    }

    /// Nominal bin width in Hz.
    #[must_use]
    pub const fn bin_width(&self) -> Hz {
        self.bin_width
    }

    /// Power unit guaranteed to match session calibration state.
    #[must_use]
    pub const fn unit(&self) -> PowerUnit {
        self.unit
    }

    /// Optional receiver gain snapshot.
    #[must_use]
    pub const fn gain(&self) -> Option<GainConfig> {
        self.gain
    }

    /// Slice of frequency bins.
    #[must_use]
    pub fn bins(&self) -> &[BinSample] {
        &self.bins
    }

    /// Computed quality summary.
    #[must_use]
    pub const fn quality(&self) -> QualityFlags {
        self.quality
    }

    /// Mark that hardware gain changed relative to the previous sweep.
    pub(crate) fn mark_gain_changed(&mut self) {
        self.quality.gain_changed = true;
    }

    /// Mark that out-of-order inputs were quarantined immediately before this sweep.
    pub(crate) fn mark_non_monotonic_quarantined(&mut self) {
        self.quality.non_monotonic_quarantined = true;
    }
}

/// Ordered timeline entry separating measured sweeps from explicit acquisition gaps.
#[derive(Debug, Clone, PartialEq)]
pub enum TimelineEntry {
    /// A validated spectrum sweep row.
    Sweep(SweepRow),
    /// An explicit unmeasured time interval.
    Gap(AcquisitionGap),
}

/// Outcome of attempting to append a sweep to a `SpectrumTimeline`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppendOutcome {
    /// Sweep appended normally in monotonic order.
    Appended,
    /// Sweep arrived with a monotonic timestamp earlier than the previous sweep and was quarantined.
    QuarantinedNonMonotonic,
}

/// Monotonic, gap-aware spectrum session timeline enforcing provenance and gain-change tracking.
#[derive(Debug, Clone, PartialEq)]
pub struct SpectrumTimeline {
    source: SourceKind,
    calibration: CalibrationState,
    entries: Vec<TimelineEntry>,
    last_monotonic: Option<MonotonicNs>,
    last_gain: Option<GainConfig>,
    quarantined_count: u64,
    pending_quarantine_flag: bool,
}

impl SpectrumTimeline {
    /// Create an empty timeline with explicit source provenance and calibration state.
    #[must_use]
    pub fn new(source: SourceKind, calibration: CalibrationState) -> Self {
        Self {
            source,
            calibration,
            entries: Vec::new(),
            last_monotonic: None,
            last_gain: None,
            quarantined_count: 0,
            pending_quarantine_flag: false,
        }
    }

    /// Declared provenance (`Synthetic`, `Replay`, or `Live`).
    #[must_use]
    pub const fn source(&self) -> SourceKind {
        self.source
    }

    /// Session radiometric calibration state.
    #[must_use]
    pub const fn calibration(&self) -> &CalibrationState {
        &self.calibration
    }

    /// Ordered slice of sweeps and explicit acquisition gaps.
    #[must_use]
    pub fn entries(&self) -> &[TimelineEntry] {
        &self.entries
    }

    /// Total number of non-monotonic sweeps quarantined rather than silently reordered.
    #[must_use]
    pub const fn quarantined_non_monotonic_count(&self) -> u64 {
        self.quarantined_count
    }

    /// Restore quarantined non-monotonic count when decoding a paired replay receipt.
    pub(crate) fn restore_quarantined_count(&mut self, count: u64) {
        self.quarantined_count = count;
    }

    /// Append a sweep row, quarantining any non-monotonic arrival and flagging gain steps.
    pub fn push_sweep(&mut self, mut row: SweepRow) -> Result<AppendOutcome, CoreError> {
        if row.unit() != self.calibration.power_unit() {
            return Err(CoreError::UnitCalibrationMismatch);
        }
        let ts = row.timestamp().monotonic;
        if let Some(prev) = self.last_monotonic
            && ts < prev
        {
            self.quarantined_count = self.quarantined_count.saturating_add(1);
            self.pending_quarantine_flag = true;
            return Ok(AppendOutcome::QuarantinedNonMonotonic);
        }
        if let (Some(prev_gain), Some(curr_gain)) = (self.last_gain, row.gain())
            && prev_gain != curr_gain
        {
            row.mark_gain_changed();
        }
        if self.pending_quarantine_flag {
            row.mark_non_monotonic_quarantined();
            self.pending_quarantine_flag = false;
        }
        self.last_monotonic = Some(ts);
        if row.gain().is_some() {
            self.last_gain = row.gain();
        }
        self.entries.push(TimelineEntry::Sweep(row));
        Ok(AppendOutcome::Appended)
    }

    /// Append an explicit acquisition gap band, advancing the monotonic horizon.
    pub fn push_gap(&mut self, gap: AcquisitionGap) {
        if self.last_monotonic.is_none_or(|prev| gap.end() > prev) {
            self.last_monotonic = Some(gap.end());
        }
        self.entries.push(TimelineEntry::Gap(gap));
    }

    /// Retain only the most recent `max_entries` timeline items for bounded ephemeral live viewing.
    pub fn retain_recent(&mut self, max_entries: usize) {
        if self.entries.len() > max_entries && max_entries > 0 {
            let excess = self.entries.len() - max_entries;
            self.entries.drain(0..excess);
        }
    }
}
