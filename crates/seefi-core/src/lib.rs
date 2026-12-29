//! `seefi-core`: zero-dependency epistemic RF spectrum replay and Wi-Fi sensing core.
//!
//! This crate enforces SeeFi / RoomWave's core scientific invariants at compile time:
//! - Uncalibrated relative power (`dBFS (uncal)`) cannot coerce into calibrated `dBm`.
//! - Monotonic clocks and wall clocks are non-interchangeable types.
//! - Missing bins and acquisition gaps are orthogonal states, never coerced to `0.0`.
//! - Synthetic fixtures, local replays, and live captures carry explicit `SourceKind` provenance.
//! - Track 2 motion verdicts are strictly tri-state (`change detected`, `no change detected`,
//!   `unavailable`) and never equate stillness with an empty room.

#![forbid(unsafe_code)]

pub mod array_phase;
pub mod case_file;
pub mod case_home;
pub mod change_nav;
pub mod change_query;
pub mod csi;
pub mod csi_bench;
pub mod csi_detectors;
pub mod csi_eval;
pub mod csi_fixture;
pub mod csi_frame;
pub mod error;
pub mod espectre;
pub mod field_csi;
pub mod field_people;
pub mod field_rti;
pub mod fixture;
pub mod flash_margin;
pub mod font;
pub mod fresnel;
pub mod hackrf_bench;
pub mod hackrf_sweep;
pub mod heldout_motion;
pub mod holography;
pub mod home_map;
pub mod home_test;
mod json;
pub mod kraken_doa;
pub mod layout;
pub mod live_csi;
pub mod live_hackrf;
pub mod localize;
pub mod mat_file;
pub mod motion;
pub mod nexmon_pcap;
pub mod npz_csi;
pub mod palette;
pub mod people;
pub mod provenance;
pub mod radar;
pub mod ranging;
pub mod readability_study;
pub mod release_manifest;
pub mod render;
pub mod render3d;
pub mod replay;
pub mod rti;
pub mod rti_accuracy;
pub mod rti_ingest;
pub mod rti_soak;
pub mod rtl_power;
pub mod scene_fresnel;
pub mod scene_holography;
pub mod scene_localize;
pub mod scene_radar;
pub mod scene_rti;
pub mod scene_terrain;
pub mod sealed_queue;
pub mod sealed_queue_batch;
pub mod sha256;
pub mod sha512;
pub mod sigmf;
pub mod spectrum;
pub mod summary;
pub mod tracker;
pub mod units;
pub mod wifi_advice;
pub mod wifi_scan;

