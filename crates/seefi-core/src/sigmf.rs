//! Importer for [SigMF](https://github.com/sigmf/SigMF) recordings of raw complex samples.
//!
//! Raw samples are read once, turned into average power per frequency bin, and not kept.
//! Levels are relative to the recording's full scale: a full-scale tone centred on a bin reads
//! 0 dB. They say nothing about dBm at the antenna.

use std::f64::consts::TAU;
use std::io::Read;

use crate::error::CoreError;
use crate::holography::{Complex64, fft1d_f64_inplace};
use crate::json::Json;
use crate::provenance::SourceKind;
use crate::rtl_power::{Grid, MAX_CELLS, too_large};
use crate::spectrum::{AcquisitionGap, BinSample, GapReason, SpectrumTimeline};
use crate::units::{CalibrationState, MonotonicNs};

/// How to turn samples into sweeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SigmfConfig {
    /// Transform length. A power of two from 16 to 65536.
    pub fft: usize,
    /// About how many sweeps to make from the whole recording.
    pub sweeps: usize,
}

impl Default for SigmfConfig {
    fn default() -> Self {
        Self {
            fft: 1024,
            sweeps: 320,
        }
    }
}

/// What a SigMF import found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SigmfStats {
    /// Complex samples read.
    pub samples: u64,
    /// Samples at the edge of an integer format's range, which suggests an overloaded receiver.
    pub full_scale_samples: u64,
    /// Samples left over at the end of a capture, too few for a transform.
    pub unused_samples: u64,
    /// Sweeps made.
    pub sweeps: u64,
    /// Gaps marked between captures.
    pub gaps: u64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Unsigned,
    Signed,
    Float,
}

#[derive(Debug, Clone, Copy)]
struct Format {
    kind: Kind,
    bytes: usize,
    big_endian: bool,
}

impl Format {
    fn parse(name: &str) -> Result<Self, CoreError> {
        let unsupported = |why: &str| {
            CoreError::Format(format!("SigMF datatype '{name}' is not supported: {why}"))
        };
        let Some(body) = name.strip_prefix('c') else {
            return Err(unsupported("only complex samples can be read"));
        };
        let (body, big_endian, has_order) = match body.split_once('_') {
            None => (body, false, false),
            Some((b, "le")) => (b, false, true),
            Some((b, "be")) => (b, true, true),
            Some(_) => return Err(unsupported("unknown byte order")),
        };
        let (kind, bytes) = match body {
            "u8" => (Kind::Unsigned, 1),
            "i8" => (Kind::Signed, 1),
            "u16" => (Kind::Unsigned, 2),
            "i16" => (Kind::Signed, 2),
            "u32" => (Kind::Unsigned, 4),
            "i32" => (Kind::Signed, 4),
            "f32" => (Kind::Float, 4),
            "f64" => (Kind::Float, 8),
            _ => return Err(unsupported("unknown sample type")),
        };
        if bytes > 1 && !has_order {
            return Err(unsupported("the byte order is missing"));
        }
        Ok(Self {
            kind,
            bytes,
            big_endian,
        })
    }

    /// Returns the value scaled so full scale is 1, and whether it sits at the edge of the range.
    fn read(self, raw: &[u8]) -> (f64, bool) {
        let mut b = [0u8; 8];
        for (i, &v) in raw.iter().enumerate() {
            let at = if self.big_endian {
                raw.len() - 1 - i
            } else {
                i
            };
            b[at] = v;
        }
        let bits = u64::from_le_bytes(b);
        let half = (1u64 << (self.bytes * 8 - 1).min(62)) as f64;
        match (self.kind, self.bytes) {
            (Kind::Float, 4) => (f64::from(f32::from_bits(bits as u32)), false),
            (Kind::Float, _) => (f64::from_bits(bits), false),
            (Kind::Unsigned, _) => {
                let v = bits as f64;
                // Mid-scale lies between two codes: 127.5 for 8 bits.
                ((v - (half - 0.5)) / half, v == 0.0 || v == 2.0 * half - 1.0)
            }
            (Kind::Signed, n) => {
                let shift = 64 - n * 8;
                let v = (((bits << shift) as i64) >> shift) as f64;
                (v / half, v == -half || v == half - 1.0)
            }
        }
    }
}

struct Capture {
    start: u64,
    wall_ns: Option<i64>,
}

