//! Zero-dependency NumPy `.npz` / `.npy` CSI archive reader (Issue #23 software foundation).
//!
//! Reads compressed (`deflate`, method 8) or uncompressed (`stored`, method 0) `.npz` ZIP
//! archives containing NumPy `.npy` v1.0 / v2.0 / v3.0 arrays without external crates.
//!
//! Privacy & safety invariants:
//! - Hard byte caps prevent zip-bomb or malformed-header memory exhaustion.
//! - Any MAC address, SSID, `device_id`, or host metadata arrays present in an archive
//!   are ignored and never retained in memory.
//! - Supports `csi_data.npy` (`int8[N, 2*SC]` or `float32[N, 2*SC]` interleaved I/Q pairs)
//!   and optional timestamp arrays (`device_ticks_us.npy`, `timestamps_us.npy`,
//!   `timestamps_ms.npy`, `ts_ms.npy`).

use crate::csi_frame::CsiFrame;
use crate::error::CoreError;
use crate::mat_file::inflate;
use crate::provenance::SourceKind;
use crate::units::{MonotonicNs, TimestampPair, TimestampProvenance};

/// Maximum accepted `.npz` archive size (128 MiB).
pub const MAX_NPZ_FILE_BYTES: usize = 128 * 1024 * 1024;
/// Maximum uncompressed bytes allowed for a single `.npy` entry (64 MiB).
pub const MAX_NPZ_ENTRY_BYTES: usize = 64 * 1024 * 1024;
/// Maximum number of frames decoded from one `.npz` file.
pub const MAX_NPZ_FRAMES: usize = 500_000;
/// Maximum number of ZIP Central Directory entries allowed in an `.npz` archive.
pub const MAX_ZIP_ENTRIES: usize = 1_024;
/// Maximum combined uncompressed bytes extracted from one `.npz` archive (128 MiB).
pub const MAX_NPZ_TOTAL_UNCOMPRESSED_BYTES: usize = 128 * 1024 * 1024;
/// Maximum subcarrier count per frame decoded from `csi_data.npy`.
pub const MAX_NPZ_SUBCARRIERS: usize = 2_048;

/// Supported NumPy scalar data types for CSI and timestamp arrays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NpyDtype {
    /// Signed 8-bit integer (`|i1`, `<i1`, `i1`).
    I8,
    /// Little-endian signed 16-bit integer (`<i2`, `=i2`).
    I16,
    /// Little-endian unsigned 32-bit integer (`<u4`, `=u4`).
    U32,
    /// Little-endian signed 32-bit integer (`<i4`, `=i4`).
    I32,
    /// Little-endian IEEE 754 float32 (`<f4`).
    F32,
    /// Little-endian IEEE 754 float64 (`<f8`).
    F64,
    /// Little-endian unsigned 64-bit integer (`<u8`).
    U64,
    /// Little-endian signed 64-bit integer (`<i8`).
    I64,
}

impl NpyDtype {
    fn from_descr(descr: &str) -> Result<Self, CoreError> {
        match descr {
            "|i1" | "<i1" | ">i1" | "i1" => Ok(Self::I8),
            "<i2" | "=i2" => Ok(Self::I16),
            "<u4" | "=u4" => Ok(Self::U32),
            "<i4" | "=i4" => Ok(Self::I32),
            "<f4" | "=f4" => Ok(Self::F32),
            "<f8" | "=f8" => Ok(Self::F64),
            "<u8" | "=u8" => Ok(Self::U64),
            "<i8" | "=i8" => Ok(Self::I64),
            other => Err(CoreError::Format(format!(
                "unsupported .npy dtype '{other}' (expected i1, <i2, <u4, <i4, <f4, <f8, <u8, or <i8)"
            ))),
        }
    }

    const fn byte_width(self) -> usize {
        match self {
            Self::I8 => 1,
            Self::I16 => 2,
            Self::U32 | Self::I32 | Self::F32 => 4,
            Self::F64 | Self::U64 | Self::I64 => 8,
        }
    }
}

/// Standard IEEE 802.3 CRC-32 checksum used by ZIP archives.
#[must_use]
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Parsed `.npy` array header and raw C-order payload bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NpyArray<'a> {
    /// Element dtype.
    pub dtype: NpyDtype,
    /// Row-major (C-order) shape dimensions.
    pub shape: Vec<usize>,
    /// Raw little-endian payload slice.
    pub data: &'a [u8],
}

fn bad(msg: impl Into<String>) -> CoreError {
    CoreError::Format(format!("invalid .npz/.npy CSI archive: {}", msg.into()))
}

