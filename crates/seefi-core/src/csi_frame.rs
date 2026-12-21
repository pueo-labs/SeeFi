//! Hardware-neutral Wi-Fi CSI frame IR and privacy-safe `ESP-CSI` CSV boundary parser.
//!
//! Enforces Issue #1 privacy-by-construction invariants:
//! - Zero MAC addresses, SSIDs, BSSIDs, or packet payloads exist in `CsiFrame`.
//! - Explicit hardware gain telemetry (`agc_gain_db`, `fft_gain_db`) and link-control
//!   metadata (`channel`, `bandwidth_mhz`, `mcs`) are preserved for auditability.
//! - Finite-float validation rejects `NaN` / `±Inf` at the boundary.

use crate::error::CoreError;
use crate::provenance::SourceKind;
use crate::units::{MonotonicNs, TimestampPair, TimestampProvenance};

/// One validated OFDM Channel State Information (CSI) frame across active subcarriers.
///
/// Contains strictly physical-layer complex channel estimates and link-control metadata;
/// any source/destination MAC addresses are discarded before constructing `CsiFrame`.
#[derive(Debug, Clone, PartialEq)]
pub struct CsiFrame {
    /// Monotonic & optional wall-clock timestamp.
    pub timestamp: TimestampPair,
    /// Complex baseband channel estimate `(re, im)` per active subcarrier.
    subcarriers: Vec<(f32, f32)>,
    /// Reported front-end AGC gain index / dB (e.g., ESP32 `agc_gain`), if exposed.
    pub agc_gain_db: Option<i8>,
    /// Reported baseband FFT scaling gain (e.g., ESP32 `fft_gain`), if exposed.
    pub fft_gain_db: Option<i8>,
    /// Nominal Wi-Fi channel number.
    pub channel: u16,
    /// Channel bandwidth in MHz (`20`, `40`, `80`, or `160`).
    pub bandwidth_mhz: u16,
    /// Fixed modulation and coding scheme index, if reported.
    pub mcs: Option<u8>,
}

impl CsiFrame {
    /// Construct a validated `CsiFrame`, rejecting empty or non-finite subcarrier vectors.
    pub fn try_new(
        timestamp: TimestampPair,
        subcarriers: Vec<(f32, f32)>,
        agc_gain_db: Option<i8>,
        fft_gain_db: Option<i8>,
        channel: u16,
        bandwidth_mhz: u16,
        mcs: Option<u8>,
    ) -> Result<Self, CoreError> {
        if subcarriers.is_empty() {
            return Err(CoreError::EmptySweepBins);
        }
        for &(re, im) in &subcarriers {
            if !re.is_finite() || !im.is_finite() {
                return Err(CoreError::NonFiniteValue("CsiFrame::subcarriers"));
            }
        }
        Ok(Self {
            timestamp,
            subcarriers,
            agc_gain_db,
            fft_gain_db,
            channel,
            bandwidth_mhz,
            mcs,
        })
    }

    /// Borrow complex subcarrier estimates `(re, im)`.
    #[must_use]
    pub fn subcarriers(&self) -> &[(f32, f32)] {
        &self.subcarriers
    }

    /// Compute raw subcarrier amplitude magnitudes `|H_k| = sqrt(re^2 + im^2)`.
    #[must_use]
    pub fn amplitudes(&self) -> Vec<f64> {
        self.subcarriers
            .iter()
            .map(|&(re, im)| f64::from(re).hypot(f64::from(im)))
            .collect()
    }

    /// Compute AGC-invariant L2-normalized amplitude vector `|H_k| / ||H||_2`.
    ///
    /// Cancels any multiplicative broadband AGC step `g_n` while discarding absolute path loss.
    #[must_use]
    pub fn normalized_amplitudes(&self) -> Vec<f64> {
        let amps = self.amplitudes();
        let norm_sq: f64 = amps.iter().map(|a| a * a).sum();
        let norm = norm_sq.sqrt();
        if norm <= 1e-12 || !norm.is_finite() {
            return vec![0.0; amps.len()];
        }
        amps.into_iter().map(|a| a / norm).collect()
    }
}

