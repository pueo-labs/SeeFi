//! Hardened one-way importer for vendor `hackrf_sweep` CSV aggregate output.
//!
//! Addresses the verified upstream wire quirks documented in `docs/foundations/02` and `09`:
//! - `hackrf_sweep` prints `num_fft_bins` in column 6 while emitting `num_fft_bins / 4` dB bins.
//! - Interleaved 5 MHz quarter-bands arrive out of frequency order (`2400-2405`, `2410-2415`,
//!   then `2405-2410`, `2415-2420`); naive `hz_low < prev_hz_low` sweep splitting breaks every sweep.
//! - Mid-sweep timestamp drift and dropped sub-bands are handled sparsely (`BinSample::Missing`),
//!   never crashing or filling dropouts with `0.0`.
//! - Output bin `i` is FFT bin `1 + 5N/8 + i`, centered at `hz_low + (i + 1) * width`, so ranges
//!   are shifted up one bin. SeeFi places bin `i` at `range.low() + i * width` everywhere.
//! - Timestamps are the computer's local time without a zone, so only elapsed time is kept.
//! - Imported sweeps are always marked `SourceKind::Replay` + `CalibrationState::Uncalibrated`
//!   (`PowerUnit::UncalibratedDbfsRel`), never `dBm`.

use std::collections::BTreeMap;

use crate::error::CoreError;
use crate::provenance::SourceKind;
use crate::spectrum::{AcquisitionGap, BinSample, GapReason, SpectrumTimeline, SweepRow};
use crate::units::{
    CalibrationState, FrequencyRange, Hz, MonotonicNs, TimestampPair, TimestampProvenance,
};

/// Configuration for assembling `hackrf_sweep` CSV lines into unified `SpectrumTimeline` sweeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HackRfSweepImportConfig {
    /// Inter-sweep gap threshold in nanoseconds; exceeding this emits `GapReason::StalledStream`.
    pub stall_gap_threshold_ns: u64,
}

impl Default for HackRfSweepImportConfig {
    fn default() -> Self {
        Self {
            // Default: treat > 2.0 s between assembled sweeps as an explicit stream stall gap.
            stall_gap_threshold_ns: 2_000_000_000,
        }
    }
}

/// Statistics produced alongside an imported `SpectrumTimeline`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HackRfImportStats {
    /// Number of valid CSV sub-band records parsed.
    pub csv_records_parsed: u64,
    /// Number of malformed/blank lines skipped safely.
    pub malformed_lines_skipped: u64,
    /// Number of assembled wideband sweeps emitted.
    pub sweeps_assembled: u64,
    /// Number of explicit stall gaps inserted.
    pub stall_gaps_inserted: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct CsvChunk {
    /// Local wall time. Only differences between rows are meaningful.
    pub(crate) wall_local_ns: i64,
    /// Center frequency of the first bin.
    pub(crate) hz_low: u64,
    pub(crate) hz_high: u64,
    pub(crate) bin_width_hz: u64,
    pub(crate) bins: Vec<BinSample>,
}

pub(crate) fn parse_csv_line_public(line: &str) -> Option<CsvChunk> {
    parse_csv_line(line)
}

