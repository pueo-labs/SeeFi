//! Zero-dependency streaming `ESP-CSI` line ingestion & privacy-safe aggregate receipt export.
//!
//! Reads `CSI_DATA,...` lines from any `BufRead` source (e.g., Linux USB-UART `/dev/ttyUSB0`,
//! piped serial utility, or stdin) while scrubbing MAC addresses at the very first boundary
//! and emitting SHA-256-digested aggregate-only JSON bench receipts.

use std::io::BufRead;

use crate::CORE_SCHEMA_VERSION;
use crate::csi_frame::{CsiFrame, EspCsiParseStats, EspCsiParser};
use crate::error::CoreError;
use crate::provenance::SourceKind;
use crate::sha256::{Sha256, bytes_to_hex};

/// Aggregate-only telemetry summary of a bounded foreground `ESP-CSI` stream session.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveCsiStreamSummary {
    /// Total valid CSI frames ingested.
    pub frames_ingested: usize,
    /// Non-CSI or malformed lines skipped cleanly.
    pub lines_skipped: usize,
    /// MAC address tokens scrubbed at the parser boundary (never stored).
    pub macs_scrubbed: usize,
    /// Number of active subcarriers per frame (from first valid frame).
    pub subcarriers_per_frame: usize,
    /// Effective measured packet rate in Hz across the session span.
    pub effective_rate_hz: f64,
    /// Observed minimum and maximum `agc_gain_db` values, if exposed by firmware.
    pub agc_gain_range: Option<(i8, i8)>,
    /// Observed minimum and maximum `fft_gain_db` values, if exposed by firmware.
    pub fft_gain_range: Option<(i8, i8)>,
    /// Rows rejected as truncated, garbled, or in an unknown layout.
    pub corrupt_frames: usize,
    /// Frames rejected for a subcarrier count different from the first frame.
    pub shape_mismatches: usize,
    /// Device clock restarts observed (32-bit wrap is handled and not counted).
    pub clock_resets: usize,
    /// SHA-256 hex digest over deterministic frame timestamps & L2-normalized amplitude summaries.
    pub aggregate_sha256: String,
}

/// Limits on one foreground CSI stream session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CsiStreamLimits {
    /// Stop after this many valid frames.
    pub max_frames: usize,
    /// Stop once the device clock has advanced this many seconds.
    pub max_seconds: Option<u64>,
}

/// Stream `ESP-CSI` lines, passing each valid frame to `on_frame` without buffering the session.
///
/// Serial noise is not UTF-8, so lines are read as bytes and decoded lossily; a noisy line is
/// skipped rather than ending the session. A real read error is returned.
pub fn stream_esp_csi<R, F>(
    mut reader: R,
    source: SourceKind,
    default_channel: u16,
    limits: CsiStreamLimits,
    mut on_frame: F,
) -> Result<LiveCsiStreamSummary, CoreError>
where
    R: BufRead,
    F: FnMut(&CsiFrame) -> Result<(), CoreError>,
{
    let mut parser = EspCsiParser::new(source, default_channel);
    let mut acc = StreamAccumulator::default();
    let mut line = Vec::new();
    while acc.frames < limits.max_frames {
        line.clear();
        let read = reader
            .read_until(b'\n', &mut line)
            .map_err(|e| CoreError::Io(format!("CSI stream read failed: {e}")))?;
        if read == 0 {
            break;
        }
        if let Some(frame) = parser.parse_line(&String::from_utf8_lossy(&line)) {
            acc.push(&frame);
            on_frame(&frame)?;
            if limits
                .max_seconds
                .is_some_and(|s| acc.last_ns >= s.saturating_mul(1_000_000_000))
            {
                break;
            }
        }
    }
    Ok(acc.finish(parser.stats))
}

/// Ingest up to `max_frames` `ESP-CSI` lines into memory, scrubbing MACs at the boundary.
pub fn ingest_esp_csi_stream<R: BufRead>(
    reader: R,
    source: SourceKind,
    default_channel: u16,
    max_frames: usize,
) -> Result<(Vec<CsiFrame>, LiveCsiStreamSummary), CoreError> {
    let mut frames = Vec::new();
    let limits = CsiStreamLimits {
        max_frames,
        max_seconds: None,
    };
    let summary = stream_esp_csi(reader, source, default_channel, limits, |f| {
        frames.push(f.clone());
        Ok(())
    })?;
    Ok((frames, summary))
}

#[derive(Default)]
struct StreamAccumulator {
    frames: usize,
    subcarriers: usize,
    last_ns: u64,
    agc: Option<(i8, i8)>,
    fft: Option<(i8, i8)>,
    digest: Sha256,
}

impl StreamAccumulator {
    fn push(&mut self, f: &CsiFrame) {
        let widen = |range: Option<(i8, i8)>, v: Option<i8>| match (range, v) {
            (Some((lo, hi)), Some(v)) => Some((lo.min(v), hi.max(v))),
            (None, Some(v)) => Some((v, v)),
            (r, None) => r,
        };
        if self.frames == 0 {
            self.subcarriers = f.subcarriers().len();
        }
        self.frames += 1;
        self.last_ns = f.timestamp.monotonic.as_ns();
        self.agc = widen(self.agc, f.agc_gain_db);
        self.fft = widen(self.fft, f.fft_gain_db);
        let norm_sum: f64 = f.normalized_amplitudes().into_iter().sum();
        self.digest.update(&self.last_ns.to_le_bytes());
        self.digest.update(&(norm_sum as f32).to_le_bytes());
    }