fn read_u16_le(bytes: &[u8], off: usize) -> Result<u16, CoreError> {
    let s = bytes
        .get(off..off + 2)
        .ok_or_else(|| bad("truncated u16 header"))?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn read_u32_le(bytes: &[u8], off: usize) -> Result<u32, CoreError> {
    let s = bytes
        .get(off..off + 4)
        .ok_or_else(|| bad("truncated u32 header"))?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// Check whether `bytes` starts with a ZIP local file header (`PK\x03\x04`).
#[must_use]
pub fn looks_like_npz(bytes: &[u8]) -> bool {
    bytes.starts_with(b"PK\x03\x04")
}

/// Extract named entries from a minimal `.npz` ZIP archive (prefers Central Directory).
fn read_zip_entries(bytes: &[u8], wanted: &[&str]) -> Result<Vec<(String, Vec<u8>)>, CoreError> {
    if bytes.len() > MAX_NPZ_FILE_BYTES {
        return Err(bad("archive exceeds 128 MiB limit"));
    }
    if !looks_like_npz(bytes) {
        return Err(bad("missing ZIP signature"));
    }

    // Locate End of Central Directory (EOCD) near the tail (supports up to 64 KiB comment).
    let search_start = bytes.len().saturating_sub(65_557);
    let mut eocd_off = None;
    for i in (search_start..=bytes.len().saturating_sub(22)).rev() {
        if bytes.get(i..i + 4) == Some(b"PK\x05\x06") {
            eocd_off = Some(i);
            break;
        }
    }

    let mut out: Vec<(String, Vec<u8>)> = Vec::new();
    let mut total_unpacked = 0usize;
    if let Some(eocd) = eocd_off {
        let count = usize::from(read_u16_le(bytes, eocd + 10)?);
        if count > MAX_ZIP_ENTRIES {
            return Err(bad(format!(
                "archive declares {count} entries (exceeds {MAX_ZIP_ENTRIES} limit)"
            )));
        }
        let cd_size = read_u32_le(bytes, eocd + 12)? as usize;
        let cd_off = read_u32_le(bytes, eocd + 16)? as usize;
        let cd_end = cd_off
            .checked_add(cd_size)
            .ok_or_else(|| bad("central directory overflow"))?;
        if cd_end > bytes.len() {
            return Err(bad("central directory truncated"));
        }
        let mut cur = cd_off;
        for _ in 0..count {
            if bytes.get(cur..cur.saturating_add(4)) != Some(b"PK\x01\x02") {
                return Err(bad("bad central directory entry signature"));
            }
            let method = read_u16_le(
                bytes,
                cur.checked_add(10).ok_or_else(|| bad("offset overflow"))?,
            )?;
            let expected_crc = read_u32_le(
                bytes,
                cur.checked_add(16).ok_or_else(|| bad("offset overflow"))?,
            )?;
            let comp_size = read_u32_le(
                bytes,
                cur.checked_add(20).ok_or_else(|| bad("offset overflow"))?,
            )? as usize;
            let uncomp_size = read_u32_le(
                bytes,
                cur.checked_add(24).ok_or_else(|| bad("offset overflow"))?,
            )? as usize;
            let name_len = usize::from(read_u16_le(
                bytes,
                cur.checked_add(28).ok_or_else(|| bad("offset overflow"))?,
            )?);
            let extra_len = usize::from(read_u16_le(
                bytes,
                cur.checked_add(30).ok_or_else(|| bad("offset overflow"))?,
            )?);
            let comment_len = usize::from(read_u16_le(
                bytes,
                cur.checked_add(32).ok_or_else(|| bad("offset overflow"))?,
            )?);
            let local_off = read_u32_le(
                bytes,
                cur.checked_add(42).ok_or_else(|| bad("offset overflow"))?,
            )? as usize;
            let name_start = cur
                .checked_add(46)
                .ok_or_else(|| bad("central directory name offset overflow"))?;
            let name_end = name_start
                .checked_add(name_len)
                .ok_or_else(|| bad("central directory name length overflow"))?;
            let name = std::str::from_utf8(
                bytes
                    .get(name_start..name_end)
                    .ok_or_else(|| bad("truncated entry name"))?,
            )
            .map_err(|_| bad("non-UTF-8 ZIP entry name"))?;
            cur = name_end
                .checked_add(extra_len)
                .and_then(|v| v.checked_add(comment_len))
                .ok_or_else(|| bad("central directory record advance overflow"))?;

            if !wanted.contains(&name) || out.iter().any(|(n, _)| n == name) {
                continue;
            }
            if uncomp_size > MAX_NPZ_ENTRY_BYTES {
                return Err(bad(format!(
                    "entry '{name}' claims {uncomp_size} bytes (exceeds 64 MiB limit)"
                )));
            }
            if bytes.get(local_off..local_off.saturating_add(4)) != Some(b"PK\x03\x04") {
                return Err(bad("bad local file header signature"));
            }
            let l_name_len = usize::from(read_u16_le(
                bytes,
                local_off
                    .checked_add(26)
                    .ok_or_else(|| bad("offset overflow"))?,
            )?);
            let l_extra_len = usize::from(read_u16_le(
                bytes,
                local_off
                    .checked_add(28)
                    .ok_or_else(|| bad("offset overflow"))?,
            )?);
            let data_start = local_off
                .checked_add(30)
                .and_then(|v| v.checked_add(l_name_len))
                .and_then(|v| v.checked_add(l_extra_len))
                .ok_or_else(|| bad("local data offset overflow"))?;
            let data_end = data_start
                .checked_add(comp_size)
                .ok_or_else(|| bad("entry length overflow"))?;
            let payload = bytes
                .get(data_start..data_end)
                .ok_or_else(|| bad("truncated ZIP entry payload"))?;
            let unpacked = unpack_entry(method, payload, uncomp_size, expected_crc, name)?;
            total_unpacked = total_unpacked
                .checked_add(unpacked.len())
                .filter(|&t| t <= MAX_NPZ_TOTAL_UNCOMPRESSED_BYTES)
                .ok_or_else(|| bad("combined uncompressed entries exceed 128 MiB limit"))?;
            out.push((name.to_owned(), unpacked));
        }
    } else {
        // Fallback: walk sequential local file headers (for streams without EOCD).
        let mut cur = 0usize;
        let mut seen = 0usize;
        while bytes.get(cur..cur.saturating_add(4)) == Some(b"PK\x03\x04") {
            seen += 1;
            if seen > MAX_ZIP_ENTRIES {
                return Err(bad("archive exceeds maximum local entry count"));
            }
            let method = read_u16_le(
                bytes,
                cur.checked_add(8).ok_or_else(|| bad("offset overflow"))?,
            )?;
            let expected_crc = read_u32_le(
                bytes,
                cur.checked_add(14).ok_or_else(|| bad("offset overflow"))?,
            )?;
            let comp_size = read_u32_le(
                bytes,
                cur.checked_add(18).ok_or_else(|| bad("offset overflow"))?,
            )? as usize;
            let uncomp_size = read_u32_le(
                bytes,
                cur.checked_add(22).ok_or_else(|| bad("offset overflow"))?,
            )? as usize;
            let name_len = usize::from(read_u16_le(
                bytes,
                cur.checked_add(26).ok_or_else(|| bad("offset overflow"))?,
            )?);
            let extra_len = usize::from(read_u16_le(
                bytes,
                cur.checked_add(28).ok_or_else(|| bad("offset overflow"))?,
            )?);
            let name_start = cur
                .checked_add(30)
                .ok_or_else(|| bad("local name offset overflow"))?;
            let name_end = name_start
                .checked_add(name_len)
                .ok_or_else(|| bad("local name length overflow"))?;
            let name = std::str::from_utf8(
                bytes
                    .get(name_start..name_end)
                    .ok_or_else(|| bad("truncated local entry name"))?,
            )
            .map_err(|_| bad("non-UTF-8 ZIP entry name"))?;
            let data_start = name_end
                .checked_add(extra_len)
                .ok_or_else(|| bad("local data offset overflow"))?;
            let data_end = data_start
                .checked_add(comp_size)
                .ok_or_else(|| bad("entry length overflow"))?;
            if data_end <= cur {
                return Err(bad("non-advancing ZIP local entry"));
            }
            if wanted.contains(&name) && !out.iter().any(|(n, _)| n == name) {
                if uncomp_size > MAX_NPZ_ENTRY_BYTES {
                    return Err(bad("entry exceeds 64 MiB limit"));
                }
                let payload = bytes
                    .get(data_start..data_end)
                    .ok_or_else(|| bad("truncated local entry payload"))?;
                let unpacked = unpack_entry(method, payload, uncomp_size, expected_crc, name)?;
                total_unpacked = total_unpacked
                    .checked_add(unpacked.len())
                    .filter(|&t| t <= MAX_NPZ_TOTAL_UNCOMPRESSED_BYTES)
                    .ok_or_else(|| bad("combined uncompressed entries exceed 128 MiB limit"))?;
                out.push((name.to_owned(), unpacked));
            }
            cur = data_end;
        }
    }
    Ok(out)
}

fn unpack_entry(
    method: u16,
    payload: &[u8],
    declared_len: usize,
    expected_crc: u32,
    name: &str,
) -> Result<Vec<u8>, CoreError> {
    let limit = MAX_NPZ_ENTRY_BYTES;
    let unpacked = match method {
        0 => {
            if payload.len() > limit {
                return Err(bad("stored entry exceeds 64 MiB limit"));
            }
            payload.to_vec()
        }
        8 => {
            let data = inflate(payload, limit)?;
            if declared_len > 0 && data.len() != declared_len {
                return Err(bad("decompressed length mismatch"));
            }
            data
        }
        other => {
            return Err(bad(format!(
                "unsupported ZIP compression method {other} (expected 0=stored or 8=deflate)"
            )));
        }
    };
    if expected_crc != 0 && crc32(&unpacked) != expected_crc {
        return Err(bad(format!("CRC-32 mismatch for entry '{name}'")));
    }
    Ok(unpacked)
}

/// Parse a NumPy `.npy` v1.0 / v2.0 / v3.0 array buffer (C-order only).
pub fn parse_npy<'a>(bytes: &'a [u8]) -> Result<NpyArray<'a>, CoreError> {
    if bytes.len() < 10 || &bytes[0..6] != b"\x93NUMPY" {
        return Err(bad("missing \\x93NUMPY header"));
    }
    let major = bytes[6];
    let (hdr_len, hdr_start) = match major {
        1 => (usize::from(read_u16_le(bytes, 8)?), 10usize),
        2 | 3 => (read_u32_le(bytes, 8)? as usize, 12usize),
        other => return Err(bad(format!("unsupported .npy format version {other}"))),
    };
    let hdr_end = hdr_start
        .checked_add(hdr_len)
        .ok_or_else(|| bad("header length overflow"))?;
    let hdr_bytes = bytes
        .get(hdr_start..hdr_end)
        .ok_or_else(|| bad("truncated .npy header"))?;
    let hdr = std::str::from_utf8(hdr_bytes).map_err(|_| bad("non-UTF-8 .npy header"))?;

    if hdr.contains("'fortran_order': True") || hdr.contains("'fortran_order':True") {
        return Err(bad("fortran_order=True arrays are not supported"));
    }
    let descr = extract_quoted_field(hdr, "descr")
        .ok_or_else(|| bad("missing 'descr' field in .npy header"))?;
    let dtype = NpyDtype::from_descr(descr)?;
    let shape = extract_shape(hdr).ok_or_else(|| bad("missing 'shape' tuple in .npy header"))?;
    let mut elems = 1usize;
    for &d in &shape {
        elems = elems
            .checked_mul(d)
            .ok_or_else(|| bad("shape element count overflow"))?;
    }
    let expected = elems
        .checked_mul(dtype.byte_width())
        .ok_or_else(|| bad("payload byte count overflow"))?;
    let data = bytes
        .get(hdr_end..hdr_end.saturating_add(expected))
        .ok_or_else(|| bad("truncated .npy array payload"))?;
    Ok(NpyArray { dtype, shape, data })
}

