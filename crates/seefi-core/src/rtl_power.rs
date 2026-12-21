//! Importer for `rtl_power` CSV sweeps from RTL-SDR receivers.
//!
//! The file looks like `hackrf_sweep` output but differs in ways that matter. These follow
//! `csv_dbm` and `frequency_range` in the `rtl_power` source:
//! - Bin `k` is centred on `Hz low + k * step`. HackRF rows are centred one bin higher.
//! - The last value of each row repeats the bin before it, so it is dropped.
//! - The step is often fractional, such as `9765.62`.
//! - Times are local, to the second, and rows are one *interval* apart (10 s by default).
//! - Levels are called dBm but have no calibration behind them. They are relative.
//! - The middle bin of each tuning is a copy of its neighbour, which hides the receiver's DC spike.

use crate::error::CoreError;
use crate::hackrf_sweep::parse_hackrf_datetime_ns;
use crate::provenance::SourceKind;
use crate::spectrum::{
    AcquisitionGap, AppendOutcome, BinSample, GapReason, SpectrumTimeline, SweepRow,
};
use crate::units::{
    CalibrationState, FrequencyRange, Hz, MonotonicNs, TimestampPair, TimestampProvenance,
};

/// Most bins times sweeps SeeFi will hold for one recording (about 0.5 GB).
pub const MAX_CELLS: u64 = 64_000_000;

/// What an `rtl_power` import found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RtlPowerStats {
    /// Rows read.
    pub rows: u64,
    /// Lines that could not be read.
    pub skipped_lines: u64,
    /// Sweeps built from the rows.
    pub sweeps: u64,
    /// Gaps marked where sweeps are missing.
    pub gaps: u64,
}

struct Row {
    wall_ns: i64,
    low_hz: u64,
    step_hz: f64,
    bins: Vec<BinSample>,
}

/// Evenly spaced bins with a whole-hertz width.
///
/// The width is the source step rounded up. Rounding to nearest would let bins drift or leave
/// holes. This way a few neighbouring source bins share a bin, and the stronger one is kept.
pub(crate) struct Grid {
    low_hz: f64,
    width_hz: u64,
    pub(crate) len: usize,
}

impl Grid {
    pub(crate) fn new(low_hz: f64, last_center_hz: f64, step_hz: f64) -> Result<Self, CoreError> {
        let bad = || CoreError::Format("invalid frequency span or bin width".to_owned());
        if !(low_hz >= 0.0 && last_center_hz >= low_hz && step_hz >= 0.5) {
            return Err(bad());
        }
        let width = (step_hz - 1e-6).ceil().max(1.0);
        let len = ((last_center_hz - low_hz) / width).round() + 1.0;
        if !len.is_finite() || len > MAX_CELLS as f64 {
            return Err(too_large());
        }
        Ok(Self {
            low_hz: low_hz.round(),
            width_hz: width as u64,
            len: len as usize,
        })
    }

    pub(crate) fn put(&self, bins: &mut [BinSample], freq_hz: f64, sample: BinSample) {
        let idx = ((freq_hz - self.low_hz) / self.width_hz as f64).round();
        if idx < 0.0 {
            return;
        }
        if let Some(slot) = bins.get_mut(idx as usize)
            && let Some(new) = sample.as_finite_db()
            && slot.as_finite_db().is_none_or(|old| new > old)
        {
            *slot = sample;
        }
    }

    pub(crate) fn row(&self, at_ns: u64, bins: Vec<BinSample>) -> Result<SweepRow, CoreError> {
        let low = self.low_hz as u64;
        SweepRow::try_new(
            TimestampPair {
                monotonic: MonotonicNs::new(at_ns),
                wall_utc: None,
                provenance: TimestampProvenance::DeviceClock,
            },
            FrequencyRange::try_new(
                Hz::from_hz(low),
                Hz::from_hz(low + self.width_hz * self.len as u64),
            )?,
            Hz::from_hz(self.width_hz),
            &CalibrationState::Uncalibrated,
            None,
            bins,
        )
    }
}

pub(crate) fn too_large() -> CoreError {
    CoreError::Format(format!(
        "recording is too large: more than {} million levels. Split it, or use wider bins",
        MAX_CELLS / 1_000_000
    ))
}