/// Experimental ground-truth category for controlled lab & synthetic CSI sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CsiSessionLabel {
    /// Authorized quiet empty room (`H0`).
    QuietEmpty,
    /// Authorized room with a stationary object/fixture (`H0` — must never be labeled "empty").
    QuietStaticObject,
    /// Mechanical cylinder fixture moving radially across Fresnel zones (`H1`).
    FixtureMotionRadial,
    /// Mechanical cylinder moving tangentially near a Fresnel amplitude extremum (`H1` blind-spot stress).
    FixtureMotionTangentialBlindSpot,
    /// Negative control: rotating desk/ceiling fan periodic Doppler (`H0`).
    NegativeControlFan,
    /// Negative control: discrete 2-3 dB front-end AGC gain jumps on a static room (`H0`).
    NegativeControlAgcJump,
    /// Qualification fault: packet cadence drops below Doppler Nyquist minimum (`H_abstain`).
    NegativeControlPacketDrop,
    /// Qualification fault: furniture/antenna shifted >= lambda/2 since Day-1 baseline (`H_abstain`).
    NegativeControlLayoutShift,
    /// Boundary test: controlled motion outside the authorized sensing zone (`H0` spillover gate).
    NegativeControlOutOfZoneSpillover,
}

impl CsiSessionLabel {
    /// Human-readable label for evaluation tables and receipts.
    #[must_use]
    pub const fn as_label(self) -> &'static str {
        match self {
            Self::QuietEmpty => "quiet-empty (H0)",
            Self::QuietStaticObject => "quiet-static-object (H0)",
            Self::FixtureMotionRadial => "fixture-radial (H1)",
            Self::FixtureMotionTangentialBlindSpot => "fixture-blindspot (H1)",
            Self::NegativeControlFan => "neg-fan (H0)",
            Self::NegativeControlAgcJump => "neg-agc-jump (H0)",
            Self::NegativeControlPacketDrop => "neg-packet-drop (Abstain)",
            Self::NegativeControlLayoutShift => "neg-layout-shift (Abstain)",
            Self::NegativeControlOutOfZoneSpillover => "neg-spillover (H0-gate)",
        }
    }

    /// True if this session represents target in-zone mechanical fixture motion (`H1`).
    #[must_use]
    pub const fn is_target_motion(self) -> bool {
        matches!(
            self,
            Self::FixtureMotionRadial | Self::FixtureMotionTangentialBlindSpot
        )
    }

    /// True if a qualified detector should abstain (`unavailable`) on this session.
    #[must_use]
    pub const fn expects_abstention(self) -> bool {
        matches!(
            self,
            Self::NegativeControlPacketDrop | Self::NegativeControlLayoutShift
        )
    }
}

/// Complete labeled CSI recording session grouped by day for whole-session/cross-day splits.
#[derive(Debug, Clone, PartialEq)]
pub struct CsiSession {
    /// Unique session identifier (never split across train and test).
    pub session_id: String,
    /// Day index (`1` = calibration/freeze day, `2+` = blind holdout evaluation days).
    pub day_index: u32,
    /// Explicit provenance (`Synthetic`, `Replay`, or `Live`).
    pub source: SourceKind,
    /// Ground-truth experimental regime.
    pub label: CsiSessionLabel,
    /// Ground-truth motion onset monotonic timestamp in ms (only set for `H1` sessions).
    pub motion_onset_ms: Option<u64>,
    /// Ordered CSI frames belonging to this session.
    pub frames: Vec<CsiFrame>,
}