fn extract_quoted_field<'a>(hdr: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("'{key}':");
    let after = hdr.split_once(&needle)?.1.trim_start();
    let quote = after.chars().next()?;
    if quote != '\'' && quote != '"' {
        return None;
    }
    let rest = &after[1..];
    let end = rest.find(quote)?;
    Some(&rest[..end])
}

fn extract_shape(hdr: &str) -> Option<Vec<usize>> {
    let after = hdr.split_once("'shape':")?.1.trim_start();
    let inner = after.strip_prefix('(')?.split_once(')')?.0;
    let mut dims = Vec::new();
    for tok in inner.split(',') {
        let t = tok.trim();
        if t.is_empty() {
            continue;
        }
        dims.push(t.parse::<usize>().ok()?);
    }
    Some(dims)
}

fn read_timestamps_us(arr: &NpyArray<'_>, scale_to_us: u64) -> Result<Vec<u64>, CoreError> {
    if arr.shape.len() != 1 {
        return Err(bad("timestamp array must be 1D"));
    }
    let n = arr.shape[0];
    // Device clocks can exceed the exact integer range of f64.
    let scale = |raw: u64| {
        raw.checked_mul(scale_to_us)
            .ok_or_else(|| bad("timestamp exceeds microsecond range"))
    };
    let mut out = Vec::with_capacity(n);
    match arr.dtype {
        NpyDtype::U64 => {
            for chunk in arr.data.as_chunks::<8>().0.iter().take(n) {
                let raw = u64::from_le_bytes(*chunk);
                out.push(scale(raw)?);
            }
        }
        NpyDtype::I64 => {
            for chunk in arr.data.as_chunks::<8>().0.iter().take(n) {
                let raw = i64::from_le_bytes(*chunk).max(0) as u64;
                out.push(scale(raw)?);
            }
        }
        NpyDtype::F64 => {
            for chunk in arr.data.as_chunks::<8>().0.iter().take(n) {
                let v = f64::from_le_bytes(*chunk);
                if !v.is_finite() {
                    return Err(bad("non-finite timestamp in .npy"));
                }
                out.push((v * scale_to_us as f64).round().max(0.0) as u64);
            }
        }
        NpyDtype::F32 => {
            for chunk in arr.data.as_chunks::<4>().0.iter().take(n) {
                let v = f64::from(f32::from_le_bytes(*chunk));
                if !v.is_finite() {
                    return Err(bad("non-finite timestamp in .npy"));
                }
                out.push((v * scale_to_us as f64).round().max(0.0) as u64);
            }
        }
        NpyDtype::U32 => {
            for chunk in arr.data.as_chunks::<4>().0.iter().take(n) {
                let raw = u32::from_le_bytes(*chunk);
                out.push(scale(u64::from(raw))?);
            }
        }
        NpyDtype::I32 => {
            for chunk in arr.data.as_chunks::<4>().0.iter().take(n) {
                let raw = i32::from_le_bytes(*chunk).max(0) as u64;
                out.push(scale(raw)?);
            }
        }
        NpyDtype::I8 | NpyDtype::I16 => {
            return Err(bad("timestamp array cannot have int8/int16 dtype"));
        }
    }
    Ok(out)
}

