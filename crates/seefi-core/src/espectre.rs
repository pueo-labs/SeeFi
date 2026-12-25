//! Zero-dependency ESPectre raw CSI HTTP stream reader (Issue #24).
//!
//! Reads the documented ESPectre V8 binary wire format served at
//! `GET /espectre/v1/csi` (default port `62587`), without external crates, TLS,
//! tokens, or background polling. Only a sensor the user explicitly points at
//! on their local network is contacted, and the session ends when the reader
//! drops (resuming ESPectre's own motion events).
//!
//! Privacy & bounds:
//! - `device_id` and any MAC field are dropped immediately at the parser boundary.
//! - Every length read from the wire is hard-capped before allocating.
//! - Unknown record versions are refused with a clear message.
//! - 64-bit `stream_seq` jumps are counted so dropped records surface honestly as gaps.

use std::io::Read;

use crate::csi_frame::CsiFrame;
use crate::error::CoreError;
use crate::units::{MonotonicNs, TimestampPair, TimestampProvenance};

/// Default port used by ESPectre's local HTTP API.
pub const DEFAULT_ESPECTRE_PORT: u16 = 62587;
/// Default raw CSI endpoint path.
pub const DEFAULT_ESPECTRE_PATH: &str = "/espectre/v1/csi";
/// Size of the per-frame HTTP prefix (`<IBBH16sQHHQQQ>` little-endian).
pub const HTTP_PREFIX_LEN: usize = 60;
/// Size of the V8 CSI record header (`<HBBBBIHHQQIQBbbQIIBBB>` little-endian).
pub const V8_HEADER_LEN: usize = 64;
/// Little-endian magic expected at the start of every V8 CSI record (`0x4353`).
pub const V8_RECORD_MAGIC: u16 = 0x4353;
/// Only CSI record version supported by this reader.
pub const V8_RECORD_VERSION: u8 = 8;
/// Hard cap on a single record body in bytes.
pub const MAX_RECORD_LEN: usize = 65_536;
/// Hard cap on subcarrier count per frame.
pub const MAX_SUBCARRIERS: usize = 1_024;
/// Hard cap on HTTP response headers in bytes.
pub const MAX_HTTP_HEADER_BYTES: usize = 16_384;
/// Hard cap on a single HTTP chunked-encoding chunk in bytes.
pub const MAX_HTTP_CHUNK_BYTES: usize = 1_048_576;

/// Notice displayed whenever SeeFi opens an ESPectre raw CSI stream.
pub const ESPECTRE_PAUSE_NOTICE: &str =
    "Note: ESPectre's own motion events pause while SeeFi reads this stream and resume on exit.";

/// Parsed 60-byte HTTP framing prefix (`<IBBH16sQHHQQQ>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EspectreHttpPrefix {
    /// Framing magic bytes as a little-endian `u32`.
    pub magic: u32,
    /// HTTP framing prefix version.
    pub prefix_version: u8,
    /// Embedded CSI record version (expected `8`).
    pub record_version: u8,
    /// Length of this prefix header (must equal `60`).
    pub header_len: u16,
    /// 64-bit monotonic stream sequence assigned before queuing.
    pub stream_seq: u64,
    /// Length of the following CSI record in bytes.
    pub record_len: u16,
    /// Framing flags.
    pub flags: u16,
    /// Running count of fresh records offered by the sensor.
    pub fresh_total: u64,
    /// Running count of dropped records reported by the sensor.
    pub dropped_total: u64,
    /// Running count of back-pressured records reported by the sensor.
    pub backpressured_total: u64,
}

/// Summary of an ESPectre CSI streaming session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EspectreStreamSummary {
    /// Total valid V8 frames converted to `CsiFrame`.
    pub frames_read: u64,
    /// Total sequence gaps detected from jumps in `stream_seq` (`delta > 1`).
    pub sequence_gaps: u64,
    /// Total missing records implied by `stream_seq` discontinuities.
    pub missing_records: u64,
    /// Last `dropped_total` reported by the device prefix.
    pub device_dropped_total: u64,
    /// Last `backpressured_total` reported by the device prefix.
    pub device_backpressured_total: u64,
}

