//! Single-source non-visual analytical summary & Swiss-grid textual receipt generator.
//!
//! Computes deterministic statistics from the exact same `SpectrumTimeline` data
//! that drives the rasterizer, guaranteeing non-visual parity across CLI and desktop UI.

use std::fmt::Write as _;

use crate::provenance::SourceKind;
use crate::spectrum::{GapReason, SpectrumTimeline, SweepRow, TimelineEntry};
use crate::units::{FrequencyRange, Hz, PowerUnit};

/// Summary record for a persistent or dominant spectral peak.
#[derive(Debug, Clone, PartialEq)]
pub struct PeakSummary {
    /// Center frequency of the bin in Hz.
    pub freq: Hz,
    /// Median level across sweeps where this bin was finite.
    pub median_db: f32,
    /// Maximum level observed at this bin.
    pub max_db: f32,
    /// Fraction of sweeps in which this bin exceeded `noise_floor + 3.0 dB`.
    pub occupancy_fraction: f32,
}

/// Detected step frequency hop of a dominant carrier between consecutive sweeps.
#[derive(Debug, Clone, PartialEq)]
pub struct HopSummary {
    /// Frequency immediately before the transition.
    pub from_freq: Hz,
    /// Frequency immediately after the transition.
    pub to_freq: Hz,
    /// Monotonic timestamp (ms) of the first sweep at the new frequency.
    pub at_ms: u64,
    /// Peak level (dB) observed on the post-hop sweep.
    pub post_hop_db: f32,
}

/// Compact summary of one explicit acquisition gap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GapSummary {
    /// Gap start in milliseconds.
    pub start_ms: u64,
    /// Gap end in milliseconds.
    pub end_ms: u64,
    /// Gap duration in milliseconds.
    pub duration_ms: u64,
    /// Structured reason for the missing window.
    pub reason: GapReason,
}

/// Complete deterministic textual/numerical summary derived from a `SpectrumTimeline`.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowSummary {
    /// Provenance (`Synthetic`, `Replay`, or `Live`).
    pub source: SourceKind,
    /// Declared power unit (`dBFS (uncal)` or `dBm`).
    pub unit: PowerUnit,
    /// Frequency span of the timeline, if at least one sweep exists.
    pub range: Option<FrequencyRange>,
    /// Nominal bin width in Hz, if at least one sweep exists.
    pub bin_width: Option<Hz>,
    /// Number of accepted sweeps.
    pub sweep_count: usize,
    /// First monotonic timestamp in milliseconds.
    pub start_ms: u64,
    /// Last monotonic timestamp in milliseconds (including gaps).
    pub end_ms: u64,
    /// Robust median noise floor estimate across all finite bins.
    pub noise_floor_median_db: Option<f32>,
    /// Interquartile range (`Q75 - Q25`) of all finite bins.
    pub noise_floor_iqr_db: Option<f32>,
    /// Maximum finite level observed across the window.
    pub global_max_db: Option<f32>,
    /// Total clipped bins across sweeps.
    pub clipped_bins: u64,
    /// Total missing bins across sweeps.
    pub missing_bins: u64,
    /// Number of gain-change transitions observed.
    pub gain_change_events: u64,
    /// Number of non-monotonic sweeps quarantined.
    pub quarantined_non_monotonic: u64,
    /// Explicit gap bands recorded in the timeline.
    pub gaps: Vec<GapSummary>,
    /// Distinct local spectral peaks ranked by maximum level.
    pub peaks: Vec<PeakSummary>,
    /// Detected narrowband hop transitions (excluding steady carriers).
    pub hops: Vec<HopSummary>,
}