/// Parse a privacy-scrubbed `.npz` CSI archive into [`CsiFrame`] values.
///
/// Only `csi_data.npy` and an optional timestamp array (`device_ticks_us.npy`,
/// `timestamps_us.npy`, `timestamps_ms.npy`, or `ts_ms.npy`) are extracted; any
/// MAC address, SSID, `device_id`, or host metadata arrays are ignored completely.
pub fn parse_npz_csi_bytes(bytes: &[u8], source: SourceKind) -> Result<Vec<CsiFrame>, CoreError> {
    let wanted = [
        "csi_data.npy",
        "device_ticks_us.npy",
        "timestamps_us.npy",
        "timestamps_ms.npy",
        "ts_ms.npy",
    ];
    let entries = read_zip_entries(bytes, &wanted)?;
    let (_, csi_bytes) = entries
        .iter()
        .find(|(name, _)| name == "csi_data.npy")
        .ok_or_else(|| bad("archive does not contain 'csi_data.npy'"))?;
    let csi = parse_npy(csi_bytes)?;
    if csi.shape.len() != 2 {
        return Err(bad("csi_data.npy must be 2D [frames, 2*subcarriers]"));
    }
    let n_frames = csi.shape[0];
    let cols = csi.shape[1];
    if n_frames == 0 || cols < 2 || !cols.is_multiple_of(2) {
        return Err(bad(
            "csi_data.npy must have >= 1 frame and an even number of I/Q columns",
        ));
    }
    if n_frames > MAX_NPZ_FRAMES {
        return Err(bad("csi_data.npy exceeds maximum frame count"));
    }
    let n_sc = cols / 2;
    if n_sc > MAX_NPZ_SUBCARRIERS {
        return Err(bad(format!(
            "csi_data.npy declares {n_sc} subcarriers (exceeds {MAX_NPZ_SUBCARRIERS} limit)"
        )));
    }

    let ts_us: Option<Vec<u64>> = if let Some((name, raw)) = entries.iter().find(|(n, _)| {
        matches!(
            n.as_str(),
            "device_ticks_us.npy" | "timestamps_us.npy" | "timestamps_ms.npy" | "ts_ms.npy"
        )
    }) {
        let arr = parse_npy(raw)?;
        if arr.shape != [n_frames] {
            return Err(bad(format!(
                "timestamp array '{name}' must have one value per frame ({n_frames})"
            )));
        }
        let scale = if name.ends_with("_ms.npy") { 1_000 } else { 1 };
        Some(read_timestamps_us(&arr, scale)?)
    } else {
        None
    };

    let t0 = ts_us.as_ref().and_then(|v| v.first().copied()).unwrap_or(0);
    let provenance = match source {
        SourceKind::Synthetic => TimestampProvenance::SyntheticDeterministic,
        SourceKind::Replay | SourceKind::Live => TimestampProvenance::DeviceClock,
    };

    let mut frames = Vec::with_capacity(n_frames);
    for fi in 0..n_frames {
        let mut sc = Vec::with_capacity(n_sc);
        match csi.dtype {
            NpyDtype::I8 => {
                let row = &csi.data[fi * cols..(fi + 1) * cols];
                for pair in row.as_chunks::<2>().0 {
                    // Interleaved (im, re) matches ESP32-style CSI; magnitudes are identical.
                    sc.push((f32::from(pair[1] as i8), f32::from(pair[0] as i8)));
                }
            }
            NpyDtype::F32 => {
                let row = &csi.data[fi * cols * 4..(fi + 1) * cols * 4];
                for chunk in row.as_chunks::<8>().0 {
                    let im = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                    let re = f32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
                    sc.push((re, im));
                }
            }
            NpyDtype::I16 => {
                let row = &csi.data[fi * cols * 2..(fi + 1) * cols * 2];
                for chunk in row.as_chunks::<4>().0 {
                    let im = i16::from_le_bytes([chunk[0], chunk[1]]);
                    let re = i16::from_le_bytes([chunk[2], chunk[3]]);
                    sc.push((f32::from(re), f32::from(im)));
                }
            }
            other => {
                return Err(bad(format!(
                    "csi_data.npy dtype {other:?} is not supported (expected int8, int16, or float32)"
                )));
            }
        }
        let elapsed_us = ts_us
            .as_ref()
            .map_or_else(|| (fi as u64) * 20_000, |v| v[fi].saturating_sub(t0));
        frames.push(CsiFrame::try_new(
            TimestampPair {
                monotonic: MonotonicNs::new(
                    elapsed_us
                        .checked_mul(1_000)
                        .ok_or_else(|| bad("elapsed time exceeds nanosecond range"))?,
                ),
                wall_utc: None,
                provenance,
            },
            sc,
            None,
            None,
            6,
            20,
            None,
        )?);
    }
    Ok(frames)
}

