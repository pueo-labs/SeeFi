//! Reader for MATLAB 5 `.mat` files, for published datasets.
//!
//! Supports what those files use: numeric matrices and cell arrays, plain or zlib-compressed,
//! little-endian. Anything else is an error. Sizes are limited, because a small compressed file
//! can unpack to a very large one.

use crate::error::CoreError;

/// Largest unpacked variable, in bytes.
const MAX_UNPACKED: usize = 512 << 20;
/// Cells may hold cells. Real files use two levels.
const MAX_DEPTH: usize = 8;

/// One variable or cell.
#[derive(Debug, Clone, PartialEq)]
pub enum MatValue {
    /// Row count and values, column by column.
    Numbers(usize, Vec<f64>),
    /// Cells, column by column.
    Cells(Vec<MatValue>),
}

impl MatValue {
    /// The numbers, or an error for a cell array.
    pub fn numbers(&self) -> Result<&[f64], CoreError> {
        match self {
            Self::Numbers(_, v) => Ok(v),
            Self::Cells(_) => Err(bad("expected numbers, found cells")),
        }
    }

    /// The cells, or an error for a matrix.
    pub fn cells(&self) -> Result<&[Self], CoreError> {
        match self {
            Self::Cells(v) => Ok(v),
            Self::Numbers(..) => Err(bad("expected cells, found numbers")),
        }
    }
}

fn bad(what: &str) -> CoreError {
    CoreError::Format(format!("MAT file: {what}"))
}

/// Read every variable with its name.
pub fn read_mat(file: &[u8]) -> Result<Vec<(String, MatValue)>, CoreError> {
    if file.len() < 128 || &file[126..128] != b"IM" {
        return Err(bad("not a little-endian version 5 file"));
    }
    let mut rest = &file[128..];
    let mut out = Vec::new();
    let mut budget = MAX_UNPACKED;
    while !rest.is_empty() {
        let (kind, data) = element(&mut rest)?;
        match kind {
            14 => out.push(matrix(data, 0, &mut budget)?),
            15 => {
                // Two header bytes, then deflate data, then a checksum.
                let packed = data.get(2..).ok_or_else(|| bad("short compressed data"))?;
                let unpacked = inflate(packed, budget)?;
                let (kind, data) = element(&mut unpacked.as_slice())?;
                if kind != 14 {
                    return Err(bad("compressed data is not a matrix"));
                }
                out.push(matrix(data, 0, &mut budget)?);
            }
            _ => return Err(bad("unexpected element")),
        }
    }
    Ok(out)
}

/// Take one tagged element off the front.
fn element<'a>(rest: &mut &'a [u8]) -> Result<(u32, &'a [u8]), CoreError> {
    let word = |at: usize| {
        rest.get(at..at + 4)
            .and_then(|b| b.try_into().ok())
            .map(u32::from_le_bytes)
            .ok_or_else(|| bad("cut off"))
    };
    let tag = word(0)?;
    // Small elements keep their size in the tag and their data in the same eight bytes.
    let (kind, start, len, next): (u32, usize, usize, usize) = if tag >> 16 != 0 {
        (tag & 0xFFFF, 4, (tag >> 16) as usize, 8)
    } else {
        let len = word(4)? as usize;
        let padded = if tag == 15 {
            len
        } else {
            len.checked_next_multiple_of(8)
                .ok_or_else(|| bad("bad size"))?
        };
        (tag, 8, len, padded.saturating_add(8))
    };
    let data = start
        .checked_add(len)
        .and_then(|end| rest.get(start..end))
        .ok_or_else(|| bad("cut off"))?;
    *rest = rest.get(next..).unwrap_or_default();
    Ok((kind, data))
}

fn matrix(
    mut data: &[u8],
    depth: usize,
    budget: &mut usize,
) -> Result<(String, MatValue), CoreError> {
    if depth > MAX_DEPTH {
        return Err(bad("cells nested too deeply"));
    }
    let data = &mut data;
    let class = element(data)?.1.first().copied().unwrap_or(0);
    let dims = element(data)?.1;
    let rows = dims
        .get(..4)
        .and_then(|b| b.try_into().ok())
        .map_or(0, u32::from_le_bytes) as usize;
    let name = String::from_utf8_lossy(element(data)?.1).into_owned();
    match class {
        1 => {
            let mut cells = Vec::new();
            while !data.is_empty() {
                let (kind, cell) = element(data)?;
                if kind != 14 {
                    return Err(bad("a cell is not a matrix"));
                }
                spend(budget, size_of::<MatValue>())?;
                cells.push(matrix(cell, depth + 1, budget)?.1);
            }
            Ok((name, MatValue::Cells(cells)))
        }
        6..=15 => {
            if data.is_empty() {
                return Ok((name, MatValue::Numbers(rows, Vec::new())));
            }
            let (kind, raw) = element(data)?;
            Ok((name, MatValue::Numbers(rows, numbers(kind, raw, budget)?)))
        }
        _ => Err(bad("only numbers and cells are supported")),
    }
}