impl WindowSummary {
    /// Compute a deterministic `WindowSummary` from a `SpectrumTimeline`.
    #[must_use]
    pub fn from_timeline(timeline: &SpectrumTimeline) -> Self {
        let mut sweeps: Vec<&SweepRow> = Vec::new();
        let mut gaps = Vec::new();
        let mut start_ns: Option<u64> = None;
        let mut end_ns: u64 = 0;
        let mut clipped_bins: u64 = 0;
        let mut missing_bins: u64 = 0;
        let mut gain_change_events: u64 = 0;

        for entry in timeline.entries() {
            match entry {
                TimelineEntry::Sweep(row) => {
                    let t = row.timestamp().monotonic.as_ns();
                    start_ns = Some(start_ns.map_or(t, |s| s.min(t)));
                    end_ns = end_ns.max(t);
                    clipped_bins += u64::from(row.quality().clipped_bins);
                    missing_bins += u64::from(row.quality().missing_bins);
                    if row.quality().gain_changed {
                        gain_change_events += 1;
                    }
                    sweeps.push(row);
                }
                TimelineEntry::Gap(gap) => {
                    let s = gap.start().as_ns();
                    let e = gap.end().as_ns();
                    start_ns = Some(start_ns.map_or(s, |cur| cur.min(s)));
                    end_ns = end_ns.max(e);
                    gaps.push(GapSummary {
                        start_ms: s / 1_000_000,
                        end_ms: e / 1_000_000,
                        duration_ms: gap.duration_ns() / 1_000_000,
                        reason: gap.reason(),
                    });
                }
            }
        }

        let range = sweeps.first().map(|r| r.range());
        let bin_width = sweeps.first().map(|r| r.bin_width());

        let mut all_finite: Vec<f32> = Vec::new();
        let mut global_max: Option<f32> = None;
        for row in &sweeps {
            for &b in row.bins() {
                if let Some(v) = b.as_finite_db() {
                    all_finite.push(v);
                    global_max = Some(global_max.map_or(v, |m| m.max(v)));
                }
            }
        }

        let noise_floor_median_db = quantile(&mut all_finite, 0.50);
        let noise_floor_iqr_db = match (
            quantile(&mut all_finite, 0.25),
            quantile(&mut all_finite, 0.75),
        ) {
            (Some(q25), Some(q75)) => Some(q75 - q25),
            _ => None,
        };

        let (peaks, hops) = if let (Some(first), Some(floor_db)) =
            (sweeps.first(), noise_floor_median_db)
        {
            let num_bins = first.bins().len();
            let low_hz = first.range().low().as_hz();
            let bw_hz = first.bin_width().as_hz();

            let mut bin_medians = vec![f32::NEG_INFINITY; num_bins];
            let mut bin_maxes = vec![f32::NEG_INFINITY; num_bins];
            let mut bin_occ = vec![0.0f32; num_bins];

            let mut high_cnt = vec![0usize; num_bins];

            // Gather a block of bins per pass so each sweep's memory is read in order.
            for block in (0..num_bins).step_by(BIN_BLOCK) {
                let mut cols: [Vec<f32>; BIN_BLOCK] =
                    std::array::from_fn(|_| Vec::with_capacity(sweeps.len()));
                for row in &sweeps {
                    for (col, s) in cols.iter_mut().zip(row.bins().iter().skip(block)) {
                        col.extend(s.as_finite_db());
                    }
                }
                for (b, col) in (block..num_bins).zip(&mut cols) {
                    if let Some(&max) = col.iter().max_by(|a, b| a.total_cmp(b)) {
                        let above = col.iter().filter(|&&v| v > floor_db + 3.0).count();
                        high_cnt[b] = col.iter().filter(|&&v| v > floor_db + 15.0).count();
                        bin_maxes[b] = max;
                        bin_occ[b] = (above as f32) / (col.len() as f32);
                        bin_medians[b] = quantile(col, 0.50).unwrap_or(f32::NEG_INFINITY);
                    }
                }
            }

            // Find local spectral maxima (at least +3.2 dB above noise floor on median or +12 dB peak).
            // Scale shoulder/ripple suppression radius with bin width (~3.5 MHz half-width) so
            // wideband OFDM bursts and narrowband sidelobes never create duplicate sub-peaks.
            let suppress_radius = ((3_500_000 / bw_hz.max(1)).clamp(2, 48)) as usize;
            let mut found_peaks = Vec::new();
            for b in 0..num_bins {
                let m = bin_maxes[b];
                let med = bin_medians[b];
                if !m.is_finite() {
                    continue;
                }
                let is_strong = m > floor_db + 12.0 || (med > floor_db + 3.2 && bin_occ[b] >= 0.50);
                if !is_strong {
                    continue;
                }
                let left_ok = b == 0 || bin_maxes[b - 1] <= m;
                let right_ok = b + 1 == num_bins || bin_maxes[b + 1] < m;
                if left_ok && right_ok {
                    // Suppress closely spaced shoulder/ripple bins within `suppress_radius` of a stronger peak.
                    let lo_nbr = b.saturating_sub(suppress_radius);
                    let hi_nbr = (b + suppress_radius).min(num_bins - 1);
                    let dominated = bin_maxes
                        .iter()
                        .enumerate()
                        .take(hi_nbr + 1)
                        .skip(lo_nbr)
                        .any(|(nb, &val)| nb != b && val > m);
                    if !dominated {
                        let freq =
                            Hz::from_hz(low_hz.saturating_add((b as u64).saturating_mul(bw_hz)));
                        found_peaks.push(PeakSummary {
                            freq,
                            median_db: med,
                            max_db: m,
                            occupancy_fraction: bin_occ[b],
                        });
                    }
                }
            }
            found_peaks.sort_by(|a, b| b.max_db.total_cmp(&a.max_db));
            found_peaks.truncate(8);

            // Detect step frequency hops among non-steady strong peaks:
            // exclude any bin that stays > floor + 15 dB for >= 85% of sweeps (steady CW)
            // along with its narrowband spectral skirt.
            let steady_radius = ((1_500_000 / bw_hz.max(1)).clamp(2, 24)) as usize;
            let mut steady_mask = vec![false; num_bins];
            for (b, &high) in high_cnt.iter().enumerate() {
                if (high * 100 / sweeps.len()) >= 85 {
                    let lo = b.saturating_sub(steady_radius);
                    let hi = (b + steady_radius).min(num_bins - 1);
                    for s in &mut steady_mask[lo..=hi] {
                        *s = true;
                    }
                }
            }

            // Track the dominant non-steady carrier bin per sweep (requiring >= 20 dB above floor
            // and persistence >= 3 consecutive sweeps before and after the jump to reject brief bursts).
            let mut active_bin: Vec<Option<(usize, f32, u64)>> = Vec::with_capacity(sweeps.len());
            for row in &sweeps {
                let mut best: Option<(usize, f32)> = None;
                for (b, sample) in row.bins().iter().enumerate() {
                    if b >= num_bins || steady_mask[b] {
                        continue;
                    }
                    if let Some(v) = sample.as_finite_db()
                        && v > floor_db + 20.0
                        && best.is_none_or(|(_, bv)| v > bv)
                    {
                        best = Some((b, v));
                    }
                }
                active_bin
                    .push(best.map(|(b, v)| (b, v, row.timestamp().monotonic.as_ns() / 1_000_000)));
            }

            let min_hop_bins = ((1_250_000 / bw_hz.max(1)).clamp(4, 32)) as usize;
            let stable_tol_bins = ((350_000 / bw_hz.max(1)).clamp(1, 5)) as usize;
            let mut found_hops = Vec::new();
            for i in 3..active_bin.len().saturating_sub(3) {
                if let (Some((b_prev, _, _)), Some((b_curr, v_curr, t_curr))) =
                    (active_bin[i - 1], active_bin[i])
                    && b_prev.abs_diff(b_curr) >= min_hop_bins
                {
                    // Verify pre-hop stability (3 sweeps near b_prev) and post-hop stability (3 sweeps near b_curr).
                    let pre_stable = (i - 3..i).all(|k| {
                        active_bin[k]
                            .is_some_and(|(bk, _, _)| bk.abs_diff(b_prev) <= stable_tol_bins)
                    });
                    let post_stable = (i..i + 3).all(|k| {
                        active_bin[k]
                            .is_some_and(|(bk, _, _)| bk.abs_diff(b_curr) <= stable_tol_bins)
                    });
                    if pre_stable && post_stable {
                        found_hops.push(HopSummary {
                            from_freq: Hz::from_hz(
                                low_hz.saturating_add((b_prev as u64).saturating_mul(bw_hz)),
                            ),
                            to_freq: Hz::from_hz(
                                low_hz.saturating_add((b_curr as u64).saturating_mul(bw_hz)),
                            ),
                            at_ms: t_curr,
                            post_hop_db: v_curr,
                        });
                    }
                }
            }

            (found_peaks, found_hops)
        } else {
            (Vec::new(), Vec::new())
        };

        Self {
            source: timeline.source(),
            unit: timeline.calibration().power_unit(),
            range,
            bin_width,
            sweep_count: sweeps.len(),
            start_ms: start_ns.unwrap_or(0) / 1_000_000,
            end_ms: end_ns / 1_000_000,
            noise_floor_median_db,
            noise_floor_iqr_db,
            global_max_db: global_max,
            clipped_bins,
            missing_bins,
            gain_change_events,
            quarantined_non_monotonic: timeline.quarantined_non_monotonic_count(),
            gaps,
            peaks,
            hops,
        }
    }