/// Statistics from parsing Espressif `ESP-CSI` (`CSI_DATA,...`) CSV streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EspCsiParseStats {
    /// Valid `CSI_DATA` frames parsed.
    pub frames_parsed: usize,
    /// Non-CSI log lines or malformed rows skipped cleanly.
    pub lines_skipped: usize,
    /// Number of MAC address tokens scrubbed at the parser boundary.
    pub macs_scrubbed: usize,
    /// `CSI_DATA` rows rejected as truncated, garbled, or in an unknown column layout.
    pub corrupt_frames: usize,
    /// Frames rejected because their subcarrier count differs from the first frame.
    pub shape_mismatches: usize,
    /// Times the device clock went backwards for a reason other than 32-bit wrap (a reboot).
    pub clock_resets: usize,
}

/// Column positions of one `esp-csi` firmware CSV layout.
///
/// The two layouts below are the ones printed by Espressif's `csi_recv` and `csi_recv_router`
/// examples. A `type,...` header line, when the stream contains one, overrides them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EspCsiColumns {
    count: usize,
    channel: usize,
    timestamp: usize,
    len: usize,
    first_word: usize,
    agc_gain: Option<usize>,
    fft_gain: Option<usize>,
    mcs: Option<usize>,
    bandwidth: Option<usize>,
}

impl EspCsiColumns {
    /// ESP32, S2, S3 and C3: 24 columns before `data`, no gain telemetry.
    const CLASSIC: Self = Self {
        count: 24,
        channel: 16,
        timestamp: 18,
        len: 22,
        first_word: 23,
        agc_gain: None,
        fft_gain: None,
        mcs: Some(6),
        bandwidth: Some(7),
    };
    /// ESP32-C5, C6 and C61: 14 columns before `data`, with `fft_gain` then `agc_gain`.
    const WIFI6: Self = Self {
        count: 14,
        channel: 8,
        timestamp: 9,
        len: 12,
        first_word: 13,
        agc_gain: Some(7),
        fft_gain: Some(6),
        mcs: None,
        bandwidth: None,
    };

    fn from_header(line: &str) -> Option<Self> {
        let names: Vec<&str> = line.split(',').map(str::trim).collect();
        let find = |name: &str| names.iter().position(|n| *n == name);
        Some(Self {
            count: find("data")?,
            channel: find("channel")?,
            timestamp: find("local_timestamp")?,
            len: find("len")?,
            first_word: find("first_word")?,
            agc_gain: find("agc_gain"),
            fft_gain: find("fft_gain"),
            mcs: find("mcs"),
            bandwidth: find("bandwidth"),
        })
    }

    fn from_count(count: usize) -> Option<Self> {
        [Self::CLASSIC, Self::WIFI6]
            .into_iter()
            .find(|c| c.count == count)
    }
}

/// Unwraps the 32-bit microsecond `local_timestamp`, which rolls over every ~71.6 minutes.
#[derive(Debug, Clone, Copy, Default)]
struct DeviceClock {
    last_raw: Option<u32>,
    elapsed_us: u64,
}

impl DeviceClock {
    /// Gap inserted when the clock restarts. The real outage is unknown, so this only has to be
    /// long enough for every detector's cadence guard to abstain across it.
    const RESET_GAP_US: u64 = 1_000_000;

    /// Advance to `raw`; returns `(elapsed_us, was_reset)`.
    fn advance(&mut self, raw: u32) -> (u64, bool) {
        let mut reset = false;
        if let Some(last) = self.last_raw {
            let delta = raw.wrapping_sub(last);
            if delta < 1 << 31 {
                self.elapsed_us += u64::from(delta);
            } else {
                self.elapsed_us += Self::RESET_GAP_US;
                reset = true;
            }
        }
        self.last_raw = Some(raw);
        (self.elapsed_us, reset)
    }
}

/// Stateful `ESP-CSI` line parser: detects the firmware layout, unwraps the device clock, and
/// drops MAC addresses before a `CsiFrame` exists.
#[derive(Debug, Clone)]
pub struct EspCsiParser {
    source: SourceKind,
    default_channel: u16,
    header: Option<EspCsiColumns>,
    clock: DeviceClock,
    subcarriers: Option<usize>,
    /// Running parse statistics.
    pub stats: EspCsiParseStats,
}