/// Take `bytes` of memory from what the whole file may still use.
fn spend(budget: &mut usize, bytes: usize) -> Result<(), CoreError> {
    *budget = budget
        .checked_sub(bytes)
        .ok_or_else(|| bad("needs too much memory"))?;
    Ok(())
}

fn numbers(kind: u32, raw: &[u8], budget: &mut usize) -> Result<Vec<f64>, CoreError> {
    let width = match kind {
        1 | 2 => 1,
        3 | 4 => 2,
        5..=7 => 4,
        _ => 8,
    };
    // Every number becomes an `f64`, whatever its size in the file.
    spend(budget, (raw.len() / width).saturating_mul(size_of::<f64>()))?;
    macro_rules! read {
        ($t:ty) => {
            raw.chunks_exact(size_of::<$t>())
                .filter_map(|b| b.try_into().ok())
                .map(|b| <$t>::from_le_bytes(b) as f64)
                .collect()
        };
    }
    Ok(match kind {
        1 => read!(i8),
        2 => read!(u8),
        3 => read!(i16),
        4 => read!(u16),
        5 => read!(i32),
        6 => read!(u32),
        7 => read!(f32),
        9 => read!(f64),
        _ => return Err(bad("unsupported number type")),
    })
}

struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn take(&mut self, count: u32) -> Result<usize, CoreError> {
        let mut v = 0;
        for i in 0..count {
            let byte = self
                .data
                .get(self.at / 8)
                .ok_or_else(|| bad("compressed data ends early"))?;
            v |= usize::from(byte >> (self.at % 8) & 1) << i;
            self.at += 1;
        }
        Ok(v)
    }
}

/// Canonical Huffman code: how many symbols have each length, and the symbols in code order.
struct Code {
    count: [usize; 16],
    symbols: Vec<usize>,
}

impl Code {
    fn new(lengths: &[usize]) -> Self {
        let mut count = [0; 16];
        for &l in lengths {
            count[l] += 1;
        }
        count[0] = 0;
        let mut symbols: Vec<usize> = (0..lengths.len()).filter(|&s| lengths[s] > 0).collect();
        symbols.sort_by_key(|&s| lengths[s]);
        Self { count, symbols }
    }