    /// Format a crisp Swiss-grid tabular textual summary suitable for CLI receipts and non-visual parity.
    #[must_use]
    pub fn format_tabular(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "SEEFI SPECTRUM SUMMARY");
        let _ = writeln!(
            out,
            "================================================================"
        );
        let _ = writeln!(
            out,
            "SOURCE        {:12}  SENSOR_EVIDENCE  {}",
            self.source.badge(),
            if self.source.is_sensor_evidence() {
                "yes"
            } else {
                "no (synthetic fixture)"
            }
        );
        let _ = writeln!(out, "UNITS         {}", self.unit.display_label());
        if let (Some(r), Some(bw)) = (self.range, self.bin_width) {
            let _ = writeln!(
                out,
                "BAND          {} .. {}  (BIN {})",
                r.low(),
                r.high(),
                bw
            );
        }
        let _ = writeln!(
            out,
            "WINDOW        {:.3} s .. {:.3} s  (SWEEPS {}, GAPS {})",
            (self.start_ms as f64) / 1000.0,
            (self.end_ms as f64) / 1000.0,
            self.sweep_count,
            self.gaps.len()
        );
        if let (Some(med), Some(iqr), Some(gmax)) = (
            self.noise_floor_median_db,
            self.noise_floor_iqr_db,
            self.global_max_db,
        ) {
            let _ = writeln!(
                out,
                "LEVELS        FLOOR {:>7.2}  IQR {:>5.2}  MAX {:>7.2} {}",
                med,
                iqr,
                gmax,
                self.unit.display_label()
            );
        }
        let _ = writeln!(
            out,
            "QUALITY       CLIPPED {}  MISSING {}  GAIN_STEPS {}  QUARANTINED {}",
            self.clipped_bins,
            self.missing_bins,
            self.gain_change_events,
            self.quarantined_non_monotonic
        );