/// Parse the 60-byte little-endian HTTP framing prefix (`<IBBH16sQHHQQQ>`).
///
/// The 16-byte session ID is intentionally discarded at this boundary.
pub fn parse_http_prefix(bytes: &[u8; HTTP_PREFIX_LEN]) -> Result<EspectreHttpPrefix, CoreError> {
    let magic = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let prefix_version = bytes[4];
    let record_version = bytes[5];
    let header_len = u16::from_le_bytes([bytes[6], bytes[7]]);
    if usize::from(header_len) != HTTP_PREFIX_LEN {
        return Err(CoreError::Format(format!(
            "unsupported ESPectre HTTP prefix length {header_len} (expected {HTTP_PREFIX_LEN})"
        )));
    }
    if record_version != V8_RECORD_VERSION {
        return Err(CoreError::Format(format!(
            "unsupported ESPectre CSI record version {record_version} (this reader supports V{V8_RECORD_VERSION} only)"
        )));
    }
    // Bytes 8..24 hold the 16-byte session_id; intentionally discarded here.
    let stream_seq = u64_le(&bytes[24..32]);
    let record_len = u16::from_le_bytes([bytes[32], bytes[33]]);
    let flags = u16::from_le_bytes([bytes[34], bytes[35]]);
    let fresh_total = u64_le(&bytes[36..44]);
    let dropped_total = u64_le(&bytes[44..52]);
    let backpressured_total = u64_le(&bytes[52..60]);

    if usize::from(record_len) < V8_HEADER_LEN || usize::from(record_len) > MAX_RECORD_LEN {
        return Err(CoreError::Format(format!(
            "ESPectre record length {record_len} out of bounds [{V8_HEADER_LEN}, {MAX_RECORD_LEN}]"
        )));
    }

    Ok(EspectreHttpPrefix {
        magic,
        prefix_version,
        record_version,
        header_len,
        stream_seq,
        record_len,
        flags,
        fresh_total,
        dropped_total,
        backpressured_total,
    })
}

/// Parse one V8 CSI record (`<HBBBBIHHQQIQBbbQIIBBB>` followed by `int8` `(Q, I)` pairs).
///
/// Privacy invariant: `device_id` (and any device metadata) is dropped immediately and never
/// stored in the returned `CsiFrame`.
pub fn parse_v8_record(record: &[u8]) -> Result<CsiFrame, CoreError> {
    if record.len() < V8_HEADER_LEN || record.len() > MAX_RECORD_LEN {
        return Err(CoreError::Format(format!(
            "ESPectre V8 record length {} out of bounds [{V8_HEADER_LEN}, {MAX_RECORD_LEN}]",
            record.len()
        )));
    }
    let magic = u16::from_le_bytes([record[0], record[1]]);
    if magic != V8_RECORD_MAGIC {
        return Err(CoreError::Format(format!(
            "unexpected ESPectre record magic 0x{magic:04x} (expected 0x{V8_RECORD_MAGIC:04x})"
        )));
    }
    let version = record[2];
    if version != V8_RECORD_VERSION {
        return Err(CoreError::Format(format!(
            "unsupported ESPectre record version {version} (this reader supports V{V8_RECORD_VERSION} only)"
        )));
    }
    // Layout offsets for `<HBBBBIHHQQIQBbbQIIBBB>`:
    //   0..2  magic (H)
    //   2     version (B)
    //   3     chip (B)
    //   4     flags (B)
    //   5     reserved (B)
    //   6..10 seq (I)
    //  10..12 subcarrier_count (H)
    //  12..14 header_ext (H)
    //  14..22 device_id (Q)        <-- intentionally dropped
    //  22..30 device_ticks_us (Q)
    //  30..34 rx_meta (I)
    //  34..42 wifi_rx_time (Q)
    //  42     channel (B)
    //  43     rssi (b)
    //  44     noise_floor (b)
    //  45..53 extra_ts (Q)
    //  53..57 phy0 (I)
    //  57..61 phy1 (I)
    //  61..64 tail (BBB)
    let subcarrier_count = usize::from(u16::from_le_bytes([record[10], record[11]]));
    if subcarrier_count == 0 || subcarrier_count > MAX_SUBCARRIERS {
        return Err(CoreError::Format(format!(
            "ESPectre subcarrier count {subcarrier_count} out of bounds [1, {MAX_SUBCARRIERS}]"
        )));
    }
    let iq_bytes = subcarrier_count
        .checked_mul(2)
        .ok_or_else(|| CoreError::Format("subcarrier byte count overflow".to_owned()))?;
    let expected_len = V8_HEADER_LEN
        .checked_add(iq_bytes)
        .ok_or_else(|| CoreError::Format("record length overflow".to_owned()))?;
    if record.len() < expected_len {
        return Err(CoreError::Format(format!(
            "truncated ESPectre V8 record: got {} bytes, need {expected_len}",
            record.len()
        )));
    }

    let device_ticks_us = u64_le(&record[22..30]);
    let channel = u16::from(record[42]);
    let payload = &record[V8_HEADER_LEN..V8_HEADER_LEN + iq_bytes];

    // ESPectre stores signed int8 (Q, I) pairs; store as (re=I, im=Q) in CsiFrame.
    let mut subcarriers = Vec::with_capacity(subcarrier_count);
    for &[q_raw, i_raw] in payload.as_chunks::<2>().0 {
        let q = f32::from(q_raw as i8);
        let i = f32::from(i_raw as i8);
        subcarriers.push((i, q));
    }

    CsiFrame::try_new(
        TimestampPair {
            monotonic: MonotonicNs::new(device_ticks_us.saturating_mul(1_000)),
            wall_utc: None,
            provenance: TimestampProvenance::DeviceClock,
        },
        subcarriers,
        None,
        None,
        channel,
        20,
        None,
    )
}