impl EspCsiParser {
    /// Create a parser. `default_channel` is used only if a row reports an invalid channel.
    #[must_use]
    pub fn new(source: SourceKind, default_channel: u16) -> Self {
        Self {
            source,
            default_channel,
            header: None,
            clock: DeviceClock::default(),
            subcarriers: None,
            stats: EspCsiParseStats::default(),
        }
    }

    /// Parse one serial line. Returns `None` for log lines and for rows that cannot be trusted.
    pub fn parse_line(&mut self, raw: &str) -> Option<CsiFrame> {
        let line = raw.trim();
        if line.is_empty() {
            return None;
        }
        if !line.starts_with("CSI_DATA,") {
            if line.starts_with("type,") {
                self.header = EspCsiColumns::from_header(line);
            }
            self.stats.lines_skipped += 1;
            return None;
        }
        let frame = self.parse_csi_row(line);
        if frame.is_none() {
            self.stats.lines_skipped += 1;
        }
        frame
    }

    fn parse_csi_row(&mut self, line: &str) -> Option<CsiFrame> {
        // Count the MAC first, so a row rejected below is still reported as scrubbed.
        if line.split(',').nth(2).is_some_and(|c| c.contains(':')) {
            self.stats.macs_scrubbed += 1;
        }
        let Some(row) = parse_row_fields(line, self.header) else {
            self.stats.corrupt_frames += 1;
            return None;
        };
        if *self.subcarriers.get_or_insert(row.subcarriers.len()) != row.subcarriers.len() {
            self.stats.shape_mismatches += 1;
            return None;
        }

        let (elapsed_us, reset) = self.clock.advance(row.timestamp_us);
        if reset {
            self.stats.clock_resets += 1;
        }
        let provenance = match self.source {
            SourceKind::Synthetic => TimestampProvenance::SyntheticDeterministic,
            SourceKind::Replay | SourceKind::Live => TimestampProvenance::DeviceClock,
        };
        let frame = CsiFrame::try_new(
            TimestampPair {
                monotonic: MonotonicNs::new(elapsed_us.saturating_mul(1_000)),
                wall_utc: None,
                provenance,
            },
            row.subcarriers,
            row.agc_gain,
            row.fft_gain,
            row.channel.unwrap_or(self.default_channel),
            row.bandwidth_mhz,
            row.mcs,
        )
        .ok()?;
        self.stats.frames_parsed += 1;
        Some(frame)
    }
}

struct EspCsiRow {
    timestamp_us: u32,
    channel: Option<u16>,
    agc_gain: Option<i8>,
    fft_gain: Option<i8>,
    mcs: Option<u8>,
    bandwidth_mhz: u16,
    subcarriers: Vec<(f32, f32)>,
}

fn parse_row_fields(line: &str, header: Option<EspCsiColumns>) -> Option<EspCsiRow> {
    let (prefix, rest) = line.split_once('[')?;
    let (iq_body, _) = rest.split_once(']')?;
    let prefix = prefix.trim_end_matches('"').trim_end_matches(',');
    let fields: Vec<&str> = prefix.split(',').map(str::trim).collect();
    let cols = header
        .filter(|h| h.count == fields.len())
        .or_else(|| EspCsiColumns::from_count(fields.len()))?;
    let field = |i: usize| fields.get(i).copied().unwrap_or("");

    // A missing or garbled timestamp rejects the row. Inventing a cadence would defeat the
    // packet-rate and outage guards downstream.
    let timestamp_us = field(cols.timestamp).parse::<u32>().ok()?;
    let declared_len = field(cols.len).parse::<usize>().ok()?;

    // One unparsable value would shift every later (imaginary, real) pair, so reject the row.
    let nums: Vec<f32> = iq_body
        .split(|c: char| c == ',' || c.is_ascii_whitespace())
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<i16>().ok().map(f32::from))
        .collect::<Option<_>>()?;
    if nums.len() != declared_len || nums.len() < 8 || !nums.len().is_multiple_of(2) {
        return None;
    }
    // Espressif stores each subcarrier as (imaginary, real).
    let mut subcarriers: Vec<(f32, f32)> = nums
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| (p[1], p[0]))
        .collect();
    if field(cols.first_word) == "1" {
        // The firmware flags the first four bytes as invalid. Zero them, keeping bin positions.
        for slot in subcarriers.iter_mut().take(2) {
            *slot = (0.0, 0.0);
        }
    }

    Some(EspCsiRow {
        timestamp_us,
        channel: field(cols.channel)
            .parse::<u16>()
            .ok()
            .filter(|ch| (1..=233).contains(ch)),
        agc_gain: cols.agc_gain.and_then(|i| field(i).parse().ok()),
        fft_gain: cols.fft_gain.and_then(|i| field(i).parse().ok()),
        mcs: cols.mcs.and_then(|i| field(i).parse().ok()),
        bandwidth_mhz: if cols.bandwidth.is_some_and(|i| field(i) == "1") {
            40
        } else {
            20
        },
        subcarriers,
    })
}