        if !self.gaps.is_empty() {
            let _ = writeln!(
                out,
                "----------------------------------------------------------------"
            );
            let _ = writeln!(
                out,
                "ACQUISITION GAPS (explicitly unmeasured, never filled as quiet)"
            );
            for g in &self.gaps {
                let _ = writeln!(
                    out,
                    "  {:>7.3} s .. {:>7.3} s  ({:>6.3} s)  {}",
                    (g.start_ms as f64) / 1000.0,
                    (g.end_ms as f64) / 1000.0,
                    (g.duration_ms as f64) / 1000.0,
                    g.reason.as_label()
                );
            }
        }

        if !self.peaks.is_empty() {
            let _ = writeln!(
                out,
                "----------------------------------------------------------------"
            );
            let _ = writeln!(out, "DETECTED SPECTRAL TRACKS / PEAKS");
            let _ = writeln!(
                out,
                "  {:>14}  {:>10}  {:>10}  {:>10}",
                "FREQUENCY", "MEDIAN", "MAX", "OCCUPANCY"
            );
            for p in &self.peaks {
                let _ = writeln!(
                    out,
                    "  {:>14}  {:>10.2}  {:>10.2}  {:>9.1}%",
                    p.freq.to_string(),
                    p.median_db,
                    p.max_db,
                    p.occupancy_fraction * 100.0
                );
            }
        }

        if !self.hops.is_empty() {
            let _ = writeln!(
                out,
                "----------------------------------------------------------------"
            );
            let _ = writeln!(out, "DETECTED FREQUENCY HOPS");
            for h in &self.hops {
                let _ = writeln!(
                    out,
                    "  t = {:>7.3} s : {} -> {}  (post-hop {:.2} {})",
                    (h.at_ms as f64) / 1000.0,
                    h.from_freq,
                    h.to_freq,
                    h.post_hop_db,
                    self.unit.display_label()
                );
            }
        }
        let _ = writeln!(
            out,
            "================================================================"
        );
        out
    }
}

/// Bins gathered per pass over the sweeps.
const BIN_BLOCK: usize = 32;

/// Nearest-rank quantile. Reorders `values`, which is much faster than sorting them.
fn quantile(values: &mut [f32], q: f64) -> Option<f32> {
    let last = values.len().checked_sub(1)?;
    let idx = (last as f64 * q).round() as usize;
    Some(
        *values
            .select_nth_unstable_by(idx.min(last), f32::total_cmp)
            .1,
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::WindowSummary;
    use crate::fixture::generate_canonical_v1;

    #[test]
    fn canonical_summary_recovers_exact_hop_weak_signal_and_gap() {
        let (spec, tl) = generate_canonical_v1().unwrap();
        let summary = WindowSummary::from_timeline(&tl);

        // Exact gap recovery
        assert_eq!(summary.gaps.len(), 1);
        assert_eq!(summary.gaps[0].start_ms, spec.gap_start_ms);
        assert_eq!(summary.gaps[0].end_ms, spec.gap_end_ms);

        // Exact hop recovery (within 1 bin width)
        assert_eq!(summary.hops.len(), 1);
        let hop = &summary.hops[0];
        assert_eq!(hop.at_ms, spec.hop_time_ms);
        assert!(hop.from_freq.as_hz().abs_diff(spec.hop_from_hz) <= spec.bin_width_hz);
        assert!(hop.to_freq.as_hz().abs_diff(spec.hop_to_hz) <= spec.bin_width_hz);

        // Weak signal at 2426 MHz must be present in detected peaks
        let found_weak = summary
            .peaks
            .iter()
            .any(|p| p.freq.as_hz().abs_diff(spec.weak_signal_hz) <= spec.bin_width_hz);
        assert!(found_weak, "expected weak signal track near 2426 MHz");

        // Tabular output includes mandatory provenance & unit labels
        let text = summary.format_tabular();
        assert!(text.contains("SYNTHETIC"));
        assert!(text.contains("dBFS (uncal)"));
        assert!(text.contains("FIXTURE GAP"));
    }
}