struct Meta {
    format: Format,
    rate: f64,
    center: f64,
    captures: Vec<Capture>,
}

/// Reads a whole number that fits a `u64` index, such as a sample offset.
fn index(v: &Json) -> Option<u64> {
    v.num()
        .filter(|n| *n >= 0.0 && *n < 9.0e15 && n.fract() == 0.0)
        .map(|n| n as u64)
}

fn parse_meta(text: &str) -> Result<Meta, CoreError> {
    let bad = |m: &str| CoreError::Format(format!("SigMF metadata: {m}"));
    let json = Json::parse(text.trim_start_matches('\u{feff}'))?;
    let global = json
        .get("global")
        .ok_or_else(|| bad("no 'global' object"))?;
    let format = Format::parse(
        global
            .get("core:datatype")
            .and_then(Json::str)
            .ok_or_else(|| bad("no core:datatype"))?,
    )?;
    let rate = global
        .get("core:sample_rate")
        .and_then(Json::num)
        .filter(|r| (1.0..=1e11).contains(r))
        .ok_or_else(|| bad("no usable core:sample_rate"))?;
    if global
        .get("core:num_channels")
        .is_some_and(|n| n.num() != Some(1.0))
    {
        return Err(bad("recordings with several channels are not supported"));
    }
    let list = json.get("captures").and_then(Json::arr).unwrap_or(&[]);
    let nonzero = |v: Option<&Json>| v.is_some_and(|v| v.num() != Some(0.0));
    if nonzero(global.get("core:trailing_bytes"))
        || list.iter().any(|c| nonzero(c.get("core:header_bytes")))
    {
        return Err(bad("data files with extra headers are not supported"));
    }

    let mut center: Option<f64> = None;
    let mut captures: Vec<Capture> = Vec::new();
    for c in list {
        let f = c
            .get("core:frequency")
            .and_then(Json::num)
            .ok_or_else(|| bad("a capture has no core:frequency, so its band is unknown"))?;
        if center.is_some_and(|old| old != f) {
            return Err(bad(
                "the receiver was retuned during the recording, which is not supported",
            ));
        }
        center = Some(f);
        let start = c
            .get("core:sample_start")
            .and_then(index)
            .ok_or_else(|| bad("a capture has no usable core:sample_start"))?;
        if captures.last().is_some_and(|p| start <= p.start) {
            return Err(bad("captures are out of order"));
        }
        let wall_ns = c.get("core:datetime").and_then(Json::str).and_then(|s| {
            let (d, t) = s.strip_suffix('Z').unwrap_or(s).split_once('T')?;
            crate::hackrf_sweep::parse_hackrf_datetime_ns(d, t)
        });
        captures.push(Capture { start, wall_ns });
    }
    let center = center.ok_or_else(|| bad("no captures, so the frequency is unknown"))?;
    if center < rate / 2.0 || center > 1e13 {
        return Err(bad("the band reaches below 0 Hz or is out of range"));
    }
    Ok(Meta {
        format,
        rate,
        center,
        captures,
    })
}

