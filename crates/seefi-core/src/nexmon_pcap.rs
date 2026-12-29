//! Zero-dependency pure-Rust Nexmon CSI `.pcap` reader (Issue #7).
//!
//! Parses standard libpcap capture buffers containing Nexmon CSI UDP datagrams
//! (port `5500`, 18-byte Nexmon CSI header with magic `0x1111`), supporting both
//! interleaved `i16` complex pairs (BCM43455c0 / BCM4358 / BCM4366c0) and the
//! 32-bit packed floating-point CSI layout (`unpack_float_acphy`) used by
//! Wi-Fi 6 Broadcom BCM43684 captures.
//!
//! Privacy and safety invariants:
//! - Hard byte, frame, and subcarrier caps prevent unbounded allocations.
//! - Ethernet MACs, IPv4 addresses, and the 6-byte Nexmon source MAC field
//!   (header bytes `4..10`) are scrubbed and discarded at the ingest boundary;
//!   they are never stored in [`CsiFrame`] or returned summaries.
//! - Non-monotonic backward packet timestamps are dropped and counted rather
//!   than silently reordered.

use crate::csi_frame::CsiFrame;
use crate::error::CoreError;
use crate::provenance::SourceKind;
use crate::units::{MonotonicNs, TimestampPair, TimestampProvenance};

/// Maximum accepted `.pcap` buffer size (128 MiB).
pub const MAX_PCAP_FILE_BYTES: usize = 128 * 1024 * 1024;
/// Maximum number of CSI frames decoded from one `.pcap` file.
pub const MAX_PCAP_FRAMES: usize = 500_000;
/// Maximum subcarrier count per frame (covers 20/40/80/160 MHz Wi-Fi 6).
pub const MAX_PCAP_SUBCARRIERS: usize = 512;
/// Standard Nexmon CSI UDP destination port.
pub const NEXMON_CSI_UDP_PORT: u16 = 5500;
/// Standard Nexmon CSI payload magic bytes (`0x1111`).
pub const NEXMON_CSI_MAGIC: u16 = 0x1111;

const PCAP_GLOBAL_HEADER_LEN: usize = 24;
const PCAP_PACKET_HEADER_LEN: usize = 16;
const NEXMON_HEADER_LEN: usize = 18;
const DLT_EN10MB: u32 = 1;
const DLT_RAW: u32 = 101;
const DLT_LINUX_SLL: u32 = 113;

/// Subcarrier sample encoding inside Nexmon CSI UDP payloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NexmonEncoding {
    /// Interleaved little-endian signed 16-bit `(real, imag)` pairs (4 bytes/subcarrier).
    Int16Pairs,
    /// BCM43684 Wi-Fi 6 32-bit packed floating-point `(I12, Q12, exp6)` words (4 bytes/subcarrier).
    FloatAcphy12Bit,
}

impl NexmonEncoding {
    /// Canonical wire/log label for this encoding.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Int16Pairs => "int16_pairs",
            Self::FloatAcphy12Bit => "bcm43684_float_acphy_12bit",
        }
    }
}

/// Decoded CSI frames and ingest accounting from a Nexmon `.pcap` buffer.
///
/// Carries zero MAC addresses, IP addresses, or SSIDs.
#[derive(Debug, Clone, PartialEq)]
pub struct NexmonPcapResult {
    /// Decoded frames with monotonically non-decreasing relative timestamps.
    pub frames: Vec<CsiFrame>,
    /// Subcarrier encoding used to decode the payload.
    pub encoding: NexmonEncoding,
    /// Packets ignored because they were not IPv4 UDP port 5500 Nexmon CSI frames.
    pub skipped_non_csi_packets: usize,
    /// CSI frames dropped due to backward (non-monotonic) pcap timestamps.
    pub dropped_non_monotonic: usize,
    /// Number of Nexmon CSI headers whose 6-byte source MAC field was scrubbed at ingest.
    pub scrubbed_mac_count: usize,
    /// Provenance marker recorded on the decoded batch.
    pub source: SourceKind,
}

#[derive(Debug, Clone, Copy)]
struct PcapHeader {
    little_endian: bool,
    nanosecond_ts: bool,
    linktype: u32,
}

fn bad(msg: impl Into<String>) -> CoreError {
    CoreError::Format(format!("invalid Nexmon .pcap capture: {}", msg.into()))
}