/// Parse vendor `hackrf_sweep` CSV text into a strictly uncalibrated `Replay` timeline.
pub fn import_hackrf_sweep_csv(
    csv_text: &str,
    config: HackRfSweepImportConfig,
) -> Result<(SpectrumTimeline, HackRfImportStats), CoreError> {
    let mut stats = HackRfImportStats::default();
    let mut chunks = Vec::new();

    for raw_line in csv_text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        match parse_csv_line(line) {
            Some(chunk) => {
                stats.csv_records_parsed += 1;
                chunks.push(chunk);
            }
            None => {
                stats.malformed_lines_skipped += 1;
            }
        }
    }

    if chunks.is_empty() {
        return Err(CoreError::Format(
            "no valid hackrf_sweep CSV rows found".to_owned(),
        ));
    }

    // Group chunks into sweeps by detecting when a previously seen `hz_low` repeats
    // (this cleanly handles interleaved 5 MHz quarter-band ordering without splitting on
    // `hz_low < prev_hz_low`!).
    let mut sweeps_raw: Vec<Vec<CsvChunk>> = Vec::new();
    let mut current_map: BTreeMap<u64, CsvChunk> = BTreeMap::new();

    for chunk in chunks {
        if current_map.contains_key(&chunk.hz_low) {
            sweeps_raw.push(current_map.into_values().collect());
            current_map = BTreeMap::new();
        }
        current_map.insert(chunk.hz_low, chunk);
    }
    if !current_map.is_empty() {
        sweeps_raw.push(current_map.into_values().collect());
    }

    // Establish global frequency bounds and bin width across the session so dropped
    // sub-bands in any individual sweep appear honestly as `BinSample::Missing`.
    let mut global_low = u64::MAX;
    let mut global_high = 0u64;
    let mut ref_bin_width = 0u64;
    for sweep in &sweeps_raw {
        for ch in sweep {
            global_low = global_low.min(ch.hz_low);
            global_high = global_high.max(ch.hz_high);
            if ref_bin_width == 0 && ch.bin_width_hz > 0 {
                ref_bin_width = ch.bin_width_hz;
            }
        }
    }
    if ref_bin_width == 0 || global_low >= global_high {
        return Err(CoreError::Format(
            "invalid frequency span or bin width in hackrf_sweep CSV".to_owned(),
        ));
    }

    let total_span = global_high - global_low;
    let total_bins = ((total_span + ref_bin_width / 2) / ref_bin_width).max(1) as usize;
    let range = FrequencyRange::try_new(Hz::from_hz(global_low), Hz::from_hz(global_high))?;
    let cal = CalibrationState::Uncalibrated;
    let mut timeline = SpectrumTimeline::new(SourceKind::Replay, cal.clone());

    let origin_wall_ns = sweeps_raw[0]
        .iter()
        .map(|c| c.wall_local_ns)
        .min()
        .unwrap_or(0);
    let mut prev_mono_ns: Option<u64> = None;

    for sweep in sweeps_raw {
        let sweep_wall_ns = sweep
            .iter()
            .map(|c| c.wall_local_ns)
            .min()
            .unwrap_or(origin_wall_ns);
        let rel_ns = sweep_wall_ns.saturating_sub(origin_wall_ns).max(0) as u64;

        if let Some(prev) = prev_mono_ns
            && rel_ns > prev
        {
            let dt = rel_ns - prev;
            if dt > config.stall_gap_threshold_ns {
                let gap = AcquisitionGap::try_new(
                    MonotonicNs::new(prev),
                    MonotonicNs::new(rel_ns),
                    GapReason::StalledStream,
                )?;
                timeline.push_gap(gap);
                stats.stall_gaps_inserted += 1;
            }
        }

        let mut unified = vec![BinSample::Missing; total_bins];
        for ch in sweep {
            let offset_hz = ch.hz_low.saturating_sub(global_low);
            let start_idx = ((offset_hz + ref_bin_width / 2) / ref_bin_width) as usize;
            for (k, &sample) in ch.bins.iter().enumerate() {
                let idx = start_idx + k;
                if idx < unified.len() {
                    unified[idx] = sample;
                }
            }
        }

        let row = SweepRow::try_new(
            TimestampPair {
                monotonic: MonotonicNs::new(rel_ns),
                wall_utc: None,
                provenance: TimestampProvenance::DeviceClock,
            },
            range,
            Hz::from_hz(ref_bin_width),
            &cal,
            None,
            unified,
        )?;
        let outcome = timeline.push_sweep(row)?;
        if outcome == crate::spectrum::AppendOutcome::Appended {
            prev_mono_ns = Some(rel_ns);
            stats.sweeps_assembled += 1;
        }
    }

    Ok((timeline, stats))
}

fn parse_csv_line(line: &str) -> Option<CsvChunk> {
    let mut parts = line.split(',').map(str::trim);
    let date_str = parts.next()?;
    let time_str = parts.next()?;
    let hz_low = parts.next()?.parse::<u64>().ok()?;
    let hz_high = parts.next()?.parse::<u64>().ok()?;
    let bin_width_f = parts.next()?.parse::<f64>().ok()?;
    let _num_samples_fft = parts.next()?.parse::<u64>().ok()?;

    if !bin_width_f.is_finite() || bin_width_f <= 0.0 || hz_low >= hz_high {
        return None;
    }
    let bin_width_hz = bin_width_f.round() as u64;
    if bin_width_hz == 0 {
        return None;
    }

    let wall_local_ns = parse_hackrf_datetime_ns(date_str, time_str)?;

    let mut bins = Vec::new();
    for tok in parts {
        if tok.is_empty() {
            continue;
        }
        match tok.parse::<f32>() {
            Ok(v) if v.is_finite() => bins.push(BinSample::Value(v)),
            _ => bins.push(BinSample::Missing),
        }
    }
    if bins.is_empty() {
        return None;
    }

    Some(CsvChunk {
        wall_local_ns,
        hz_low: hz_low.checked_add(bin_width_hz)?,
        hz_high: hz_high.checked_add(bin_width_hz)?,
        bin_width_hz,
        bins,
    })
}