/// Read `rtl_power` CSV text as an uncalibrated replay.
pub fn import_rtl_power_csv(text: &str) -> Result<(SpectrumTimeline, RtlPowerStats), CoreError> {
    let mut stats = RtlPowerStats::default();
    let mut sweeps: Vec<Vec<Row>> = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(row) = parse_row(line) else {
            stats.skipped_lines += 1;
            continue;
        };
        stats.rows += 1;
        // A sweep is one pass over all tunings, so a repeated tuning starts the next one.
        match sweeps.last_mut() {
            Some(s) if s.iter().all(|r| r.low_hz != row.low_hz) && s[0].wall_ns == row.wall_ns => {
                s.push(row);
            }
            _ => sweeps.push(vec![row]),
        }
    }
    let rows = || sweeps.iter().flatten();
    let Some(first) = rows().next() else {
        return Err(CoreError::Format(
            "no valid rtl_power rows found".to_owned(),
        ));
    };
    let step = first.step_hz;
    if rows().any(|r| (r.step_hz - step).abs() > 0.02) {
        return Err(CoreError::Format(
            "bin width changes inside the file. Import each scan on its own".to_owned(),
        ));
    }
    let center = |r: &Row, k: usize| r.low_hz as f64 + k as f64 * step;
    let low = rows().map(|r| r.low_hz).min().unwrap_or(0) as f64;
    let last = rows()
        .map(|r| center(r, r.bins.len() - 1))
        .fold(low, f64::max);
    let grid = Grid::new(low, last, step)?;
    if grid.len as u64 * sweeps.len() as u64 > MAX_CELLS {
        return Err(too_large());
    }

    let origin = first.wall_ns;
    let times: Vec<i64> = sweeps.iter().map(|s| s[0].wall_ns - origin).collect();
    let mut steps: Vec<i64> = times
        .windows(2)
        .map(|w| w[1] - w[0])
        .filter(|d| *d > 0)
        .collect();
    steps.sort_unstable();
    // Times are whole seconds, so allow one second of jitter on top of a missed sweep.
    let max_step = steps
        .get(steps.len() / 2)
        .map_or(i64::MAX, |m| m * 3 / 2 + 1_000_000_000);

    let mut timeline = SpectrumTimeline::new(SourceKind::Replay, CalibrationState::Uncalibrated);
    let mut prev: Option<i64> = None;
    for (sweep, &t) in sweeps.iter().zip(&times) {
        if let Some(p) = prev
            && t - p > max_step
        {
            timeline.push_gap(AcquisitionGap::try_new(
                MonotonicNs::new(p as u64),
                MonotonicNs::new(t as u64),
                GapReason::StalledStream,
            )?);
            stats.gaps += 1;
        }
        let mut bins = vec![BinSample::Missing; grid.len];
        for r in sweep {
            for (k, &s) in r.bins.iter().enumerate() {
                grid.put(&mut bins, center(r, k), s);
            }
        }
        // A clock set backwards gives a negative time. Those sweeps cannot be placed.
        let Ok(at) = u64::try_from(t) else {
            stats.skipped_lines += sweep.len() as u64;
            continue;
        };
        if timeline.push_sweep(grid.row(at, bins)?)? == AppendOutcome::Appended {
            prev = Some(t);
            stats.sweeps += 1;
        }
    }
    Ok((timeline, stats))
}