/// Build a tiny stored (method 0) `.npz` ZIP archive containing `(name, bytes)` entries.
#[cfg(test)]
pub(crate) fn build_stored_npz_for_test(entries: &[(&str, &[u8])]) -> Vec<u8> {
    build_zip_with_method(entries, 0)
}

/// Build a minimal `.npy` v1.0 byte buffer for tests and CLI self-verification.
pub fn encode_npy_i8_2d(rows: usize, cols: usize, values: &[i8]) -> Vec<u8> {
    let hdr = format!("{{'descr': '|i1', 'fortran_order': False, 'shape': ({rows}, {cols}), }}");
    encode_npy_raw(&hdr, values.iter().map(|&v| v as u8).collect())
}

/// Build a minimal `.npy` v1.0 `<u8` 1D timestamp byte buffer for tests and CLI self-verification.
pub fn encode_npy_u64_1d(values: &[u64]) -> Vec<u8> {
    let hdr = format!(
        "{{'descr': '<u8', 'fortran_order': False, 'shape': ({},), }}",
        values.len()
    );
    let mut raw = Vec::with_capacity(values.len() * 8);
    for &v in values {
        raw.extend_from_slice(&v.to_le_bytes());
    }
    encode_npy_raw(&hdr, raw)
}

/// Pack `(name, bytes)` entries into an uncompressed `.npz` archive (useful for tests & round-trips).
pub fn encode_stored_npz(entries: &[(&str, &[u8])]) -> Vec<u8> {
    build_zip_with_method(entries, 0)
}