    fn read(&self, bits: &mut Bits<'_>) -> Result<usize, CoreError> {
        let (mut code, mut first, mut index) = (0, 0, 0);
        for count in &self.count[1..] {
            code |= bits.take(1)?;
            if code < first + count {
                return self
                    .symbols
                    .get(index + code - first)
                    .copied()
                    .ok_or_else(|| bad("bad compressed data"));
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err(bad("bad compressed data"))
    }
}

/// Unpack raw deflate data (RFC 1951).
pub(crate) fn inflate(data: &[u8], limit: usize) -> Result<Vec<u8>, CoreError> {
    const LENGTH: [usize; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const DISTANCE: [usize; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let broken = || bad("bad compressed data");
    let mut bits = Bits { data, at: 0 };
    let mut out: Vec<u8> = Vec::new();
    loop {
        let last = bits.take(1)? == 1;
        let (symbols, distances) = match bits.take(2)? {
            0 => {
                bits.at = bits.at.next_multiple_of(8);
                let len = bits.take(16)?;
                bits.take(16)?;
                let start = bits.at / 8;
                let raw = data.get(start..start + len).ok_or_else(broken)?;
                if out.len() + len > limit {
                    return Err(bad("unpacks to too much data"));
                }
                out.extend_from_slice(raw);
                bits.at += len * 8;
                if last {
                    return Ok(out);
                }
                continue;
            }
            1 => {
                let mut l = [8; 288];
                l[144..256].fill(9);
                l[256..280].fill(7);
                (Code::new(&l), Code::new(&[5; 30]))
            }
            2 => {
                let (n, d, c) = (bits.take(5)? + 257, bits.take(5)? + 1, bits.take(4)? + 4);
                let mut l = [0; 19];
                for &slot in &ORDER[..c] {
                    l[slot] = bits.take(3)?;
                }
                let code = Code::new(&l);
                let mut l: Vec<usize> = Vec::with_capacity(n + d);
                while l.len() < n + d {
                    let (value, times) = match code.read(&mut bits)? {
                        16 => (*l.last().ok_or_else(broken)?, 3 + bits.take(2)?),
                        17 => (0, 3 + bits.take(3)?),
                        18 => (0, 11 + bits.take(7)?),
                        v => (v, 1),
                    };
                    l.extend(std::iter::repeat_n(value, times));
                }
                if l.len() != n + d {
                    return Err(broken());
                }
                (Code::new(&l[..n]), Code::new(&l[n..]))
            }
            _ => return Err(broken()),
        };
        loop {
            let s = symbols.read(&mut bits)?;
            if s < 256 {
                out.push(s as u8);
            } else if s == 256 {
                break;
            } else {
                let i = s - 257;
                let extra = if (8..28).contains(&i) { i / 4 - 1 } else { 0 };
                let len = LENGTH.get(i).ok_or_else(broken)? + bits.take(extra as u32)?;
                let i = distances.read(&mut bits)?;
                let extra = if i < 4 { 0 } else { i / 2 - 1 };
                let back = DISTANCE.get(i).ok_or_else(broken)? + bits.take(extra as u32)?;
                let from = out.len().checked_sub(back).ok_or_else(broken)?;
                for k in from..from + len {
                    out.push(out[k]);
                }
            }
            if out.len() > limit {
                return Err(bad("unpacks to too much data"));
            }
        }
        if last {
            return Ok(out);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn tagged(kind: u32, data: &[u8]) -> Vec<u8> {
        let mut out = [kind.to_le_bytes(), (data.len() as u32).to_le_bytes()].concat();
        out.extend_from_slice(data);
        out.resize(out.len().next_multiple_of(8), 0);
        out
    }

    fn plain(class: u32, name: &str, body: &[u8]) -> Vec<u8> {
        let dims = [2_u32.to_le_bytes(), 1_u32.to_le_bytes()].concat();
        tagged(
            14,
            &[
                tagged(6, &[class.to_le_bytes(), [0; 4]].concat()),
                tagged(5, &dims),
                tagged(1, name.as_bytes()),
                body.to_vec(),
            ]
            .concat(),
        )
    }

    fn file(body: &[u8]) -> Vec<u8> {
        let mut f = vec![b' '; 124];
        f.extend_from_slice(&[0, 1, b'I', b'M']);
        f.extend_from_slice(body);
        f
    }

    #[test]
    fn numbers_and_cells_are_read() {
        let doubles = [1.5_f64.to_le_bytes(), (-2.0_f64).to_le_bytes()].concat();
        let x = plain(6, "x", &tagged(9, &doubles));
        // Small elements store two signed bytes inside the tag.
        let small = plain(6, "", &[1, 0, 2, 0, 0xFF, 7, 0, 0]);
        let c = plain(1, "c", &[small.clone(), small].concat());
        let got = read_mat(&file(&[x, c].concat())).unwrap();
        assert_eq!(
            got[0],
            ("x".to_owned(), MatValue::Numbers(2, vec![1.5, -2.0]))
        );
        let cells = got[1].1.cells().unwrap();
        assert_eq!(cells.len(), 2);
        assert_eq!(cells[1].numbers().unwrap(), [-1.0, 7.0]);
        assert!(got[0].1.cells().is_err());
    }

    #[test]
    fn deflate_blocks_unpack() {
        // Stored, fixed and dynamic blocks made with zlib.
        assert_eq!(
            inflate(&[1, 3, 0, 252, 255, 97, 98, 99], 9).unwrap(),
            b"abc"
        );
        let fixed = [0x4B, 0x4C, 0x4A, 0x4E, 0x04, 0x23, 0x00];
        assert_eq!(inflate(&fixed, 99).unwrap(), b"abcabcabc");
        assert!(inflate(&fixed, 5).is_err());
        assert!(inflate(&fixed[..3], 99).is_err());
        assert_eq!(inflate(DYNAMIC, 9999).unwrap(), dynamic_text());
    }

    fn dynamic_text() -> Vec<u8> {
        (0..400_u32)
            .flat_map(|i| (i * i % 97).to_string().into_bytes())
            .collect()
    }
    const DYNAMIC: &[u8] = &[
        237, 78, 91, 21, 3, 80, 8, 170, 116, 1, 241, 209, 191, 216, 88, 131, 5, 216, 209, 15, 20,
        20, 30, 234, 208, 180, 186, 174, 107, 33, 86, 205, 144, 202, 242, 44, 205, 67, 200, 80,
        145, 149, 174, 252, 182, 205, 217, 117, 145, 123, 13, 25, 216, 238, 220, 138, 1, 167, 245,
        220, 120, 148, 10, 90, 159, 26, 225, 42, 162, 109, 68, 159, 241, 72, 215, 46, 167, 189,
        126, 87, 249, 140, 56, 180, 5, 206, 147, 206, 205, 47, 100, 165, 181, 248, 218, 43, 41,
        209, 87, 120, 255, 200, 255, 200, 63, 70, 254, 0,
    ];

    #[test]
    fn damaged_files_are_errors_not_crashes() {
        let good = file(&plain(6, "x", &tagged(9, &[0; 16])));
        assert!(read_mat(&good).is_ok());
        for cut in 128..good.len() {
            let _ = read_mat(&good[..cut]);
        }
        for i in 128..good.len() {
            let mut b = good.clone();
            b[i] = 0xFF;
            let _ = read_mat(&b);
        }
        assert!(read_mat(b"MATLAB").is_err());
        for i in 0..DYNAMIC.len() {
            let mut b = DYNAMIC.to_vec();
            b[i] ^= 0x5A;
            let _ = inflate(&b, 1 << 20);
        }
    }
}