    fn finish(self, stats: EspCsiParseStats) -> LiveCsiStreamSummary {
        // The parser's first frame is always at 0 ns.
        let effective_rate_hz = if self.last_ns > 0 {
            (self.frames - 1) as f64 / (self.last_ns as f64 / 1e9)
        } else {
            0.0
        };
        LiveCsiStreamSummary {
            frames_ingested: self.frames,
            lines_skipped: stats.lines_skipped,
            macs_scrubbed: stats.macs_scrubbed,
            subcarriers_per_frame: self.subcarriers,
            effective_rate_hz,
            agc_gain_range: self.agc,
            fft_gain_range: self.fft,
            corrupt_frames: stats.corrupt_frames,
            shape_mismatches: stats.shape_mismatches,
            clock_resets: stats.clock_resets,
            aggregate_sha256: bytes_to_hex(&self.digest.finalize()),
        }
    }
}

/// Format a privacy-safe, aggregate-only JSON bench receipt (zero MACs, zero payloads).
#[must_use]
pub fn format_csi_bench_receipt_json(
    session_id: &str,
    source: SourceKind,
    summary: &LiveCsiStreamSummary,
) -> String {
    let agc_str = match summary.agc_gain_range {
        Some((lo, hi)) => format!("[{lo}, {hi}]"),
        None => "null".to_owned(),
    };
    let fft_str = match summary.fft_gain_range {
        Some((lo, hi)) => format!("[{lo}, {hi}]"),
        None => "null".to_owned(),
    };
    let escaped_session: String = session_id
        .chars()
        .flat_map(|c| match c {
            '"' => vec!['\\', '"'],
            '\\' => vec!['\\', '\\'],
            '\n' => vec!['\\', 'n'],
            '\r' => vec!['\\', 'r'],
            '\t' => vec!['\\', 't'],
            c if (c as u32) < 0x20 => vec![' '],
            c => vec![c],
        })
        .collect();
    format!(
        "{{\n\
  \"schema_version\": \"{CORE_SCHEMA_VERSION}\",\n\
  \"format\": \"seefi-csi-bench-receipt-v1\",\n\
  \"raw_payload_retained\": false,\n\
  \"mac_addresses_retained\": false,\n\
  \"session_id\": \"{escaped_session}\",\n\
  \"source\": \"{}\",\n\
  \"frames_ingested\": {},\n\
  \"lines_skipped\": {},\n\
  \"macs_scrubbed_at_boundary\": {},\n\
  \"corrupt_frames\": {},\n\
  \"shape_mismatches\": {},\n\
  \"clock_resets\": {},\n\
  \"subcarriers_per_frame\": {},\n\
  \"effective_rate_hz\": {:.2},\n\
  \"agc_gain_db_range\": {agc_str},\n\
  \"fft_gain_db_range\": {fft_str},\n\
  \"aggregate_sha256\": \"{}\"\n\
}}\n",
        source.badge(),
        summary.frames_ingested,
        summary.lines_skipped,
        summary.macs_scrubbed,
        summary.corrupt_frames,
        summary.shape_mismatches,
        summary.clock_resets,
        summary.subcarriers_per_frame,
        summary.effective_rate_hz,
        summary.aggregate_sha256,
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::io::Cursor;

    use crate::csi_frame::format_wifi6_csi_row;

    use super::{format_csi_bench_receipt_json, ingest_esp_csi_stream};
    use crate::provenance::SourceKind;

    #[test]
    fn streaming_esp_csi_ingestor_scrubs_macs_and_produces_aggregate_receipt() {
        let mut stream = b"I (100) esp-csi: boot\n\xff\xfe serial noise\n".to_vec();
        for (i, (agc, fft)) in [(18, 2), (19, 2), (18, 3)].into_iter().enumerate() {
            let iq: Vec<i16> = (1..=8).map(|v| v + i as i16).collect();
            let row = format_wifi6_csi_row(1, 1_000_000 + i as u32 * 5_000, agc, fft, &iq);
            stream.extend_from_slice(row.as_bytes());
            stream.push(b'\n');
        }

        let (frames, summary) =
            ingest_esp_csi_stream(Cursor::new(stream), SourceKind::Live, 36, 100).unwrap();
        assert_eq!(frames.len(), 3);
        assert_eq!(summary.macs_scrubbed, 3);
        assert_eq!(summary.lines_skipped, 2);
        assert_eq!(summary.agc_gain_range, Some((18, 19)));
        assert_eq!(summary.fft_gain_range, Some((2, 3)));

        let json = format_csi_bench_receipt_json("esp32-mock-01", SourceKind::Live, &summary);
        assert!(json.contains("\"mac_addresses_retained\": false"));
        assert!(!json.contains("AA:BB:CC"));
    }

    #[test]
    fn streaming_esp_csi_preserves_hardware_timestamps_and_escapes_session_id() {
        // 25 ms spacing = 40.0 Hz (must not be rewritten to synthetic 5 ms / 200 Hz).
        let stream = [2_000_000u32, 2_025_000, 2_050_000]
            .map(|ts| format_wifi6_csi_row(1, ts, 18, 2, &[1, 2, 3, 4, 5, 6, 7, 8]))
            .join("\n");
        let (frames, summary) =
            ingest_esp_csi_stream(Cursor::new(stream), SourceKind::Live, 36, 100).unwrap();
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[0].timestamp.monotonic.as_ns(), 0);
        assert_eq!(frames[1].timestamp.monotonic.as_ns(), 25_000_000);
        assert_eq!(frames[2].timestamp.monotonic.as_ns(), 50_000_000);
        assert!(
            (summary.effective_rate_hz - 40.0).abs() < 0.1,
            "expected ~40 Hz, got {}",
            summary.effective_rate_hz
        );

        let json = format_csi_bench_receipt_json("bench\"a\\b\nc", SourceKind::Live, &summary);
        assert!(json.contains("\"session_id\": \"bench\\\"a\\\\b\\nc\""));
    }
}