fn encode_npy_raw(dict: &str, payload: Vec<u8>) -> Vec<u8> {
    let mut hdr = dict.as_bytes().to_vec();
    let total_unpadded = 10 + hdr.len() + 1;
    let pad = (64 - (total_unpadded % 64)) % 64;
    hdr.extend(std::iter::repeat_n(b' ', pad));
    hdr.push(b'\n');
    let mut out = Vec::with_capacity(10 + hdr.len() + payload.len());
    out.extend_from_slice(b"\x93NUMPY\x01\x00");
    out.extend_from_slice(&(hdr.len() as u16).to_le_bytes());
    out.extend_from_slice(&hdr);
    out.extend_from_slice(&payload);
    out
}

fn build_zip_with_method(entries: &[(&str, &[u8])], method: u16) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cd = Vec::new();
    for &(name, data) in entries {
        let local_off = out.len() as u32;
        let nb = name.as_bytes();
        let len = data.len() as u32;
        // Local file header
        out.extend_from_slice(b"PK\x03\x04");
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // mod time/date
        let crc = crc32(data);
        out.extend_from_slice(&crc.to_le_bytes()); // crc32
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(nb);
        out.extend_from_slice(data);

        // Central directory record
        cd.extend_from_slice(b"PK\x01\x02");
        cd.extend_from_slice(&20u16.to_le_bytes()); // version made by
        cd.extend_from_slice(&20u16.to_le_bytes()); // version needed
        cd.extend_from_slice(&0u16.to_le_bytes()); // flags
        cd.extend_from_slice(&method.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes()); // mod time/date
        cd.extend_from_slice(&crc.to_le_bytes()); // crc32
        cd.extend_from_slice(&len.to_le_bytes());
        cd.extend_from_slice(&len.to_le_bytes());
        cd.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes()); // extra
        cd.extend_from_slice(&0u16.to_le_bytes()); // comment
        cd.extend_from_slice(&0u16.to_le_bytes()); // disk
        cd.extend_from_slice(&0u16.to_le_bytes()); // int attrs
        cd.extend_from_slice(&0u32.to_le_bytes()); // ext attrs
        cd.extend_from_slice(&local_off.to_le_bytes());
        cd.extend_from_slice(nb);
    }
    let cd_off = out.len() as u32;
    let cd_len = cd.len() as u32;
    out.extend_from_slice(&cd);
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&0u16.to_le_bytes()); // disk
    out.extend_from_slice(&0u16.to_le_bytes()); // cd disk
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_len.to_le_bytes());
    out.extend_from_slice(&cd_off.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    /// Wrap raw bytes in an RFC 1951 type-0 (stored) deflate block to test method-8 ZIP unpacking.
    fn deflate_stored_block(data: &[u8]) -> Vec<u8> {
        let mut out = vec![0x01u8]; // BFINAL=1, BTYPE=00
        let len = data.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(data);
        out
    }

    #[test]
    fn integer_clocks_keep_single_microsecond_deltas_and_refuse_overflow() {
        let csi = encode_npy_i8_2d(2, 2, &[3, 4, 5, 6]);
        let decode = |name: &str, ticks: &[u64]| {
            let ts = encode_npy_u64_1d(ticks);
            let archive = build_stored_npz_for_test(&[("csi_data.npy", &csi), (name, &ts)]);
            parse_npz_csi_bytes(&archive, SourceKind::Replay)
        };
        let start = 1u64 << 53;
        let frames = decode("timestamps_us.npy", &[start, start + 1]).unwrap();
        assert_eq!(frames[1].timestamp.monotonic.as_ns(), 1_000);
        let frames = decode("ts_ms.npy", &[start, start + 1]).unwrap();
        assert_eq!(frames[1].timestamp.monotonic.as_ns(), 1_000_000);
        assert!(decode("ts_ms.npy", &[0, u64::MAX]).is_err());
        assert!(decode("timestamps_us.npy", &[0, u64::MAX]).is_err());
        assert!(decode("timestamps_us.npy", &[1]).is_err());
    }

    #[test]
    fn reads_stored_and_deflated_npz_and_ignores_mac_arrays() {
        let csi = encode_npy_i8_2d(2, 4, &[3, 4, 5, 12, 6, 8, 9, 12]);
        let ts = encode_npy_u64_1d(&[1_000_000, 1_050_000]);
        let mac_noise = b"AA:BB:CC:DD:EE:FF";
        let stored = build_stored_npz_for_test(&[
            ("mac_addr.npy", mac_noise),
            ("csi_data.npy", &csi),
            ("device_ticks_us.npy", &ts),
        ]);
        assert!(looks_like_npz(&stored));
        let frames = parse_npz_csi_bytes(&stored, SourceKind::Replay).unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].subcarriers().len(), 2);
        assert_eq!(frames[0].timestamp.monotonic.as_ns(), 0);
        assert_eq!(frames[1].timestamp.monotonic.as_ns(), 50_000_000);
        assert!((frames[0].amplitudes()[0] - 5.0).abs() < 1e-6);
        assert!((frames[0].amplitudes()[1] - 13.0).abs() < 1e-6);

        // Method-8 deflated ZIP entry via crate::mat_file::inflate
        let comp = deflate_stored_block(&csi);
        let mut z = Vec::new();
        let name = b"csi_data.npy";
        z.extend_from_slice(b"PK\x03\x04");
        z.extend_from_slice(&20u16.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(&8u16.to_le_bytes());
        z.extend_from_slice(&0u32.to_le_bytes());
        z.extend_from_slice(&0u32.to_le_bytes());
        z.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        z.extend_from_slice(&(csi.len() as u32).to_le_bytes());
        z.extend_from_slice(&(name.len() as u16).to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(name);
        z.extend_from_slice(&comp);
        let def_frames = parse_npz_csi_bytes(&z, SourceKind::Replay).unwrap();
        assert_eq!(def_frames.len(), 2);
        assert_eq!(def_frames[1].timestamp.monotonic.as_ns(), 20_000_000);
    }

    #[test]
    fn rejects_truncation_bad_dtype_and_oversized_entry_claims() {
        assert!(parse_npz_csi_bytes(b"not a zip", SourceKind::Replay).is_err());
        let bad_npy = b"\x93NUMPY\x01\x00\x20\x00{'descr': '<c8', 'shape': (1,2),}\n";
        assert!(parse_npy(bad_npy).is_err());

        // Zip bomb guard: claim 100 MiB uncompressed in central directory
        let mut bomb = build_stored_npz_for_test(&[("csi_data.npy", b"tiny")]);
        let cd_pos = bomb.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
        let huge = (100u32 * 1024 * 1024).to_le_bytes();
        bomb[cd_pos + 24..cd_pos + 28].copy_from_slice(&huge);
        assert!(parse_npz_csi_bytes(&bomb, SourceKind::Replay).is_err());

        // CRC-32 mismatch rejection
        let csi = encode_npy_i8_2d(1, 2, &[3, 4]);
        let mut bad_crc = build_stored_npz_for_test(&[("csi_data.npy", &csi)]);
        let cd_pos2 = bad_crc.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
        bad_crc[cd_pos2 + 16] ^= 0xFF;
        assert!(parse_npz_csi_bytes(&bad_crc, SourceKind::Replay).is_err());

        // Excessive Central Directory entry count rejected
        let mut many = build_stored_npz_for_test(&[("csi_data.npy", &csi)]);
        let eocd = many.windows(4).position(|w| w == b"PK\x05\x06").unwrap();
        many[eocd + 10..eocd + 12].copy_from_slice(&((MAX_ZIP_ENTRIES as u16) + 1).to_le_bytes());
        assert!(parse_npz_csi_bytes(&many, SourceKind::Replay).is_err());

        // Duplicate entry names are deduplicated (first entry wins)
        let csi2 = encode_npy_i8_2d(1, 2, &[6, 8]);
        let dup = build_stored_npz_for_test(&[("csi_data.npy", &csi), ("csi_data.npy", &csi2)]);
        let dup_frames = parse_npz_csi_bytes(&dup, SourceKind::Replay).unwrap();
        assert_eq!(dup_frames.len(), 1);
        assert!((dup_frames[0].amplitudes()[0] - 5.0).abs() < 1e-6);

        // Excessive subcarrier count rejected
        let wide_vals = vec![1i8; (MAX_NPZ_SUBCARRIERS + 1) * 2];
        let wide_npy = encode_npy_i8_2d(1, wide_vals.len(), &wide_vals);
        let wide_npz = build_stored_npz_for_test(&[("csi_data.npy", &wide_npy)]);
        assert!(parse_npz_csi_bytes(&wide_npz, SourceKind::Replay).is_err());
    }

    #[test]
    fn inflates_fixed_huffman_deflate_with_lz77_backref_and_checks_crc32() {
        // Minimal bit writer for RFC 1951 fixed Huffman (LSB-first)
        struct BitW {
            bytes: Vec<u8>,
            cur: u8,
            nbits: u8,
        }
        impl BitW {
            fn push_lsb(&mut self, val: u32, n: u8) {
                for i in 0..n {
                    self.cur |= (((val >> i) & 1) as u8) << self.nbits;
                    self.nbits += 1;
                    if self.nbits == 8 {
                        self.bytes.push(self.cur);
                        self.cur = 0;
                        self.nbits = 0;
                    }
                }
            }
            fn push_msb(&mut self, val: u32, n: u8) {
                for i in (0..n).rev() {
                    self.push_lsb((val >> i) & 1, 1);
                }
            }
            fn lit(&mut self, b: u8) {
                if b <= 143 {
                    self.push_msb(0x30 + u32::from(b), 8);
                } else {
                    self.push_msb(0x190 + u32::from(b - 144), 9);
                }
            }
            fn finish(mut self) -> Vec<u8> {
                if self.nbits > 0 {
                    self.bytes.push(self.cur);
                }
                self.bytes
            }
        }
        // Encode a small repeated byte pattern "ABCABC" using fixed Huffman + LZ77 (len=3, dist=3).
        let mut bw = BitW {
            bytes: Vec::new(),
            cur: 0,
            nbits: 0,
        };
        bw.push_lsb(1, 1); // BFINAL=1
        bw.push_lsb(1, 2); // BTYPE=01 (fixed Huffman)
        for &b in b"ABC" {
            bw.lit(b);
        }
        bw.push_msb(1, 7); // sym 257 (length 3)
        bw.push_msb(2, 5); // dist code 2 (distance 3)
        bw.push_msb(0, 7); // sym 256 (end of block)
        let comp = bw.finish();
        let inflated = inflate(&comp, 64).unwrap();
        assert_eq!(inflated, b"ABCABC");
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }
}