/// Stream framed ESPectre HTTP prefix + V8 records from any `Read` source, tracking sequence gaps.
pub fn stream_espectre_frames<R: Read>(
    mut reader: R,
    max_frames: usize,
    mut on_frame: impl FnMut(CsiFrame, &EspectreHttpPrefix) -> Result<(), CoreError>,
) -> Result<EspectreStreamSummary, CoreError> {
    let mut summary = EspectreStreamSummary::default();
    let mut last_seq: Option<u64> = None;
    let mut prefix_buf = [0u8; HTTP_PREFIX_LEN];

    while (summary.frames_read as usize) < max_frames {
        if !read_exact_or_eof(&mut reader, &mut prefix_buf)? {
            break;
        }
        let prefix = parse_http_prefix(&prefix_buf)?;
        if let Some(prev) = last_seq
            && prefix.stream_seq > prev.saturating_add(1)
        {
            summary.sequence_gaps = summary.sequence_gaps.saturating_add(1);
            summary.missing_records = summary
                .missing_records
                .saturating_add(prefix.stream_seq - prev - 1);
        }
        last_seq = Some(prefix.stream_seq);
        summary.device_dropped_total = prefix.dropped_total;
        summary.device_backpressured_total = prefix.backpressured_total;

        let mut rec = vec![0u8; usize::from(prefix.record_len)];
        reader
            .read_exact(&mut rec)
            .map_err(|e| CoreError::Io(format!("truncated ESPectre CSI record: {e}")))?;
        let frame = parse_v8_record(&rec)?;
        on_frame(frame, &prefix)?;
        summary.frames_read = summary.frames_read.saturating_add(1);
    }

    Ok(summary)
}

