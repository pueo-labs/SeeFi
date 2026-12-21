//! Gate G3 measurements from recorded HackRF sweeps (Issue #2).
//!
//! These functions read recorded aggregate sweeps. They never touch a radio, and a synthetic
//! or imported recording can only produce a rehearsal, never a pass.

use crate::error::CoreError;
use crate::provenance::{GainConfig, SourceKind};
use crate::spectrum::{BinSample, GapReason, SpectrumTimeline, SweepRow, TimelineEntry};

/// A carrier must stand this far above the median bin before its frequency or level is used.
pub const MIN_CW_SNR_DB: f32 = 10.0;

/// Center frequency of bin `index`.
///
/// The importer has already applied the vendor's one-bin offset.
#[must_use]
pub fn bin_center_hz(row: &SweepRow, index: usize) -> f64 {
    row.range().low().as_hz() as f64 + index as f64 * row.bin_width().as_hz() as f64
}

fn sweeps(tl: &SpectrumTimeline) -> impl Iterator<Item = &SweepRow> {
    tl.entries().iter().filter_map(|e| match e {
        TimelineEntry::Sweep(row) => Some(row),
        TimelineEntry::Gap(_) => None,
    })
}

fn median(vals: &mut [f64]) -> Option<f64> {
    vals.sort_by(f64::total_cmp);
    let n = vals.len();
    let hi = *vals.get(n / 2)?;
    Some(if n % 2 == 1 {
        hi
    } else {
        0.5 * (hi + vals[n / 2 - 1])
    })
}

struct Peak {
    index: usize,
    level_db: f32,
    snr_db: f32,
    clipped: bool,
}

/// Strongest bin among those `keep` accepts, with its height over the whole sweep's median.
fn find_peak(row: &SweepRow, keep: impl Fn(usize) -> bool) -> Option<Peak> {
    let mut levels: Vec<f64> = row
        .bins()
        .iter()
        .filter_map(|b| b.as_finite_db().map(f64::from))
        .collect();
    let floor = median(&mut levels)? as f32;
    let (index, level_db) = row
        .bins()
        .iter()
        .enumerate()
        .filter(|(i, _)| keep(*i))
        .filter_map(|(i, b)| b.as_finite_db().map(|v| (i, v)))
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    Some(Peak {
        index,
        level_db,
        snr_db: level_db - floor,
        clipped: matches!(row.bins()[index], BinSample::Clipped(_)),
    })
}

/// Frequency accuracy of one recorded, attenuated CW source.
#[derive(Debug, Clone, PartialEq)]
pub struct CwReport {
    /// Provenance of the recording.
    pub source: SourceKind,
    /// Bin width in Hz.
    pub bin_width_hz: u64,
    /// Sweeps examined.
    pub sweeps: usize,
    /// Sweeps where the strongest bin was a usable carrier.
    pub usable: usize,
    /// Usable sweeps whose strongest bin was within one bin width of the reference.
    pub within_one_bin: usize,
    /// Median offset of the strongest bin from the reference, in Hz.
    pub median_offset_hz: f64,
    /// Largest absolute offset, in Hz.
    pub worst_offset_hz: f64,
    /// Median height of the carrier above the median bin, in dB.
    pub median_snr_db: f64,
    /// Sweeps where the carrier bin was clipped.
    pub clipped: usize,
}

impl CwReport {
    /// Every sweep saw an unclipped carrier within one bin of the reference.
    #[must_use]
    pub const fn within_tolerance(&self) -> bool {
        self.sweeps > 0 && self.within_one_bin == self.sweeps && self.clipped == 0
    }
}

/// Compare the strongest bin of every sweep with a known CW frequency.
///
/// The whole sweep is searched, not just the expected area, so a spur or image stronger than the
/// carrier is reported as an error instead of being hidden.
pub fn measure_cw(tl: &SpectrumTimeline, cw_hz: f64) -> Result<CwReport, CoreError> {
    let first = sweeps(tl)
        .next()
        .ok_or_else(|| CoreError::Format("recording contains no sweeps".to_owned()))?;
    let (low, high) = (
        first.range().low().as_hz() as f64,
        first.range().high().as_hz() as f64,
    );
    if !(low..=high).contains(&cw_hz) {
        return Err(CoreError::Format(format!(
            "CW reference {:.6} MHz is outside the recorded span {:.3}..{:.3} MHz",
            cw_hz / 1e6,
            low / 1e6,
            high / 1e6
        )));
    }
    let width = first.bin_width().as_hz();
    let (mut total, mut clipped, mut within) = (0, 0, 0);
    let (mut offsets, mut snrs) = (Vec::new(), Vec::new());
    for row in sweeps(tl) {
        total += 1;
        let Some(peak) = find_peak(row, |_| true).filter(|p| p.snr_db >= MIN_CW_SNR_DB) else {
            continue;
        };
        let offset = bin_center_hz(row, peak.index) - cw_hz;
        within += usize::from(offset.abs() <= width as f64);
        clipped += usize::from(peak.clipped);
        offsets.push(offset);
        snrs.push(f64::from(peak.snr_db));
    }
    Ok(CwReport {
        source: tl.source(),
        bin_width_hz: width,
        sweeps: total,
        usable: offsets.len(),
        within_one_bin: within,
        worst_offset_hz: offsets.iter().fold(0.0, |m: f64, o| m.max(o.abs())),
        median_offset_hz: median(&mut offsets).unwrap_or(f64::NAN),
        median_snr_db: median(&mut snrs).unwrap_or(f64::NAN),
        clipped,
    })
}