fn parse_row(line: &str) -> Option<Row> {
    let mut parts = line.split(',').map(str::trim);
    let wall_ns = parse_hackrf_datetime_ns(parts.next()?, parts.next()?)?;
    let low_hz = parts.next()?.parse::<u64>().ok()?;
    let high_hz = parts.next()?.parse::<u64>().ok()?;
    let step_hz = parts.next()?.parse::<f64>().ok()?;
    let _samples = parts.next()?.parse::<u64>().ok()?;
    if high_hz <= low_hz || !step_hz.is_finite() || step_hz < 0.5 {
        return None;
    }
    let mut bins: Vec<BinSample> = parts
        .filter(|t| !t.is_empty())
        .map(|t| match t.parse::<f32>() {
            Ok(v) if v.is_finite() => BinSample::Value(v),
            _ => BinSample::Missing,
        })
        .collect();
    let expected = (((high_hz - low_hz) as f64 / step_hz).round() as usize).max(1);
    // Cropped scans can print one bin more or less than the span suggests.
    if bins.len() + 1 < expected {
        return None; // cut off mid-line
    }
    bins.truncate(expected);
    (!bins.is_empty()).then_some(Row {
        wall_ns,
        low_hz,
        step_hz,
        bins,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::import_rtl_power_csv;
    use crate::spectrum::{BinSample, SweepRow, TimelineEntry};
    use std::fmt::Write;

    /// Print one row the way `csv_dbm` does, with a tone in the bin nearest `tone_hz`.
    fn row(time: &str, freq: i64, rate: f64, bins: usize, tone_hz: f64) -> String {
        let step = rate / bins as f64;
        let bw2 = (rate / 2.0) as i64;
        let mut s = format!(
            "2026-12-21, {time}, {}, {}, {step:.2}, 1, ",
            freq - bw2,
            freq + bw2
        );
        let level = |i: usize| {
            let f = freq as f64 + (i as f64 - bins as f64 / 2.0) * step;
            if (f - tone_hz).abs() <= step / 2.0 {
                -12.5
            } else {
                -48.0
            }
        };
        for i in 0..bins {
            write!(s, "{:.2}, ", level(i)).unwrap();
        }
        writeln!(s, "{:.2}", level(bins - 1)).unwrap();
        s
    }

    fn sweeps(tl: &crate::spectrum::SpectrumTimeline) -> Vec<&SweepRow> {
        tl.entries()
            .iter()
            .filter_map(|e| match e {
                TimelineEntry::Sweep(r) => Some(r),
                TimelineEntry::Gap(_) => None,
            })
            .collect()
    }

    #[test]
    fn known_tone_stays_on_frequency_across_a_wide_scan_with_a_fractional_step() {
        // 40 tunings of 2.5 MHz at 9765.625 Hz. A rounded step would drift by about 1.5 kHz here,
        // and by many bins if the width were rounded down.
        for tone in [100_300_000.0, 150_000_000.0, 199_123_456.0] {
            let csv: String = (0..40)
                .map(|i| {
                    row(
                        "10:00:00",
                        101_250_000 + i * 2_500_000,
                        2_500_000.0,
                        256,
                        tone,
                    )
                })
                .collect();
            let (tl, stats) = import_rtl_power_csv(&csv).unwrap();
            assert_eq!((stats.rows, stats.sweeps, stats.skipped_lines), (40, 1, 0));
            let r = sweeps(&tl)[0];
            assert_eq!(
                r.quality().missing_bins,
                0,
                "regridding must not leave holes"
            );
            let w = r.bin_width().as_hz() as f64;
            for (i, b) in r.bins().iter().enumerate() {
                if *b == BinSample::Value(-12.5) {
                    let f = r.range().low().as_hz() as f64 + i as f64 * w;
                    assert!((f - tone).abs() <= w * 1.01, "tone {tone} shown at {f}");
                }
            }
            assert!(r.bins().contains(&BinSample::Value(-12.5)));
        }
    }

    #[test]
    fn repeated_last_value_is_dropped_and_missing_data_stays_missing() {
        let csv = "2026-12-21, 10:00:00, 100000000, 100004000, 1000.00, 9, -1, -inf, -3, -4, -4\n";
        let (tl, _) = import_rtl_power_csv(csv).unwrap();
        let v = BinSample::Value;
        assert_eq!(
            sweeps(&tl)[0].bins(),
            [v(-1.0), BinSample::Missing, v(-3.0), v(-4.0)]
        );
    }

    #[test]
    fn gaps_follow_the_scan_interval() {
        let at = |t: &str| row(t, 100_000_000, 1_000_000.0, 8, 0.0);
        let csv: String = [
            "10:00:00", "10:00:10", "10:00:20", "10:00:31", "10:01:01", "10:01:11",
        ]
        .map(at)
        .concat();
        let (tl, stats) = import_rtl_power_csv(&csv).unwrap();
        assert_eq!((stats.sweeps, stats.gaps), (6, 1));
        assert!(
            matches!(tl.entries()[4], TimelineEntry::Gap(g) if g.duration_ns() == 30_000_000_000)
        );
    }

    #[test]
    fn a_lost_tuning_is_missing_and_damaged_input_is_reported() {
        let a = |t: &str| row(t, 100_500_000, 1_000_000.0, 8, 0.0);
        let b = |t: &str| row(t, 101_500_000, 1_000_000.0, 8, 0.0);
        let csv = [
            a("10:00:00"),
            b("10:00:00"),
            a("10:00:10"),
            a("10:00:20"),
            b("10:00:20"),
        ]
        .concat()
            + "2026-12-21, 10:00:30, 100000000, 101000000, 125000.00, 1, -4";
        let (tl, stats) = import_rtl_power_csv(&csv).unwrap();
        let missing: Vec<u32> = sweeps(&tl)
            .iter()
            .map(|r| r.quality().missing_bins)
            .collect();
        assert_eq!(missing, [0, 8, 0]);
        assert_eq!(stats.skipped_lines, 1);

        assert!(import_rtl_power_csv("not,a,scan\n").is_err());
        let huge = "2026-12-21, 10:00:00, 0, 9000000000000, 1.00, 1, -4\n";
        assert!(import_rtl_power_csv(huge).is_err());
        let far = "2026-12-21, 10:00:00, 0, 2, 1.00, 1, -4, -4\n\
                   2026-12-21, 10:00:00, 9000000000000, 9000000000002, 1.00, 1, -4, -4\n";
        assert!(
            import_rtl_power_csv(far)
                .unwrap_err()
                .to_string()
                .contains("too large")
        );
    }
}