/// Parse an `http://<host>[:port][/path]` URL into `(host, port, path)`.
pub fn parse_espectre_url(url: &str) -> Result<(String, u16, String), CoreError> {
    let trimmed = url.trim();
    let rest = trimmed.strip_prefix("http://").ok_or_else(|| {
        CoreError::Format(
            "ESPectre URL must start with http:// (plain local HTTP, no credentials or TLS)"
                .to_owned(),
        )
    })?;
    if rest.contains('@') {
        return Err(CoreError::Format(
            "ESPectre URL must not contain credentials".to_owned(),
        ));
    }
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, DEFAULT_ESPECTRE_PATH),
    };
    if authority.is_empty() {
        return Err(CoreError::Format("ESPectre URL missing host".to_owned()));
    }
    let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        let Some((h, after)) = bracketed.split_once(']') else {
            return Err(CoreError::Format(
                "unterminated IPv6 host in ESPectre URL".to_owned(),
            ));
        };
        let port = if let Some(p_str) = after.strip_prefix(':') {
            parse_port(p_str)?
        } else if after.is_empty() {
            DEFAULT_ESPECTRE_PORT
        } else {
            return Err(CoreError::Format(
                "invalid port suffix in ESPectre URL".to_owned(),
            ));
        };
        (h.to_owned(), port)
    } else if let Some((h, p_str)) = authority.rsplit_once(':') {
        if h.is_empty() {
            return Err(CoreError::Format("ESPectre URL missing host".to_owned()));
        }
        (h.to_owned(), parse_port(p_str)?)
    } else {
        (authority.to_owned(), DEFAULT_ESPECTRE_PORT)
    };
    if host.is_empty()
        || host.len() > 253
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':'))
    {
        return Err(CoreError::Format(
            "ESPectre URL host contains invalid characters".to_owned(),
        ));
    }
    let clean_path = if path.is_empty() || path == "/" {
        DEFAULT_ESPECTRE_PATH.to_owned()
    } else if path.len() > 256
        || !path.starts_with('/')
        || !path
            .bytes()
            .all(|b| b.is_ascii() && !b.is_ascii_control() && !b.is_ascii_whitespace())
    {
        return Err(CoreError::Format(
            "ESPectre URL path contains invalid characters or exceeds 256 bytes".to_owned(),
        ));
    } else {
        path.to_owned()
    };
    Ok((host, port, clean_path))
}

fn parse_port(s: &str) -> Result<u16, CoreError> {
    let port = s
        .parse::<u16>()
        .map_err(|_| CoreError::Format(format!("invalid port '{s}'")))?;
    if port == 0 {
        return Err(CoreError::Format("port must be 1..=65535".to_owned()));
    }
    Ok(port)
}

fn read_exact_or_eof(reader: &mut impl Read, buf: &mut [u8]) -> Result<bool, CoreError> {
    let mut filled = 0usize;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) if filled == 0 => return Ok(false),
            Ok(0) => {
                return Err(CoreError::Io(
                    "unexpected EOF inside ESPectre frame prefix".to_owned(),
                ));
            }
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(CoreError::Io(format!("ESPectre stream read error: {e}"))),
        }
    }
    Ok(true)
}

fn u64_le(bytes: &[u8]) -> u64 {
    let mut arr = [0u8; 8];
    arr.copy_from_slice(&bytes[..8]);
    u64::from_le_bytes(arr)
}

/// Chunked HTTP/1.1 body decoder with hard chunk-size bounds.
pub struct ChunkedReader<R: Read> {
    inner: R,
    remaining: usize,
    done: bool,
}

impl<R: Read> ChunkedReader<R> {
    /// Wrap an HTTP body stream positioned immediately after the `\r\n\r\n` header terminator.
    #[must_use]
    pub const fn new(inner: R) -> Self {
        Self {
            inner,
            remaining: 0,
            done: false,
        }
    }

    fn read_line_bounded(&mut self) -> std::io::Result<String> {
        let mut buf = Vec::with_capacity(64);
        let mut byte = [0u8; 1];
        loop {
            match self.inner.read(&mut byte) {
                Ok(0) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "EOF inside chunk size line",
                    ));
                }
                Ok(_) => {
                    buf.push(byte[0]);
                    if byte[0] == b'\n' {
                        break;
                    }
                    if buf.len() >= 128 {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            "HTTP chunk header line exceeds 128 bytes",
                        ));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        String::from_utf8(buf).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "non-UTF8 chunk header")
        })
    }
}