/// Quick header check for standard little-endian or big-endian libpcap magic bytes.
#[must_use]
pub fn looks_like_pcap(bytes: &[u8]) -> bool {
    if bytes.len() < PCAP_GLOBAL_HEADER_LEN {
        return false;
    }
    matches!(
        [bytes[0], bytes[1], bytes[2], bytes[3]],
        [0xD4, 0xC3, 0xB2, 0xA1]
            | [0x4D, 0x3C, 0xB2, 0xA1]
            | [0xA1, 0xB2, 0xC3, 0xD4]
            | [0xA1, 0xB2, 0x3C, 0x4D]
    )
}

/// Unpack one 32-bit Broadcom BCM43684 (`unpack_float_acphy`) CSI word into `(real, imag)`.
///
/// Layout (little-endian `u32`):
/// - bits `31..20`: 12-bit two's-complement I mantissa
/// - bits `19..8`: 12-bit two's-complement Q mantissa
/// - bits `5..0`: 6-bit two's-complement shared binary exponent
#[must_use]
pub fn unpack_float_acphy_12bit(word: u32) -> (f32, f32) {
    let raw_i = ((word >> 20) & 0x0FFF) as i32;
    let raw_q = ((word >> 8) & 0x0FFF) as i32;
    let raw_exp = (word & 0x3F) as i32;

    let mant_i = if raw_i >= 2048 { raw_i - 4096 } else { raw_i };
    let mant_q = if raw_q >= 2048 { raw_q - 4096 } else { raw_q };
    let exp = if raw_exp >= 32 { raw_exp - 64 } else { raw_exp };

    let scale = 2.0_f64.powi(exp);
    let re = (f64::from(mant_i) * scale) as f32;
    let im = (f64::from(mant_q) * scale) as f32;
    (re, im)
}

/// Pack one `(real, imag)` integer mantissa pair and 6-bit signed exponent into a
/// 32-bit BCM43684 `unpack_float_acphy` word (clamped to valid 12-bit / 6-bit ranges).
#[must_use]
pub fn pack_float_acphy_12bit(mant_i: i16, mant_q: i16, exp: i8) -> u32 {
    let ci = i32::from(mant_i).clamp(-2048, 2047) & 0x0FFF;
    let cq = i32::from(mant_q).clamp(-2048, 2047) & 0x0FFF;
    let ce = i32::from(exp).clamp(-32, 31) & 0x3F;
    ((ci as u32) << 20) | ((cq as u32) << 8) | (ce as u32)
}