/// Read a SigMF recording: metadata text, and its data file with a known length in bytes.
pub fn import_sigmf<R: Read>(
    meta_text: &str,
    mut data: R,
    data_len: u64,
    config: SigmfConfig,
) -> Result<(SpectrumTimeline, SigmfStats), CoreError> {
    let n = config.fft;
    if !n.is_power_of_two() || !(16..=65_536).contains(&n) || config.sweeps == 0 {
        return Err(CoreError::Format(
            "transform length must be a power of two from 16 to 65536, with at least 1 sweep"
                .to_owned(),
        ));
    }
    let meta = parse_meta(meta_text)?;
    let frame = 2 * meta.format.bytes as u64;
    if !data_len.is_multiple_of(frame) {
        return Err(CoreError::Format(format!(
            "SigMF data is cut off: {data_len} bytes is not a whole number of samples"
        )));
    }
    let total = data_len / frame;
    if meta.captures.last().is_some_and(|c| c.start >= total) {
        return Err(CoreError::Format(
            "SigMF data is cut off: a capture starts after the end".to_owned(),
        ));
    }
    // Windows overlap by half, so a sweep uses whole half-windows.
    let hop = n / 2;
    let per_sweep = (total / config.sweeps as u64)
        .next_multiple_of(hop as u64)
        .max(n as u64);
    let step = meta.rate / n as f64;
    if step < 1.0 {
        return Err(CoreError::Format(format!(
            "bins would be narrower than 1 Hz at {} samples per second. Use a transform length of {} or less",
            meta.rate,
            1u64 << (meta.rate as u64).ilog2()
        )));
    }
    let low = meta.center - meta.rate / 2.0;
    let grid = Grid::new(low, low + (n - 1) as f64 * step, step)?;
    if (total / per_sweep + meta.captures.len() as u64).saturating_mul(grid.len as u64) > MAX_CELLS
    {
        return Err(too_large());
    }

    let window: Vec<f64> = (0..n)
        .map(|i| 0.5 - 0.5 * (TAU * i as f64 / n as f64).cos())
        .collect();
    let gain: f64 = window.iter().sum::<f64>().powi(2);
    let mut stats = SigmfStats::default();
    let mut timeline = SpectrumTimeline::new(SourceKind::Replay, CalibrationState::Uncalibrated);
    let ns = |samples: u64| (samples as f64 / meta.rate * 1e9).round() as u64;

    // Samples before the first capture have no metadata. Skip them.
    let mut at = 0u64;
    let mut raw = vec![0u8; hop * frame as usize];
    let first = meta.captures[0].start;
    skip(&mut data, first * frame)?;
    at += first;

    let mut buf = vec![Complex64::ZERO; n];
    let mut work = buf.clone();
    let mut power = vec![0.0f64; n];
    let mut base_ns = 0u64;
    for (i, cap) in meta.captures.iter().enumerate() {
        let end = meta.captures.get(i + 1).map_or(total, |c| c.start);
        if let Some(prev) = i.checked_sub(1).map(|p| &meta.captures[p]) {
            let ran = ns(cap.start - prev.start);
            let prev_end = base_ns + ran;
            base_ns = prev_end;
            // Trust wall clocks only when they show time was lost.
            if let (Some(a), Some(b)) = (prev.wall_ns, cap.wall_ns)
                && let Ok(real) = u64::try_from(b.saturating_sub(a))
                && real > ran + 1_000_000
            {
                base_ns = prev_end + (real - ran);
                timeline.push_gap(AcquisitionGap::try_new(
                    MonotonicNs::new(prev_end),
                    MonotonicNs::new(base_ns),
                    GapReason::StalledStream,
                )?);
                stats.gaps += 1;
            }
        }
        let mut filled = 0usize;
        let mut windows = 0u32;
        let mut sweep_start = at;
        while at < end {
            let take = hop.min((end - at) as usize);
            let bytes = &mut raw[..take * frame as usize];
            data.read_exact(bytes)
                .map_err(|e| CoreError::Io(format!("SigMF data: {e}")))?;
            if take < hop {
                stats.unused_samples += take as u64;
                at += take as u64;
                break;
            }
            buf.copy_within(hop.., 0);
            for (slot, s) in buf[hop..]
                .iter_mut()
                .zip(bytes.chunks_exact(frame as usize))
            {
                let (re_raw, im_raw) = s.split_at(meta.format.bytes);
                let (re, a) = meta.format.read(re_raw);
                let (im, b) = meta.format.read(im_raw);
                if !re.is_finite() || !im.is_finite() {
                    return Err(CoreError::NonFiniteValue("SigMF samples"));
                }
                stats.full_scale_samples += u64::from(a || b);
                *slot = Complex64::new(re, im);
            }
            at += take as u64;
            filled += 1;
            if filled >= 2 {
                for ((w, b), k) in work.iter_mut().zip(&buf).zip(&window) {
                    *w = Complex64::new(b.re * k, b.im * k);
                }
                fft1d_f64_inplace(&mut work, false);
                for (p, c) in power.iter_mut().zip(&work) {
                    *p += c.re * c.re + c.im * c.im;
                }
                windows += 1;
            }
            let last = end - at < hop as u64;
            if windows > 0 && (at - sweep_start >= per_sweep || last) {
                let mut bins = vec![BinSample::Missing; grid.len];
                for k in 0..n {
                    // The transform starts at the centre frequency. Put the lowest bin first.
                    let p = power[(k + hop) % n] / (f64::from(windows) * gain);
                    let db = 10.0 * p.max(1e-20).log10();
                    grid.put(
                        &mut bins,
                        low + k as f64 * step,
                        BinSample::try_value(db as f32)?,
                    );
                }
                timeline.push_sweep(grid.row(base_ns + ns(sweep_start - cap.start), bins)?)?;
                stats.sweeps += 1;
                power.fill(0.0);
                windows = 0;
                sweep_start = at;
            }
        }
        if filled == 1 {
            stats.unused_samples += hop as u64;
        }
    }
    stats.samples = at - first;
    if stats.sweeps == 0 {
        return Err(CoreError::Format(format!(
            "recording is too short: it needs at least {n} samples"
        )));
    }
    Ok((timeline, stats))
}