impl<R: Read> Read for ChunkedReader<R> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.done || out.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            let line = self.read_line_bounded()?;
            let size_hex = line.trim().split(';').next().unwrap_or("").trim();
            let size = usize::from_str_radix(size_hex, 16).map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid HTTP chunk size")
            })?;
            if size > MAX_HTTP_CHUNK_BYTES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "HTTP chunk exceeds hard limit",
                ));
            }
            if size == 0 {
                self.done = true;
                return Ok(0);
            }
            self.remaining = size;
        }
        let want = out.len().min(self.remaining);
        let n = self.inner.read(&mut out[..want])?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "EOF inside HTTP chunk body",
            ));
        }
        self.remaining -= n;
        if self.remaining == 0 {
            // Consume and validate trailing CRLF after the chunk payload.
            let mut crlf = [0u8; 2];
            self.inner.read_exact(&mut crlf)?;
            if crlf != *b"\r\n" {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "invalid HTTP chunk trailer (expected CRLF)",
                ));
            }
        }
        Ok(n)
    }
}

/// Open a live plain-HTTP/1.1 stream to an ESPectre sensor's `/espectre/v1/csi` endpoint.
#[cfg(not(target_arch = "wasm32"))]
pub fn open_espectre_http_stream(
    url: &str,
    timeout: std::time::Duration,
) -> Result<Box<dyn Read + Send>, CoreError> {
    use std::io::Write as _;
    use std::net::{TcpStream, ToSocketAddrs as _};

    let (host, port, path) = parse_espectre_url(url)?;
    let addrs = format!("{host}:{port}")
        .to_socket_addrs()
        .map_err(|e| CoreError::Io(format!("cannot resolve ESPectre host '{host}:{port}': {e}")))?;
    let addr = addrs
        .into_iter()
        .next()
        .ok_or_else(|| CoreError::Io(format!("no address found for '{host}:{port}'")))?;
    let mut stream = TcpStream::connect_timeout(&addr, timeout)
        .map_err(|e| CoreError::Io(format!("cannot connect to ESPectre at {addr}: {e}")))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\nAccept: application/octet-stream\r\n\r\n"
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|e| CoreError::Io(format!("failed sending HTTP request to ESPectre: {e}")))?;
    let _ = stream.flush();

    // Read HTTP response headers up to \r\n\r\n with a hard cap.
    let mut hdr = Vec::with_capacity(512);
    let mut b = [0u8; 1];
    loop {
        if hdr.len() >= MAX_HTTP_HEADER_BYTES {
            return Err(CoreError::Format(
                "ESPectre HTTP response header exceeds 16 KiB limit".to_owned(),
            ));
        }
        stream
            .read_exact(&mut b)
            .map_err(|e| CoreError::Io(format!("failed reading ESPectre HTTP header: {e}")))?;
        hdr.push(b[0]);
        if hdr.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let header_text = String::from_utf8_lossy(&hdr);
    let status_line = header_text.lines().next().unwrap_or("");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    if status_code == 409 {
        return Err(CoreError::Io(
            "ESPectre returned HTTP 409 Conflict: another CSI session is already open; close it before reconnecting".to_owned(),
        ));
    }
    if status_code != 200 {
        return Err(CoreError::Io(format!(
            "ESPectre returned HTTP {status_code} ({status_line}); expected 200 OK"
        )));
    }
    let is_chunked = header_text.lines().any(|line| {
        let lower = line.to_ascii_lowercase();
        lower.starts_with("transfer-encoding:") && lower.contains("chunked")
    });
    if is_chunked {
        Ok(Box::new(ChunkedReader::new(stream)))
    } else {
        Ok(Box::new(stream))
    }
}