/// One step of an attenuator sweep.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LinearityPoint {
    /// Relative input level in dB, set by the external attenuator.
    pub input_db: f64,
    /// Median measured carrier level.
    pub measured_db: f64,
    /// Median carrier height above the median bin.
    pub snr_db: f64,
    /// Whether the point entered the fit (unclipped and clear of the noise floor).
    pub in_fit: bool,
    /// Measured level minus the fitted line. Reported for excluded points too.
    pub residual_db: f64,
}

/// Stepped linearity table with a least-squares line.
#[derive(Debug, Clone, PartialEq)]
pub struct LinearityReport {
    /// Weakest provenance among the recordings.
    pub source: SourceKind,
    /// Points sorted by input level.
    pub points: Vec<LinearityPoint>,
    /// Output dB per input dB. An ideal receiver reads 1.0.
    pub slope: f64,
    /// Largest absolute residual among fitted points.
    pub worst_residual_db: f64,
}

/// Fit measured carrier level against known input steps recorded at one fixed gain.
pub fn measure_linearity(
    recordings: &[(f64, SpectrumTimeline)],
    cw_hz: f64,
) -> Result<LinearityReport, CoreError> {
    let mut gain: Option<Option<GainConfig>> = None;
    let mut source = SourceKind::Live;
    let mut points = Vec::with_capacity(recordings.len());
    for (input_db, tl) in recordings {
        if tl.source() != SourceKind::Live {
            source = tl.source();
        }
        let (mut levels, mut snrs, mut clipped) = (Vec::new(), Vec::new(), false);
        for row in sweeps(tl) {
            if *gain.get_or_insert(row.gain()) != row.gain() {
                return Err(CoreError::Format(
                    "receiver gain differs between recordings; a linearity table needs one gain"
                        .to_owned(),
                ));
            }
            let reach = 2.0 * row.bin_width().as_hz() as f64;
            let near = |i| (bin_center_hz(row, i) - cw_hz).abs() <= reach;
            if let Some(p) = find_peak(row, near) {
                levels.push(f64::from(p.level_db));
                snrs.push(f64::from(p.snr_db));
                clipped |= p.clipped;
            }
        }
        let (Some(measured_db), Some(snr_db)) = (median(&mut levels), median(&mut snrs)) else {
            return Err(CoreError::Format(format!(
                "the {input_db} dB recording has no samples near the carrier"
            )));
        };
        points.push(LinearityPoint {
            input_db: *input_db,
            measured_db,
            snr_db,
            in_fit: !clipped && snr_db >= f64::from(MIN_CW_SNR_DB),
            residual_db: 0.0,
        });
    }
    points.sort_by(|a, b| a.input_db.total_cmp(&b.input_db));

    let fit: Vec<&LinearityPoint> = points.iter().filter(|p| p.in_fit).collect();
    let n = fit.len() as f64;
    let mean_x = fit.iter().map(|p| p.input_db).sum::<f64>() / n;
    let mean_y = fit.iter().map(|p| p.measured_db).sum::<f64>() / n;
    let sxx: f64 = fit.iter().map(|p| (p.input_db - mean_x).powi(2)).sum();
    if fit.len() < 3 || sxx < 1e-9 {
        return Err(CoreError::Format(format!(
            "need at least 3 distinct unclipped steps {MIN_CW_SNR_DB} dB above the floor, got {}",
            fit.len()
        )));
    }
    let sxy: f64 = fit
        .iter()
        .map(|p| (p.input_db - mean_x) * (p.measured_db - mean_y))
        .sum();
    let slope = sxy / sxx;
    for p in &mut points {
        p.residual_db = p.measured_db - (mean_y + slope * (p.input_db - mean_x));
    }
    Ok(LinearityReport {
        source,
        worst_residual_db: points
            .iter()
            .filter(|p| p.in_fit)
            .fold(0.0, |m, p| m.max(p.residual_db.abs())),
        points,
        slope,
    })
}

/// Evidence that a mid-session unplug was recorded as missing time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisconnectReport {
    /// Provenance of the recording.
    pub source: SourceKind,
    /// Sweeps recorded before the first disconnect gap.
    pub sweeps_before: usize,
    /// Number of `DEVICE DISCONNECT` gaps.
    pub disconnect_gaps: usize,
}

impl DisconnectReport {
    /// Data was recorded, then the unplug appeared as an explicit gap.
    #[must_use]
    pub const fn recorded_honestly(&self) -> bool {
        self.sweeps_before > 0 && self.disconnect_gaps > 0
    }
}

