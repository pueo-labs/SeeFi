//! Row navigation for the fixed, uncalibrated Case 001 recording only.

use seefi_core::spectrum::{BinSample, SpectrumTimeline, TimelineEntry};

const THRESHOLD: f32 = -75.0;
const MAX_ROWS: usize = 321;
pub(super) const MAX_BINS: usize = 704;

pub(super) struct Row {
    pub ms: u64,
    pub hz: Option<u64>,
    pub gap_until: Option<u64>,
    pub label: String,
    pub detail: String,
    pub changed: bool,
}

#[derive(Clone, Copy)]
struct Count {
    above: usize,
    total: usize,
}

impl Count {
    fn percent(self) -> f64 {
        100.0 * self.above as f64 / self.total as f64
    }
}

// Every line has a timestamp, a flag, a gap limit and two plain text fields.
// No recording strings, guesses about a source or future rows enter the list.
pub(super) fn rows(timeline: &SpectrumTimeline, until: u64, bin: usize) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut previous: Option<Count> = None;
    for entry in timeline.entries().iter().take(MAX_ROWS) {
        match entry {
            TimelineEntry::Gap(gap) => {
                let ms = gap.start().as_ns() / 1_000_000;
                if ms > until {
                    break;
                }
                let end = gap.end().as_ns() / 1_000_000;
                let label = if end <= until {
                    format!("Gap from {ms} to {end} ms")
                } else {
                    format!("Gap from {ms} ms through this scene")
                };
                rows.push(Row {
                    ms,
                    hz: None,
                    gap_until: Some(end.min(until)),
                    label,
                    detail: "No sweeps. Power is unknown across the band.".into(),
                    changed: true,
                });
                previous = None;
            }
            TimelineEntry::Sweep(sweep) => {
                let ms = sweep.timestamp().monotonic.as_ns() / 1_000_000;
                if ms > until {
                    break;
                }
                let bins = sweep.bins();
                if bins.is_empty() || bins.len() > MAX_BINS {
                    break;
                }
                let mut above = 0;
                let mut missing = 0;
                let mut clipped = 0;
                let mut peak = None;
                for (i, cell) in bins.iter().enumerate() {
                    match *cell {
                        BinSample::Missing => missing += 1,
                        BinSample::Clipped(_) => clipped += 1,
                        BinSample::Value(v) => {
                            above += usize::from(v >= THRESHOLD);
                            if peak.is_none_or(|(_, best)| v > best) {
                                peak = Some((i, v));
                            }
                        }
                    }
                }
                let total = bins.len() - missing - clipped;
                let count = (missing + clipped == 0).then_some(Count { above, total });
                let (changed, comparison) = match (previous, count) {
                    (Some(before), Some(now)) => {
                        let delta = now.percent() - before.percent();
                        (
                            delta.abs() >= 10.0,
                            format!(
                                "Previous sweep {} of {}. Change {delta:+.1} percentage points.",
                                before.above, before.total
                            ),
                        )
                    }
                    _ if rows.is_empty() => (true, "First sweep.".to_owned()),
                    _ => (true, "No comparison across incomplete coverage.".to_owned()),
                };
                previous = count;
                let chosen = if bin == 0 {
                    peak.map(|(i, _)| i)
                } else {
                    Some(bin - 1)
                };
                let mut hz = None;
                let mut cell = "No complete cell selected.".to_owned();
                if let Some(i) = chosen
                    && let Some(sample) = bins.get(i)
                {
                    let step = sweep.bin_width().as_hz();
                    let low = sweep.range().low().as_hz() + i as u64 * step;
                    let unit = sweep.unit().display_label();
                    let value = match sample {
                        BinSample::Value(v) => {
                            hz = Some(low + step / 2);
                            format!("{v:.2} {unit}")
                        }
                        BinSample::Clipped(_) => "clipped".into(),
                        BinSample::Missing => "missing".into(),
                    };
                    cell = format!("Bin {} from {low} to {} Hz, {value}.", i + 1, low + step);
                }
                rows.push(Row {
                    ms,
                    hz,
                    gap_until: None,
                    changed,
                    label: format!(
                        "{ms} ms, {above} of {total} valid bins above or at {THRESHOLD} dBFS"
                    ),
                    detail: format!("{missing} missing, {clipped} clipped. {comparison} {cell}"),
                });
            }
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use seefi_core::error::CoreError;
    use seefi_core::provenance::SourceKind;
    use seefi_core::spectrum::{AcquisitionGap, GapReason, SweepRow};
    use seefi_core::units::{
        CalibrationState, FrequencyRange, Hz, MonotonicNs, TimestampPair, TimestampProvenance,
    };

    #[test]
    fn bursts_quiet_gap_and_incomplete_rows_stay_distinct() -> Result<(), CoreError> {
        let cal = CalibrationState::Uncalibrated;
        let mut t = SpectrumTimeline::new(SourceKind::Synthetic, cal.clone());
        let range = FrequencyRange::try_new(Hz::from_hz(1000), Hz::from_hz(1200))?;
        let quiet = BinSample::Value(-92.0);
        let burst = BinSample::Value(-62.0);
        for (ms, cell) in [
            (0, quiet),
            (500, burst),
            (1000, quiet),
            (1500, quiet),
            (3000, burst),
            (3500, BinSample::Missing),
            (4000, BinSample::Clipped(-50.0)),
        ] {
            if ms == 3000 {
                t.push_gap(AcquisitionGap::try_new(
                    MonotonicNs::from_ms(2000),
                    MonotonicNs::from_ms(3000),
                    GapReason::IntentionalFixture,
                )?);
            }
            t.push_sweep(SweepRow::try_new(
                TimestampPair {
                    monotonic: MonotonicNs::from_ms(ms),
                    wall_utc: None,
                    provenance: TimestampProvenance::SyntheticDeterministic,
                },
                range,
                Hz::from_hz(100),
                &cal,
                None,
                vec![quiet, cell],
            )?)?;
        }
        let events = rows(&t, 4000, 2);
        assert_eq!(events.len(), 8);
        assert_eq!(events[1].hz, Some(1150));
        assert!(events[1].detail.contains("+50.0"));
        assert!(events[2].detail.contains("-50.0"));
        assert!(!events[3].changed);
        assert!(events[3].label.contains("0 of 2"));
        assert_eq!(events[4].hz, None);
        assert!(events[4].label.contains("Gap from 2000 to 3000"));
        assert!(events[5].changed && events[5].detail.contains("No comparison"));
        assert!(events[6].detail.contains("1 missing"));
        assert!(events[7].detail.contains("1 clipped"));
        assert!(events[6..].iter().all(|row| row.hz.is_none()));
        let partial = rows(&t, 2500, 0);
        assert_eq!(partial.len(), 5);
        assert!(!partial[4].label.contains("3000"));
        assert_eq!(partial[1].hz, Some(1150));
        Ok(())
    }

    #[test]
    fn only_movie_night_accepts_cell_navigation() {
        use super::super::exports::*;
        assert_eq!(seefi_example(), 1);
        assert_eq!(seefi_case_rows(), 0);
        assert_eq!(seefi_case_start(), 1);
        assert_eq!(seefi_case_rows(), 1);
        seefi_seek(4500.0);
        assert_eq!(seefi_case_cell(169, 0, 0), 0);
        assert_eq!(seefi_case_cell(1, 705, 0), 0);
        assert_eq!(seefi_case_return(), -1.0);
        assert_eq!(seefi_case_cell(1, 704, 0), 1);
        assert_eq!(seefi_case_cell(2, 0, 0), 1);
        assert_eq!(seefi_case_return(), 4500.0);
        assert_eq!(seefi_case_return(), -1.0);
        assert_eq!(seefi_case_cell(1, 1, 0), 1);
        assert_eq!(seefi_example(), 1);
        assert_eq!(seefi_case_return(), -1.0);
        assert_eq!(seefi_case_cell(1, 1, 1), 0);
    }
}