/// Build a synthetic ESPectre HTTP prefix + V8 record pair (used by unit tests and `verify-home`).
#[must_use]
pub fn encode_test_espectre_packet(
    stream_seq: u64,
    device_id_dropped: u64,
    device_ticks_us: u64,
    channel: u8,
    iq_pairs: &[(i8, i8)],
) -> Vec<u8> {
    let record_len = V8_HEADER_LEN + iq_pairs.len() * 2;
    let mut out = Vec::with_capacity(HTTP_PREFIX_LEN + record_len);
    // 60-byte prefix `<IBBH16sQHHQQQ>`
    out.extend_from_slice(&0x5343_5452_u32.to_le_bytes()); // magic
    out.push(1); // prefix_version
    out.push(V8_RECORD_VERSION);
    out.extend_from_slice(&(HTTP_PREFIX_LEN as u16).to_le_bytes());
    out.extend_from_slice(&[0xAB; 16]); // session_id (dropped)
    out.extend_from_slice(&stream_seq.to_le_bytes());
    out.extend_from_slice(&(record_len as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // flags
    out.extend_from_slice(&(stream_seq + 1).to_le_bytes()); // fresh
    out.extend_from_slice(&0u64.to_le_bytes()); // dropped
    out.extend_from_slice(&0u64.to_le_bytes()); // backpressured

    // 64-byte V8 record header `<HBBBBIHHQQIQBbbQIIBBB>`
    out.extend_from_slice(&V8_RECORD_MAGIC.to_le_bytes());
    out.push(V8_RECORD_VERSION);
    out.push(3); // chip (e.g. ESP32-S3)
    out.push(0); // flags
    out.push(0); // reserved
    out.extend_from_slice(&(stream_seq as u32).to_le_bytes());
    out.extend_from_slice(&(iq_pairs.len() as u16).to_le_bytes());
    out.extend_from_slice(&(V8_HEADER_LEN as u16).to_le_bytes());
    out.extend_from_slice(&device_id_dropped.to_le_bytes());
    out.extend_from_slice(&device_ticks_us.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // rx_meta
    out.extend_from_slice(&0u64.to_le_bytes()); // wifi_rx_time
    out.push(channel);
    out.push((-55i8) as u8); // rssi
    out.push((-92i8) as u8); // noise_floor
    out.extend_from_slice(&0u64.to_le_bytes()); // extra_ts
    out.extend_from_slice(&0u32.to_le_bytes()); // phy0
    out.extend_from_slice(&0u32.to_le_bytes()); // phy1
    out.extend_from_slice(&[0u8; 3]); // tail
    for &(q, i) in iq_pairs {
        out.push(q as u8);
        out.push(i as u8);
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn parses_v8_record_scrubs_device_id_and_tracks_sequence_gaps() {
        let iq = vec![(3i8, 4i8), (6, 8), (-5, 12)];
        let mut wire = encode_test_espectre_packet(10, 0xDEAD_BEEF_CAFE_BABE, 2_500_000, 6, &iq);
        wire.extend(encode_test_espectre_packet(
            13, // jumped over 11 and 12 (2 missing)
            0xDEAD_BEEF_CAFE_BABE,
            2_530_000,
            6,
            &iq,
        ));
        let mut frames = Vec::new();
        let summary = stream_espectre_frames(Cursor::new(wire), 10, |f, _| {
            frames.push(f);
            Ok(())
        })
        .unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(summary.sequence_gaps, 1);
        assert_eq!(summary.missing_records, 2);
        assert_eq!(
            frames[0].timestamp.provenance,
            TimestampProvenance::DeviceClock
        );
        assert_eq!(frames[0].timestamp.monotonic.as_ns(), 2_500_000_000);
        assert_eq!(frames[0].channel, 6);
        let amps = frames[0].amplitudes();
        assert!((amps[0] - 5.0).abs() < 1e-5);
        assert!((amps[1] - 10.0).abs() < 1e-5);
        assert!((amps[2] - 13.0).abs() < 1e-5);
        // Debug representation of CsiFrame must not leak device_id.
        let dbg = format!("{:?}", frames[0]);
        assert!(!dbg.contains("3735928559") && !dbg.contains("DEAD") && !dbg.contains("device_id"));
    }

    #[test]
    fn rejects_unknown_version_and_oversized_records() {
        let iq = vec![(1i8, 2i8); 4];
        let mut pkt = encode_test_espectre_packet(1, 42, 1000, 1, &iq);
        pkt[5] = 9; // prefix says V9
        let mut prefix = [0u8; HTTP_PREFIX_LEN];
        prefix.copy_from_slice(&pkt[..HTTP_PREFIX_LEN]);
        assert!(
            parse_http_prefix(&prefix)
                .unwrap_err()
                .to_string()
                .contains("V8")
        );

        let mut bad_rec = pkt[HTTP_PREFIX_LEN..].to_vec();
        bad_rec[2] = 7; // record says V7
        assert!(
            parse_v8_record(&bad_rec)
                .unwrap_err()
                .to_string()
                .contains("V8")
        );

        let mut huge_prefix = pkt[..HTTP_PREFIX_LEN].to_vec();
        huge_prefix[5] = V8_RECORD_VERSION;
        huge_prefix[32..34].copy_from_slice(&u16::MAX.to_le_bytes());
        prefix.copy_from_slice(&huge_prefix);
        assert!(parse_http_prefix(&prefix).is_ok()); // 65535 <= 65536
        huge_prefix[32..34].copy_from_slice(&10u16.to_le_bytes()); // < 64
        prefix.copy_from_slice(&huge_prefix);
        assert!(parse_http_prefix(&prefix).is_err());
    }

    #[test]
    fn parses_url_safely() {
        let (h, p, path) = parse_espectre_url("http://192.168.1.42").unwrap();
        assert_eq!(
            (h.as_str(), p, path.as_str()),
            ("192.168.1.42", 62587, "/espectre/v1/csi")
        );
        let (h, p, path) = parse_espectre_url("http://sensor.local:62590/custom").unwrap();
        assert_eq!(
            (h.as_str(), p, path.as_str()),
            ("sensor.local", 62590, "/custom")
        );
        assert!(parse_espectre_url("https://sensor.local").is_err());
        assert!(parse_espectre_url("http://user:pass@sensor.local").is_err());
        assert!(parse_espectre_url("http://evil.local\r\nX-Inject: 1/csi").is_err());
        assert!(parse_espectre_url("http://sensor.local/bad\tpath").is_err());
        assert!(parse_espectre_url(&format!("http://sensor.local/{}", "a".repeat(260))).is_err());

        // Overlong chunk size line and invalid chunk trailer must fail closed.
        let overlong = vec![b'0'; 140];
        let mut r1 = ChunkedReader::new(overlong.as_slice());
        let mut sink = [0u8; 16];
        assert!(r1.read(&mut sink).is_err());

        let bad_trailer = b"2\r\nabXX0\r\n\r\n";
        let mut r2 = ChunkedReader::new(bad_trailer.as_slice());
        assert!(r2.read(&mut sink).is_err());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn loopback_http_handles_chunked_stream_and_409_conflict() {
        use std::io::Write as _;
        use std::net::TcpListener;
        use std::thread;
        use std::time::Duration;

        // 1. Chunked 200 OK stream
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut req = [0u8; 512];
            let _ = sock.read(&mut req);
            let pkt = encode_test_espectre_packet(0, 99, 1_000_000, 11, &[(3, 4), (0, 5)]);
            let hdr = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
            sock.write_all(hdr.as_bytes()).unwrap();
            sock.write_all(format!("{:x}\r\n", pkt.len()).as_bytes())
                .unwrap();
            sock.write_all(&pkt).unwrap();
            sock.write_all(b"\r\n0\r\n\r\n").unwrap();
        });
        let reader = open_espectre_http_stream(
            &format!("http://127.0.0.1:{}/espectre/v1/csi", addr.port()),
            Duration::from_secs(2),
        )
        .unwrap();
        let mut count = 0;
        let summary = stream_espectre_frames(reader, 10, |_, _| {
            count += 1;
            Ok(())
        })
        .unwrap();
        srv.join().unwrap();
        assert_eq!((count, summary.frames_read), (1, 1));

        // 2. HTTP 409 Conflict
        let listener2 = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let srv2 = thread::spawn(move || {
            let (mut sock, _) = listener2.accept().unwrap();
            let mut req = [0u8; 512];
            let _ = sock.read(&mut req);
            sock.write_all(b"HTTP/1.1 409 Conflict\r\nContent-Length: 0\r\n\r\n")
                .unwrap();
        });
        let err = open_espectre_http_stream(
            &format!("http://127.0.0.1:{}/espectre/v1/csi", addr2.port()),
            Duration::from_secs(2),
        )
        .err()
        .expect("409 must error");
        srv2.join().unwrap();
        assert!(err.to_string().contains("409"));
    }
}