/// Semantic version of the `seefi-core` epistemic data schema.
pub const CORE_SCHEMA_VERSION: &str = "0.4.0";

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use crate::csi::{AbstainReason, MotionVerdict};
    use crate::error::CoreError;
    use crate::provenance::{DetectorMode, GainConfig, SourceKind};
    use crate::spectrum::{
        AcquisitionGap, AppendOutcome, BinSample, GapReason, SpectrumTimeline, SweepRow,
        TimelineEntry,
    };
    use crate::units::{
        CalibratedDbm, CalibrationId, CalibrationState, FrequencyRange, Hz, MonotonicNs, PowerUnit,
        TimestampPair, TimestampProvenance, UncalibratedDbfsRel,
    };

    #[test]
    fn uncalibrated_units_reject_non_finite_and_format_honestly() {
        assert_eq!(
            UncalibratedDbfsRel::try_new(f32::NAN),
            Err(CoreError::NonFiniteValue("UncalibratedDbfsRel"))
        );
        assert_eq!(
            UncalibratedDbfsRel::try_new(f32::INFINITY),
            Err(CoreError::NonFiniteValue("UncalibratedDbfsRel"))
        );
        let level = UncalibratedDbfsRel::try_new(-62.5).unwrap();
        assert_eq!(level.to_string(), "-62.50 dBFS (uncal)");
    }

    #[test]
    fn calibrated_dbm_requires_in_band_calibration_state() {
        let band = FrequencyRange::try_new(Hz::from_mhz(2_400), Hz::from_mhz(2_500)).unwrap();
        assert_eq!(
            CalibratedDbm::try_new(-50.0, Hz::from_mhz(2_450), &CalibrationState::Uncalibrated),
            Err(CoreError::CalibrationRequired)
        );
        let cal = CalibrationState::Calibrated {
            id: CalibrationId::try_new("bench-cw-2026-12").unwrap(),
            valid_band: band,
        };
        assert!(matches!(
            CalibratedDbm::try_new(-50.0, Hz::from_mhz(5_180), &cal),
            Err(CoreError::CalibrationOutOfBand { .. })
        ));
        let ok = CalibratedDbm::try_new(-50.25, Hz::from_mhz(2_450), &cal).unwrap();
        assert_eq!(ok.to_string(), "-50.25 dBm [bench-cw-2026-12]");
    }

    #[test]
    fn linear_rms_reduction_matches_true_power_mean_not_db_average() {
        // Two bins: 0 dB (power 1.0) and -20 dB (power 0.01)
        // True linear power mean = 0.505 -> 10*log10(0.505) = -2.967 dB (NOT -10.0 dB!)
        let bins = [
            BinSample::try_value(0.0).unwrap(),
            BinSample::try_value(-20.0).unwrap(),
            BinSample::Missing,
        ];
        let rms = DetectorMode::LinearRms.reduce(&bins);
        let rms_val = rms.as_finite_db().unwrap();
        assert!((rms_val - (-2.967_086_3)).abs() < 1e-3);

        let peak = DetectorMode::PositivePeak.reduce(&bins);
        assert_eq!(peak, BinSample::Value(0.0));

        // All missing must remain missing, never 0.0
        let missing_only = [BinSample::Missing, BinSample::Missing];
        assert_eq!(
            DetectorMode::LinearRms.reduce(&missing_only),
            BinSample::Missing
        );
        assert_eq!(
            DetectorMode::PositivePeak.reduce(&missing_only),
            BinSample::Missing
        );
    }

    #[test]
    fn reduction_propagates_clipped_flag() {
        let bins = [
            BinSample::try_value(-50.0).unwrap(),
            BinSample::try_clipped(-1.0).unwrap(),
        ];
        assert!(DetectorMode::PositivePeak.reduce(&bins).is_clipped());
        assert!(DetectorMode::LinearRms.reduce(&bins).is_clipped());
    }

    #[test]
    fn timeline_quarantines_non_monotonic_sweeps_and_flags_gain_steps() {
        let range = FrequencyRange::try_new(Hz::from_mhz(2_400), Hz::from_mhz(2_420)).unwrap();
        let cal = CalibrationState::Uncalibrated;
        let mut timeline = SpectrumTimeline::new(SourceKind::Synthetic, cal.clone());
        assert!(!timeline.source().is_sensor_evidence());

        let gain_a = GainConfig {
            rf_amp_enabled: false,
            lna_db: 16,
            vga_db: 20,
        };
        let gain_b = GainConfig {
            rf_amp_enabled: false,
            lna_db: 32,
            vga_db: 20,
        };

        let make_row = |ms: u64, gain: GainConfig| {
            SweepRow::try_new(
                TimestampPair {
                    monotonic: MonotonicNs::from_ms(ms),
                    wall_utc: None,
                    provenance: TimestampProvenance::SyntheticDeterministic,
                },
                range,
                Hz::from_mhz(5),
                &cal,
                Some(gain),
                vec![BinSample::try_value(-80.0).unwrap(); 4],
            )
            .unwrap()
        };

        assert_eq!(
            timeline.push_sweep(make_row(100, gain_a)).unwrap(),
            AppendOutcome::Appended
        );
        // Out-of-order timestamp (50 ms < 100 ms) must be quarantined, not inserted.
        assert_eq!(
            timeline.push_sweep(make_row(50, gain_a)).unwrap(),
            AppendOutcome::QuarantinedNonMonotonic
        );
        assert_eq!(timeline.quarantined_non_monotonic_count(), 1);

        // Explicit acquisition gap
        let gap = AcquisitionGap::try_new(
            MonotonicNs::from_ms(100),
            MonotonicNs::from_ms(300),
            GapReason::IntentionalFixture,
        )
        .unwrap();
        timeline.push_gap(gap);

        // Next valid sweep with changed gain must expose both flags.
        assert_eq!(
            timeline.push_sweep(make_row(320, gain_b)).unwrap(),
            AppendOutcome::Appended
        );
        assert_eq!(timeline.entries().len(), 3);
        match &timeline.entries()[2] {
            TimelineEntry::Sweep(row) => {
                assert_eq!(row.unit(), PowerUnit::UncalibratedDbfsRel);
                assert!(row.quality().gain_changed);
                assert!(row.quality().non_monotonic_quarantined);
            }
            TimelineEntry::Gap(_) => panic!("expected sweep at index 2"),
        }
    }

    #[test]
    fn csi_verdict_labels_never_claim_empty() {
        let change = MotionVerdict::ChangeDetected {
            score: 4.2,
            baseline_id: "b1-mvs",
        };
        let no_change = MotionVerdict::NoChangeDetected {
            score: 0.4,
            baseline_id: "b1-mvs",
        };
        let unavail = MotionVerdict::Abstain(AbstainReason::InsufficientPacketRate);

        assert_eq!(change.display_label(), "change detected");
        assert_eq!(no_change.display_label(), "no change detected");
        assert!(!no_change.display_label().contains("empty"));
        assert_eq!(unavail.display_label(), "unavailable");
        assert!(unavail.is_unavailable());
    }
}