fn skip<R: Read>(data: &mut R, bytes: u64) -> Result<(), CoreError> {
    let copied = std::io::copy(&mut data.take(bytes), &mut std::io::sink())
        .map_err(|e| CoreError::Io(format!("SigMF data: {e}")))?;
    if copied < bytes {
        return Err(CoreError::Format("SigMF data is cut off".to_owned()));
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::{Format, SigmfConfig, SigmfStats, import_sigmf};
    use crate::error::CoreError;
    use crate::spectrum::{SpectrumTimeline, TimelineEntry};
    use std::f64::consts::TAU;

    fn meta(datatype: &str, rate: f64, captures: &str) -> String {
        format!(
            r#"{{"global":{{"core:datatype":"{datatype}","core:sample_rate":{rate},"core:version":"1.0.0"}},"captures":[{captures}],"annotations":[]}}"#
        )
    }

    const CAP: &str = r#"{"core:sample_start":0,"core:frequency":100000000}"#;

    fn tone(n: usize, rate: f64, offset_hz: f64, amp: f64) -> Vec<(f64, f64)> {
        (0..n)
            .map(|i| {
                let a = TAU * offset_hz * i as f64 / rate;
                (amp * a.cos(), amp * a.sin())
            })
            .collect()
    }

    fn encode(datatype: &str, iq: &[(f64, f64)]) -> Vec<u8> {
        iq.iter()
            .flat_map(|&(i, q)| [i, q])
            .flat_map(|v| match datatype {
                "cu8" => vec![(v * 128.0 + 127.5).round() as u8],
                "ci8" => vec![(v * 128.0).round() as i8 as u8],
                "cu16_le" => ((v * 32768.0 + 32767.5).round() as u16)
                    .to_le_bytes()
                    .to_vec(),
                "ci16_le" => ((v * 32768.0).round() as i16).to_le_bytes().to_vec(),
                "ci16_be" => ((v * 32768.0).round() as i16).to_be_bytes().to_vec(),
                "ci32_le" => ((v * 2_147_483_648.0) as i32).to_le_bytes().to_vec(),
                "cf32_le" => (v as f32).to_le_bytes().to_vec(),
                "cf32_be" => (v as f32).to_be_bytes().to_vec(),
                "cf64_le" => v.to_le_bytes().to_vec(),
                other => panic!("{other}"),
            })
            .collect()
    }

    fn run(m: &str, d: &[u8], c: SigmfConfig) -> Result<(SpectrumTimeline, SigmfStats), CoreError> {
        import_sigmf(m, d, d.len() as u64, c)
    }

    fn peak(tl: &SpectrumTimeline) -> (f64, f32) {
        let TimelineEntry::Sweep(r) = &tl.entries()[0] else {
            panic!("no sweep")
        };
        let (i, db) = r
            .bins()
            .iter()
            .enumerate()
            .filter_map(|(i, b)| b.as_finite_db().map(|v| (i, v)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap();
        let f = r.range().low().as_hz() + i as u64 * r.bin_width().as_hz();
        (f as f64, db)
    }

    #[test]
    fn known_tone_has_the_right_frequency_and_level_in_every_format() {
        let rate = 1_024_000.0;
        for dt in [
            "cu8", "ci8", "cu16_le", "ci16_le", "ci16_be", "ci32_le", "cf32_le", "cf32_be",
            "cf64_le",
        ] {
            for offset in [-300_000.0, 0.0, 125_000.0] {
                let data = encode(dt, &tone(8192, rate, offset, 0.5));
                let (tl, stats) = run(&meta(dt, rate, CAP), &data, SigmfConfig::default()).unwrap();
                let (f, db) = peak(&tl);
                assert_eq!(f, 100_000_000.0 + offset, "{dt}");
                assert!((db + 6.02).abs() < 0.1, "{dt} {db}");
                assert_eq!((stats.samples, stats.full_scale_samples), (8192, 0));
            }
        }
    }

    #[test]
    fn fractional_bin_width_does_not_shift_the_band_edge() {
        let rate = 2_400_000.0; // 2343.75 Hz bins
        for offset in [-1_190_000.0, 1_190_000.0] {
            let data = encode("cf32_le", &tone(8192, rate, offset, 1.0));
            let (tl, _) = run(&meta("cf32_le", rate, CAP), &data, SigmfConfig::default()).unwrap();
            assert!((peak(&tl).0 - 100_000_000.0 - offset).abs() < 2_400.0);
        }
    }

    #[test]
    fn a_short_burst_appears_at_the_right_time_and_lost_time_is_a_gap() {
        let rate = 1_024_000.0;
        let mut iq = vec![(0.0, 0.0); 1_024_000];
        iq[512_000..522_240].copy_from_slice(&tone(10_240, rate, 200_000.0, 0.5));
        let caps = r#"{"core:sample_start":0,"core:frequency":1e8,"core:datetime":"2026-12-21T10:00:00.000Z"},
            {"core:sample_start":768000,"core:frequency":1e8,"core:datetime":"2026-12-21T10:00:02.75"}"#;
        let config = SigmfConfig {
            fft: 256,
            sweeps: 100,
        };
        let (tl, stats) = run(
            &meta("cf32_le", rate, caps),
            &encode("cf32_le", &iq),
            config,
        )
        .unwrap();
        assert_eq!(stats.gaps, 1);
        let mut loudest = (0, f32::MIN);
        let mut after_gap = None;
        for e in tl.entries() {
            match e {
                TimelineEntry::Sweep(r) => {
                    let t = r.timestamp().monotonic.as_ns() / 1_000_000;
                    if after_gap == Some(0) {
                        after_gap = Some(t);
                    }
                    for v in r.bins().iter().filter_map(|b| b.as_finite_db()) {
                        if v > loudest.1 {
                            loudest = (t, v);
                        }
                    }
                }
                TimelineEntry::Gap(g) => {
                    assert_eq!(g.start().as_ns(), 750_000_000);
                    assert_eq!(g.end().as_ns(), 2_750_000_000);
                    after_gap = Some(0);
                }
            }
        }
        assert!((490..=510).contains(&loudest.0), "{loudest:?}");
        assert_eq!(after_gap, Some(2_750));
    }

    #[test]
    fn overload_is_counted_and_unusable_recordings_are_refused() {
        let cfg = SigmfConfig::default();
        let (_, s) = run(&meta("cu8", 1e6, CAP), &[255u8; 4096], cfg).unwrap();
        assert_eq!(s.full_scale_samples, 2048);

        let ok = vec![0u8; 16_384];
        let refuse = |m: &str, d: &[u8], want: &str| {
            let e = run(m, d, cfg).unwrap_err().to_string();
            assert!(e.contains(want), "'{e}' should mention '{want}'");
        };
        refuse(&meta("cf32_le", 1e6, CAP), &ok[..16_383], "cut off");
        refuse(&meta("cf32_le", 1e6, CAP), &ok[..800], "too short");
        refuse(&meta("rf32_le", 1e6, CAP), &ok, "complex");
        refuse(&meta("ci16", 1e6, CAP), &ok, "byte order");
        refuse(
            &meta("cu8", 1e6, r#"{"core:sample_start":0}"#),
            &ok,
            "core:frequency",
        );
        refuse(&meta("cu8", 1e6, ""), &ok, "no captures");
        refuse(
            &meta("cu8", 1e6, r#"{"core:sample_start":0,"core:frequency":10}"#),
            &ok,
            "below 0",
        );
        let hop = format!(r#"{CAP},{{"core:sample_start":99,"core:frequency":5e8}}"#);
        refuse(&meta("cu8", 1e6, &hop), &ok, "retuned");
        let late = r#"{"core:sample_start":9999999,"core:frequency":1e8}"#;
        refuse(&meta("cu8", 1e6, late), &ok, "cut off");
        refuse("{", &ok, "invalid JSON");
        refuse(&meta("cu8", 500.0, CAP), &ok, "256 or less");
        let nan = encode("cf32_le", &vec![(f64::NAN, 0.0); 2048]);
        refuse(&meta("cf32_le", 1e6, CAP), &nan, "non-finite");
        assert!(Format::parse("cf32_xx").is_err());
    }
}