/// Parse `YYYY-MM-DD` and `HH:MM:SS(.ffffff)` into nanoseconds since 1970-01-01 local time.
pub(crate) fn parse_hackrf_datetime_ns(date_str: &str, time_str: &str) -> Option<i64> {
    let mut d = date_str.split('-');
    let year = d.next()?.parse::<i64>().ok()?;
    let month = d.next()?.parse::<u32>().ok()?;
    let day = d.next()?.parse::<u32>().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }

    let mut t = time_str.split(':');
    let hour = t.next()?.parse::<i64>().ok()?;
    let min = t.next()?.parse::<i64>().ok()?;
    let sec_part = t.next()?;
    let (sec, frac_ns) = match sec_part.split_once('.') {
        Some((s, frac)) => {
            let sec_v = s.parse::<i64>().ok()?;
            let mut frac_digits = frac.chars().take(9).collect::<String>();
            while frac_digits.len() < 9 {
                frac_digits.push('0');
            }
            let ns = frac_digits.parse::<i64>().ok()?;
            (sec_v, ns)
        }
        None => (sec_part.parse::<i64>().ok()?, 0),
    };

    if !(0..=23).contains(&hour) || !(0..=59).contains(&min) || !(0..=60).contains(&sec) {
        return None;
    }

    let days = days_from_civil(year, month, day);
    let total_secs = days
        .checked_mul(86_400)?
        .checked_add(hour * 3_600 + min * 60 + sec)?;
    total_secs.checked_mul(1_000_000_000)?.checked_add(frac_ns)
}

/// Howard Hinnant's civil-from-days inverse (exact proleptic Gregorian days since 1970-01-01).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::{HackRfSweepImportConfig, import_hackrf_sweep_csv};
    use crate::provenance::SourceKind;
    use crate::spectrum::{BinSample, GapReason, TimelineEntry};
    use crate::units::PowerUnit;

    #[test]
    fn reassembles_interleaved_quarter_bands_handles_dropped_bins_and_stall_gaps() {
        // Simulates real hackrf_sweep interleaved 5 MHz sub-bands (2400-2405, 2410-2415,
        // then 2405-2410, 2415-2420), mid-sweep timestamp drift, a dropped sub-band in
        // sweep 2, and a 3.5-second stall before sweep 3.
        let sample_csv = "\
2026-12-15, 10:00:00.000000, 2400000000, 2405000000, 1000000.00, 20, -85.0, -84.0, -83.0, -82.0, -81.0
2026-12-15, 10:00:00.000000, 2410000000, 2415000000, 1000000.00, 20, -75.0, -74.0, -40.0, -72.0, -71.0
2026-12-15, 10:00:00.050000, 2405000000, 2410000000, 1000000.00, 20, -80.0, -79.0, -78.0, -77.0, -76.0
2026-12-15, 10:00:00.050000, 2415000000, 2420000000, 1000000.00, 20, -70.0, -69.0, -68.0, -67.0, -66.0
2026-12-15, 10:00:00.200000, 2400000000, 2405000000, 1000000.00, 20, -86.0, -85.0, -84.0, -83.0, -82.0
2026-12-15, 10:00:00.200000, 2410000000, 2415000000, 1000000.00, 20, -76.0, -75.0, -41.0, -73.0, -72.0
2026-12-15, 10:00:03.700000, 2400000000, 2405000000, 1000000.00, 20, -85.5, -84.5, -83.5, -82.5, -81.5
";

        let (tl, stats) =
            import_hackrf_sweep_csv(sample_csv, HackRfSweepImportConfig::default()).unwrap();
        assert_eq!(tl.source(), SourceKind::Replay);
        assert_eq!(stats.sweeps_assembled, 3);
        assert_eq!(stats.stall_gaps_inserted, 1);
        assert_eq!(tl.entries().len(), 4); // sweep 1, sweep 2, stall gap, sweep 3

        // Sweep 1 must have all 20 bins populated in sorted frequency order, with -40.0 at bin 12,
        // which the vendor's FFT layout centers at 2413 MHz.
        match &tl.entries()[0] {
            TimelineEntry::Sweep(row) => {
                assert_eq!(row.unit(), PowerUnit::UncalibratedDbfsRel);
                assert_eq!(row.bins().len(), 20);
                assert_eq!(row.quality().missing_bins, 0);
                assert_eq!(row.bins()[12], BinSample::Value(-40.0));
                assert_eq!(row.range().low().as_mhz_f64(), 2401.0);
                assert!(row.timestamp().wall_utc.is_none());
                assert_eq!(row.bins()[5], BinSample::Value(-80.0));
            }
            TimelineEntry::Gap(_) => panic!("expected sweep 1"),
        }

        // Sweep 2 dropped 2405-2410 and 2415-2420 -> 10 explicit Missing bins, never 0.0.
        match &tl.entries()[1] {
            TimelineEntry::Sweep(row) => {
                assert_eq!(row.quality().missing_bins, 10);
                assert_eq!(row.bins()[5], BinSample::Missing);
            }
            TimelineEntry::Gap(_) => panic!("expected sweep 2"),
        }

        // Entry 2 is the 3.5s stall gap.
        match &tl.entries()[2] {
            TimelineEntry::Gap(gap) => {
                assert_eq!(gap.reason(), GapReason::StalledStream);
                assert_eq!(gap.duration_ns(), 3_500_000_000);
            }
            TimelineEntry::Sweep(_) => panic!("expected stall gap"),
        }
    }
}