/// Parse a Nexmon CSI `.pcap` byte slice into scrubbed [`CsiFrame`] values.
///
/// # Errors
/// Fails closed if the buffer exceeds [`MAX_PCAP_FILE_BYTES`], has an invalid
/// libpcap header or unsupported linktype, has truncated packet headers/bodies,
/// contains invalid CSI payload sizes, or yields zero usable CSI frames.
pub fn parse_nexmon_pcap_bytes(
    bytes: &[u8],
    encoding: NexmonEncoding,
    source: SourceKind,
) -> Result<NexmonPcapResult, CoreError> {
    if bytes.len() > MAX_PCAP_FILE_BYTES {
        return Err(bad(format!(
            "file size {} exceeds cap {MAX_PCAP_FILE_BYTES}",
            bytes.len()
        )));
    }
    let header = parse_pcap_header(bytes)?;

    let mut offset = PCAP_GLOBAL_HEADER_LEN;
    let mut frames = Vec::new();
    let mut skipped_non_csi_packets = 0usize;
    let mut dropped_non_monotonic = 0usize;
    let mut scrubbed_mac_count = 0usize;
    let mut first_abs_ns: Option<u128> = None;
    let mut last_rel_ns: u64 = 0;

    while offset < bytes.len() {
        let pkt_hdr = bytes
            .get(offset..offset + PCAP_PACKET_HEADER_LEN)
            .ok_or_else(|| bad("truncated packet header"))?;
        offset += PCAP_PACKET_HEADER_LEN;

        let ts_sec = read_u32(pkt_hdr, 0, header.little_endian)?;
        let ts_sub = read_u32(pkt_hdr, 4, header.little_endian)?;
        let incl_len = read_u32(pkt_hdr, 8, header.little_endian)? as usize;
        let orig_len = read_u32(pkt_hdr, 12, header.little_endian)? as usize;
        if incl_len > orig_len {
            return Err(bad("packet incl_len exceeds orig_len"));
        }
        let pkt_data = bytes
            .get(offset..offset.saturating_add(incl_len))
            .ok_or_else(|| bad("truncated packet payload"))?;
        offset += incl_len;

        let Some(udp_payload) = extract_nexmon_udp_payload(pkt_data, header.linktype) else {
            skipped_non_csi_packets += 1;
            continue;
        };

        let Some(parsed) = parse_nexmon_csi_payload(udp_payload, encoding)? else {
            skipped_non_csi_packets += 1;
            continue;
        };
        scrubbed_mac_count += 1;

        let abs_ns = packet_time_ns(ts_sec, ts_sub, header.nanosecond_ts)?;
        let rel_ns = match first_abs_ns {
            None => {
                first_abs_ns = Some(abs_ns);
                0u64
            }
            Some(base) => {
                if abs_ns < base {
                    dropped_non_monotonic += 1;
                    continue;
                }
                let diff = abs_ns - base;
                let rel = u64::try_from(diff)
                    .map_err(|_| bad("capture duration exceeds u64 nanosecond range"))?;
                if rel < last_rel_ns {
                    dropped_non_monotonic += 1;
                    continue;
                }
                rel
            }
        };
        last_rel_ns = rel_ns;

        if frames.len() >= MAX_PCAP_FRAMES {
            return Err(bad(format!("frame count exceeds cap {MAX_PCAP_FRAMES}")));
        }

        let provenance = match source {
            SourceKind::Synthetic => TimestampProvenance::SyntheticDeterministic,
            SourceKind::Replay | SourceKind::Live => TimestampProvenance::DeviceClock,
        };
        let frame = CsiFrame::try_new(
            TimestampPair {
                monotonic: MonotonicNs::new(rel_ns),
                wall_utc: None,
                provenance,
            },
            parsed.carriers,
            None,
            None,
            parsed.channel,
            parsed.bandwidth_mhz,
            None,
        )?;
        frames.push(frame);
    }

    if frames.is_empty() {
        return Err(bad("no valid Nexmon CSI frames found in capture"));
    }

    Ok(NexmonPcapResult {
        frames,
        encoding,
        skipped_non_csi_packets,
        dropped_non_monotonic,
        scrubbed_mac_count,
        source,
    })
}

/// One synthetic frame input for [`encode_nexmon_pcap`].
#[derive(Debug, Clone, Copy)]
pub struct NexmonSynthFrame<'a> {
    /// Timestamp in microseconds since epoch.
    pub ts_us: u64,
    /// Reported RSSI in dBm.
    pub rssi: i8,
    /// Nexmon sequence counter.
    pub seq: u16,
    /// Interleaved `(real, imag)` integer subcarrier samples.
    pub carriers: &'a [(i16, i16)],
}