/// Look for an explicit disconnect gap after real sweeps.
#[must_use]
pub fn measure_disconnect(tl: &SpectrumTimeline) -> DisconnectReport {
    let mut report = DisconnectReport {
        source: tl.source(),
        sweeps_before: 0,
        disconnect_gaps: 0,
    };
    for entry in tl.entries() {
        match entry {
            TimelineEntry::Sweep(_) if report.disconnect_gaps == 0 => report.sweeps_before += 1,
            TimelineEntry::Gap(g) if g.reason() == GapReason::DeviceDisconnect => {
                report.disconnect_gaps += 1;
            }
            _ => {}
        }
    }
    report
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::hackrf_sweep::{HackRfSweepImportConfig, import_hackrf_sweep_csv};
    use crate::spectrum::AcquisitionGap;
    use crate::units::{
        CalibrationState, FrequencyRange, Hz, MonotonicNs, TimestampPair, TimestampProvenance,
    };

    const LOW: u64 = 2_400_000_000;
    const WIDTH: u64 = 250_000;

    fn recording(peaks: &[(usize, f32)], lna_db: u8) -> SpectrumTimeline {
        let cal = CalibrationState::Uncalibrated;
        let mut tl = SpectrumTimeline::new(SourceKind::Live, cal.clone());
        for t in 0..5u64 {
            let mut bins = vec![BinSample::Value(-70.0); 80];
            for &(i, db) in peaks {
                bins[i] = BinSample::Value(db);
            }
            let row = SweepRow::try_new(
                TimestampPair {
                    monotonic: MonotonicNs::from_ms(t * 10),
                    wall_utc: None,
                    provenance: TimestampProvenance::DeviceClock,
                },
                FrequencyRange::try_new(Hz::from_hz(LOW), Hz::from_hz(LOW + 80 * WIDTH)).unwrap(),
                Hz::from_hz(WIDTH),
                &cal,
                Some(GainConfig {
                    rf_amp_enabled: false,
                    lna_db,
                    vga_db: 20,
                }),
                bins,
            )
            .unwrap();
            tl.push_sweep(row).unwrap();
        }
        tl
    }

    #[test]
    fn cw_offset_uses_the_vendor_bin_convention() {
        let r = measure_cw(&recording(&[(40, -30.0)], 16), 2.41e9).unwrap();
        assert!(r.within_tolerance());
        assert!(r.median_offset_hz.abs() < 1e-6);
        assert!((r.median_snr_db - 40.0).abs() < 1e-6);

        // In vendor output, a carrier at 2404 MHz lands in the fourth column of a 2400 MHz row.
        let csv = "2026-12-15, 10:00:00.000000, 2400000000, 2405000000, 1000000.00, 20, \
                   -80.0, -80.0, -80.0, -30.0, -80.0";
        let (tl, _) = import_hackrf_sweep_csv(csv, HackRfSweepImportConfig::default()).unwrap();
        assert_eq!(measure_cw(&tl, 2.404e9).unwrap().median_offset_hz, 0.0);
    }

    #[test]
    fn a_stronger_spur_or_a_missing_carrier_fails_the_cw_check() {
        let spur = measure_cw(&recording(&[(40, -40.0), (60, -30.0)], 16), 2.41e9).unwrap();
        assert!(!spur.within_tolerance());
        assert_eq!((spur.usable, spur.within_one_bin), (5, 0));
        let quiet = measure_cw(&recording(&[(40, -65.0)], 16), 2.41e9).unwrap();
        assert_eq!(quiet.usable, 0);
        assert!(!quiet.within_tolerance());
        assert!(measure_cw(&recording(&[], 16), 5.8e9).is_err());
    }

    #[test]
    fn linearity_recovers_slope_and_excludes_points_in_the_noise() {
        let steps = [
            (-40.0, -66.0),
            (-30.0, -57.0),
            (-20.0, -47.0),
            (-10.0, -37.5),
            (0.0, -30.0),
        ];
        let recs: Vec<_> = steps
            .iter()
            .map(|&(input, level)| (input, recording(&[(40, level)], 16)))
            .collect();
        let r = measure_linearity(&recs, 2.41e9).unwrap();
        assert!(!r.points[0].in_fit);
        // Least squares over the four fitted points: slope = 0.905.
        assert!((r.slope - 0.905).abs() < 1e-6, "{}", r.slope);
        assert!(r.worst_residual_db > 0.1);

        let mixed = [
            recs[1].clone(),
            recs[2].clone(),
            (0.0, recording(&[(40, -30.0)], 24)),
        ];
        assert!(measure_linearity(&mixed, 2.41e9).is_err());
    }

    #[test]
    fn disconnect_needs_sweeps_then_an_explicit_gap() {
        let mut tl = recording(&[(40, -30.0)], 16);
        assert!(!measure_disconnect(&tl).recorded_honestly());
        tl.push_gap(
            AcquisitionGap::try_new(
                MonotonicNs::from_ms(40),
                MonotonicNs::from_ms(90),
                GapReason::DeviceDisconnect,
            )
            .unwrap(),
        );
        let r = measure_disconnect(&tl);
        assert_eq!((r.sweeps_before, r.disconnect_gaps), (5, 1));
        assert!(r.recorded_honestly());
    }
}