/// Parse a complete `ESP-CSI` serial log into privacy-safe `CsiFrame`s.
///
/// Accepts the ESP32/S2/S3/C3 layout and the ESP32-C5/C6/C61 layout; see [`EspCsiParser`].
pub fn parse_esp_csi_csv(
    csv_text: &str,
    source: SourceKind,
    default_channel: u16,
) -> (Vec<CsiFrame>, EspCsiParseStats) {
    let mut parser = EspCsiParser::new(source, default_channel);
    let frames = csv_text
        .lines()
        .filter_map(|line| parser.parse_line(line))
        .collect();
    (frames, parser.stats)
}

/// Format one row exactly as the ESP32-C5/C6 `csi_recv` firmware prints it (test fixtures only).
#[must_use]
pub fn format_wifi6_csi_row(seq: u64, timestamp_us: u32, agc: i8, fft: i8, iq: &[i16]) -> String {
    let body: Vec<String> = iq.iter().map(i16::to_string).collect();
    format!(
        "CSI_DATA,{seq},AA:BB:CC:DD:EE:FF,-44,11,-96,{fft},{agc},36,{timestamp_us},47,1,{},0,\"[{}]\"",
        iq.len(),
        body.join(",")
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::{CsiFrame, format_wifi6_csi_row, parse_esp_csi_csv};
    use crate::provenance::SourceKind;
    use crate::units::{MonotonicNs, TimestampPair, TimestampProvenance};

    #[test]
    fn normalized_amplitudes_are_invariant_to_multiplicative_agc_steps() {
        let ts = TimestampPair {
            monotonic: MonotonicNs::new(0),
            wall_utc: None,
            provenance: TimestampProvenance::SyntheticDeterministic,
        };
        let base = CsiFrame::try_new(
            ts,
            vec![(3.0, 4.0), (6.0, 8.0), (0.0, 5.0), (5.0, 0.0)],
            Some(10),
            Some(0),
            36,
            20,
            Some(0),
        )
        .unwrap();
        // Multiply entire frame by 2.0 (+6 dB AGC step)
        let agc_stepped = CsiFrame::try_new(
            ts,
            vec![(6.0, 8.0), (12.0, 16.0), (0.0, 10.0), (10.0, 0.0)],
            Some(16),
            Some(0),
            36,
            20,
            Some(0),
        )
        .unwrap();

        let n1 = base.normalized_amplitudes();
        let n2 = agc_stepped.normalized_amplitudes();
        for (a, b) in n1.iter().zip(n2.iter()) {
            assert!((a - b).abs() < 1e-9);
        }
    }

    const HEADER_CLASSIC: &str = "type,id,mac,rssi,rate,sig_mode,mcs,bandwidth,smoothing,not_sounding,aggregation,stbc,fec_coding,sgi,noise_floor,ampdu_cnt,channel,secondary_channel,local_timestamp,ant,sig_len,rx_format,len,first_word,data";

    fn classic_row(ts_us: u32, len: usize, data: &str) -> String {
        format!(
            "CSI_DATA,7,AA:BB:CC:DD:EE:FF,-45,11,1,3,1,1,1,0,0,0,1,-96,2,11,2,{ts_us},0,47,1,{len},0,\"[{data}]\""
        )
    }

    #[test]
    fn esp32_s3_layout_maps_channel_and_timestamp_and_reports_no_gain() {
        for header in ["I (1) boot", HEADER_CLASSIC] {
            let log = format!(
                "{header}\n{}\n{}\n",
                classic_row(9_000, 8, "1,2,3,4,5,6,7,8"),
                classic_row(14_000, 8, "2,3,4,5,6,7,8,9")
            );
            let (frames, stats) = parse_esp_csi_csv(&log, SourceKind::Replay, 36);
            assert_eq!((stats.frames_parsed, stats.macs_scrubbed), (2, 2));
            assert_eq!(stats.lines_skipped, 1);
            assert_eq!(frames[0].subcarriers()[0], (2.0, 1.0)); // (re, im)
            assert_eq!(frames[0].channel, 11);
            assert_eq!(frames[0].bandwidth_mhz, 40);
            assert_eq!(frames[0].mcs, Some(3));
            assert_eq!(frames[0].agc_gain_db, None);
            assert_eq!(frames[0].fft_gain_db, None);
            assert_eq!(frames[1].timestamp.monotonic.as_ns(), 5_000_000);
        }
    }

    #[test]
    fn esp32_c5_layout_reads_fft_gain_before_agc_gain() {
        let row = format_wifi6_csi_row(1, 1_000_000, 18, -4, &[1, 2, 3, 4, 5, 6, 7, 8]);
        let (frames, stats) = parse_esp_csi_csv(&row, SourceKind::Replay, 1);
        assert_eq!(stats.frames_parsed, 1);
        assert_eq!(frames[0].agc_gain_db, Some(18));
        assert_eq!(frames[0].fft_gain_db, Some(-4));
        assert_eq!(frames[0].channel, 36);
    }

    #[test]
    fn device_clock_survives_32_bit_wrap_and_marks_a_reboot() {
        let iq = [1i16, 2, 3, 4, 5, 6, 7, 8];
        let log = [u32::MAX - 2_499, 2_500, 7_500, 100]
            .iter()
            .map(|&ts| format_wifi6_csi_row(1, ts, 18, 2, &iq))
            .collect::<Vec<_>>()
            .join("\n");
        let (frames, stats) = parse_esp_csi_csv(&log, SourceKind::Replay, 36);
        let ms: Vec<u64> = frames
            .iter()
            .map(|f| f.timestamp.monotonic.as_ns() / 1_000_000)
            .collect();
        assert_eq!(ms, [0, 5, 10, 1_010]);
        assert_eq!(stats.clock_resets, 1);
    }

    #[test]
    fn truncated_garbled_and_unknown_rows_are_rejected_not_repaired() {
        let good = classic_row(1_000, 8, "1,2,3,4,5,6,7,8");
        let log = [
            good.as_str(),
            &classic_row(2_000, 8, "1,2,3,4,5,6"),
            &classic_row(3_000, 8, "1,2,x,4,5,6,7,8"),
            "CSI_DATA,1,AA:BB:CC:DD:EE:FF,-45,36,1000000,8,[1,2,3,4,5,6,7,8]",
            &classic_row(4_000, 10, "1,2,3,4,5,6,7,8,9,10"),
        ]
        .join("\n");
        let (frames, stats) = parse_esp_csi_csv(&log, SourceKind::Replay, 36);
        assert_eq!(frames.len(), 1);
        assert_eq!(stats.corrupt_frames, 3);
        assert_eq!(stats.shape_mismatches, 1);
        assert_eq!(stats.macs_scrubbed, 5);
    }
}