/// Encode synthetic frames into a valid little-endian libpcap byte buffer containing
/// Ethernet + IPv4 + UDP port 5500 + Nexmon CSI payloads (for in-memory tests only).
#[must_use]
pub fn encode_nexmon_pcap(
    frames: &[NexmonSynthFrame<'_>],
    encoding: NexmonEncoding,
    dummy_mac: [u8; 6],
) -> Vec<u8> {
    let mut out = Vec::new();
    // Little-endian microsecond pcap global header (DLT_EN10MB = 1).
    out.extend_from_slice(&0xA1B2_C3D4_u32.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&4u16.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&65_535u32.to_le_bytes());
    out.extend_from_slice(&DLT_EN10MB.to_le_bytes());

    for frame in frames {
        let (ts_us, rssi, seq, carriers) = (frame.ts_us, frame.rssi, frame.seq, frame.carriers);
        let mut udp_payload = Vec::with_capacity(NEXMON_HEADER_LEN + carriers.len() * 4);
        udp_payload.extend_from_slice(&NEXMON_CSI_MAGIC.to_le_bytes());
        udp_payload.push(rssi as u8);
        udp_payload.push(0x00); // frame control byte
        // Embed dummy MAC in bytes 4..10 so tests can verify it is scrubbed at ingest.
        udp_payload.extend_from_slice(&dummy_mac);
        udp_payload.extend_from_slice(&seq.to_le_bytes());
        udp_payload.extend_from_slice(&0x0001u16.to_le_bytes()); // core/spatial mask
        udp_payload.extend_from_slice(&0x1024u16.to_le_bytes()); // chanspec ch 36
        udp_payload.extend_from_slice(&0x0001u16.to_le_bytes()); // chip version

        for &(re, im) in carriers {
            match encoding {
                NexmonEncoding::Int16Pairs => {
                    udp_payload.extend_from_slice(&re.to_le_bytes());
                    udp_payload.extend_from_slice(&im.to_le_bytes());
                }
                NexmonEncoding::FloatAcphy12Bit => {
                    let word = pack_float_acphy_12bit(re, im, 0);
                    udp_payload.extend_from_slice(&word.to_le_bytes());
                }
            }
        }

        let udp_len = (8 + udp_payload.len()) as u16;
        let ip_len = (20 + usize::from(udp_len)) as u16;
        let mut eth_pkt = Vec::with_capacity(14 + usize::from(ip_len));
        // Ethernet header (14B): dst MAC, src MAC, EtherType IPv4 (0x0800).
        eth_pkt.extend_from_slice(&[0xFF; 6]);
        eth_pkt.extend_from_slice(&dummy_mac);
        eth_pkt.extend_from_slice(&0x0800u16.to_be_bytes());
        // IPv4 header (20B): version=4, IHL=5, protocol=17 (UDP).
        eth_pkt.push(0x45);
        eth_pkt.push(0x00);
        eth_pkt.extend_from_slice(&ip_len.to_be_bytes());
        eth_pkt.extend_from_slice(&0u16.to_be_bytes());
        eth_pkt.extend_from_slice(&0u16.to_be_bytes());
        eth_pkt.push(64);
        eth_pkt.push(17);
        eth_pkt.extend_from_slice(&0u16.to_be_bytes());
        eth_pkt.extend_from_slice(&[10, 10, 10, 10]);
        eth_pkt.extend_from_slice(&[10, 10, 10, 255]);
        // UDP header (8B): src port 5500, dst port 5500.
        eth_pkt.extend_from_slice(&NEXMON_CSI_UDP_PORT.to_be_bytes());
        eth_pkt.extend_from_slice(&NEXMON_CSI_UDP_PORT.to_be_bytes());
        eth_pkt.extend_from_slice(&udp_len.to_be_bytes());
        eth_pkt.extend_from_slice(&0u16.to_be_bytes());
        eth_pkt.extend_from_slice(&udp_payload);

        let sec = (ts_us / 1_000_000) as u32;
        let usec = (ts_us % 1_000_000) as u32;
        let pkt_len = eth_pkt.len() as u32;
        out.extend_from_slice(&sec.to_le_bytes());
        out.extend_from_slice(&usec.to_le_bytes());
        out.extend_from_slice(&pkt_len.to_le_bytes());
        out.extend_from_slice(&pkt_len.to_le_bytes());
        out.extend_from_slice(&eth_pkt);
    }
    out
}

fn parse_pcap_header(bytes: &[u8]) -> Result<PcapHeader, CoreError> {
    if bytes.len() < PCAP_GLOBAL_HEADER_LEN {
        return Err(bad("file shorter than 24-byte libpcap global header"));
    }
    let (little_endian, nanosecond_ts) = match [bytes[0], bytes[1], bytes[2], bytes[3]] {
        [0xD4, 0xC3, 0xB2, 0xA1] => (true, false),
        [0x4D, 0x3C, 0xB2, 0xA1] => (true, true),
        [0xA1, 0xB2, 0xC3, 0xD4] => (false, false),
        [0xA1, 0xB2, 0x3C, 0x4D] => (false, true),
        _ => return Err(bad("unrecognized libpcap magic bytes")),
    };
    let linktype = read_u32(bytes, 20, little_endian)?;
    if !matches!(linktype, DLT_EN10MB | DLT_RAW | DLT_LINUX_SLL) {
        return Err(bad(format!(
            "unsupported pcap linktype {linktype} (expected Ethernet 1, Raw IP 101, or Linux SLL 113)"
        )));
    }
    Ok(PcapHeader {
        little_endian,
        nanosecond_ts,
        linktype,
    })
}

fn read_u32(bytes: &[u8], off: usize, little_endian: bool) -> Result<u32, CoreError> {
    let s = bytes
        .get(off..off + 4)
        .ok_or_else(|| bad("truncated u32 field"))?;
    let arr = [s[0], s[1], s[2], s[3]];
    Ok(if little_endian {
        u32::from_le_bytes(arr)
    } else {
        u32::from_be_bytes(arr)
    })
}

fn packet_time_ns(sec: u32, subsec: u32, nanosecond_ts: bool) -> Result<u128, CoreError> {
    if nanosecond_ts {
        if subsec >= 1_000_000_000 {
            return Err(bad("nanosecond timestamp subsec >= 1_000_000_000"));
        }
        Ok(u128::from(sec) * 1_000_000_000 + u128::from(subsec))
    } else {
        if subsec >= 1_000_000 {
            return Err(bad("microsecond timestamp subsec >= 1_000_000"));
        }
        Ok(u128::from(sec) * 1_000_000_000 + u128::from(subsec) * 1_000)
    }
}

fn extract_nexmon_udp_payload(pkt: &[u8], linktype: u32) -> Option<&[u8]> {
    let ip_slice = match linktype {
        DLT_EN10MB => {
            if pkt.len() < 14 {
                return None;
            }
            let ethertype = u16::from_be_bytes([pkt[12], pkt[13]]);
            if ethertype == 0x0800 {
                pkt.get(14..)?
            } else if ethertype == 0x8100 && pkt.len() >= 18 {
                let inner = u16::from_be_bytes([pkt[16], pkt[17]]);
                if inner == 0x0800 {
                    pkt.get(18..)?
                } else {
                    return None;
                }
            } else {
                return None;
            }
        }
        DLT_RAW => pkt,
        DLT_LINUX_SLL => {
            if pkt.len() < 16 {
                return None;
            }
            let proto = u16::from_be_bytes([pkt[14], pkt[15]]);
            if proto == 0x0800 {
                pkt.get(16..)?
            } else {
                return None;
            }
        }
        _ => return None,
    };

    if ip_slice.len() < 20 {
        return None;
    }
    let version = ip_slice[0] >> 4;
    let ihl = usize::from(ip_slice[0] & 0x0F) * 4;
    if version != 4 || ihl < 20 || ip_slice.len() < ihl + 8 {
        return None;
    }
    // IPv4 protocol 17 = UDP.
    if ip_slice[9] != 17 {
        return None;
    }
    let udp = ip_slice.get(ihl..)?;
    let dst_port = u16::from_be_bytes([udp[2], udp[3]]);
    if dst_port != NEXMON_CSI_UDP_PORT {
        return None;
    }
    let udp_len = usize::from(u16::from_be_bytes([udp[4], udp[5]]));
    if udp_len < 8 || udp_len > udp.len() {
        return None;
    }
    udp.get(8..udp_len)
}

struct ParsedNexmonPayload {
    carriers: Vec<(f32, f32)>,
    channel: u16,
    bandwidth_mhz: u16,
}

fn parse_nexmon_csi_payload(
    payload: &[u8],
    encoding: NexmonEncoding,
) -> Result<Option<ParsedNexmonPayload>, CoreError> {
    if payload.len() < NEXMON_HEADER_LEN + 4 {
        return Ok(None);
    }
    let magic = u16::from_le_bytes([payload[0], payload[1]]);
    if magic != NEXMON_CSI_MAGIC {
        return Ok(None);
    }
    // Bytes 4..10 contain the 6-byte source MAC address: intentionally skipped and scrubbed.
    let chanspec = u16::from_le_bytes([payload[14], payload[15]]);
    let channel = chanspec & 0x00FF;

    let csi_bytes = &payload[NEXMON_HEADER_LEN..];
    if !csi_bytes.len().is_multiple_of(4) {
        return Err(bad("Nexmon CSI payload byte length is not a multiple of 4"));
    }
    let subcarriers = csi_bytes.len() / 4;
    if subcarriers == 0 || subcarriers > MAX_PCAP_SUBCARRIERS {
        return Err(bad(format!(
            "Nexmon CSI subcarrier count {subcarriers} outside 1..={MAX_PCAP_SUBCARRIERS}"
        )));
    }
    let bandwidth_mhz = match subcarriers {
        0..=64 => 20,
        65..=128 => 40,
        129..=256 => 80,
        _ => 160,
    };

    let mut carriers = Vec::with_capacity(subcarriers);
    for chunk in csi_bytes.as_chunks::<4>().0 {
        let (re, im) = match encoding {
            NexmonEncoding::Int16Pairs => {
                let re = i16::from_le_bytes([chunk[0], chunk[1]]);
                let im = i16::from_le_bytes([chunk[2], chunk[3]]);
                (f32::from(re), f32::from(im))
            }
            NexmonEncoding::FloatAcphy12Bit => {
                let word = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                unpack_float_acphy_12bit(word)
            }
        };
        if !re.is_finite() || !im.is_finite() {
            return Err(bad("non-finite CSI subcarrier sample"));
        }
        carriers.push((re, im));
    }

    Ok(Some(ParsedNexmonPayload {
        carriers,
        channel,
        bandwidth_mhz,
    }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn bcm43684_float_acphy_round_trips_signed_mantissas_and_exponents() {
        let word = pack_float_acphy_12bit(-320, 512, -2);
        let (re, im) = unpack_float_acphy_12bit(word);
        assert!((re - (-80.0)).abs() < 1e-6);
        assert!((im - 128.0).abs() < 1e-6);

        let pos = pack_float_acphy_12bit(15, -7, 3);
        let (r2, i2) = unpack_float_acphy_12bit(pos);
        assert!((r2 - 120.0).abs() < 1e-6);
        assert!((i2 - (-56.0)).abs() < 1e-6);
    }

    #[test]
    fn parses_int16_and_bcm43684_pcaps_and_scrubs_macs() {
        let carriers: Vec<(i16, i16)> = (0..64).map(|k| (40 + k, -20 + k)).collect();
        let rows = [
            NexmonSynthFrame {
                ts_us: 10_000,
                rssi: -55,
                seq: 1,
                carriers: carriers.as_slice(),
            },
            NexmonSynthFrame {
                ts_us: 20_000,
                rssi: -54,
                seq: 2,
                carriers: carriers.as_slice(),
            },
        ];
        let secret_mac = [0xDE, 0xAD, 0xBE, 0xEF, 0x42, 0x99];

        for encoding in [NexmonEncoding::Int16Pairs, NexmonEncoding::FloatAcphy12Bit] {
            let pcap = encode_nexmon_pcap(&rows, encoding, secret_mac);
            assert!(looks_like_pcap(&pcap));
            let parsed = parse_nexmon_pcap_bytes(&pcap, encoding, SourceKind::Synthetic).unwrap();
            assert_eq!(parsed.frames.len(), 2);
            assert_eq!(parsed.scrubbed_mac_count, 2);
            assert_eq!(parsed.dropped_non_monotonic, 0);
            assert_eq!(parsed.frames[0].timestamp.monotonic.as_ns(), 0);
            assert_eq!(parsed.frames[1].timestamp.monotonic.as_ns(), 10_000_000);
            assert_eq!(parsed.frames[0].subcarriers().len(), 64);
            assert_eq!(parsed.frames[0].subcarriers()[0], (40.0, -20.0));
            assert_eq!(parsed.frames[0].bandwidth_mhz, 20);
            assert_eq!(parsed.frames[0].channel, 0x24);
            let debug_repr = format!("{parsed:?}");
            assert!(!debug_repr.contains("de:ad:be:ef"));
            assert!(!debug_repr.contains("DEAD"));
        }
    }

    #[test]
    fn drops_non_monotonic_timestamps_and_rejects_malformed_pcaps() {
        let carriers: Vec<(i16, i16)> = vec![(10, 5); 64];
        let rows = [
            NexmonSynthFrame {
                ts_us: 50_000,
                rssi: -50,
                seq: 1,
                carriers: carriers.as_slice(),
            },
            NexmonSynthFrame {
                ts_us: 30_000,
                rssi: -50,
                seq: 2,
                carriers: carriers.as_slice(),
            },
            NexmonSynthFrame {
                ts_us: 60_000,
                rssi: -50,
                seq: 3,
                carriers: carriers.as_slice(),
            },
        ];
        let pcap = encode_nexmon_pcap(&rows, NexmonEncoding::Int16Pairs, [1, 2, 3, 4, 5, 6]);
        let parsed =
            parse_nexmon_pcap_bytes(&pcap, NexmonEncoding::Int16Pairs, SourceKind::Synthetic)
                .unwrap();
        assert_eq!(parsed.frames.len(), 2);
        assert_eq!(parsed.dropped_non_monotonic, 1);
        assert_eq!(parsed.frames[1].timestamp.monotonic.as_ns(), 10_000_000);

        // Truncated header / bad magic fail closed.
        assert!(!looks_like_pcap(b"not a pcap"));
        assert!(
            parse_nexmon_pcap_bytes(b"short", NexmonEncoding::Int16Pairs, SourceKind::Synthetic)
                .is_err()
        );
        let mut truncated = pcap.clone();
        truncated.truncate(pcap.len() - 5);
        assert!(
            parse_nexmon_pcap_bytes(
                &truncated,
                NexmonEncoding::Int16Pairs,
                SourceKind::Synthetic
            )
            .is_err()
        );
    }
}
