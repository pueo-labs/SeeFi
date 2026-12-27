//! Synthetic Movie night follow-up. See docs/flash-replay.md for assumptions.
//! The overlay is experimental. The shipped viewer never calls this example.
use seefi_core::error::CoreError;
use seefi_core::palette::PaletteLut;
use seefi_core::provenance::SourceKind;
use seefi_core::render::{
    FrameBuffer, RenderConfig, plot_x_bounds, render_instrument, waterfall_y_bounds,
};
use seefi_core::spectrum::{
    AcquisitionGap, BinSample, GapReason, SpectrumTimeline, SweepRow, TimelineEntry,
};
use seefi_core::units::{
    CalibrationState, FrequencyRange, Hz, MonotonicNs, TimestampPair, TimestampProvenance,
};
use std::hint::black_box;
use std::time::Instant;

const N: usize = 6_600;
const BINS: usize = 16;
const LOW: u64 = 2_400_000_000;
const STEP: u64 = 125_000;
const PERIOD: u64 = 10;
const THRESHOLD: f32 = -55.0;
const WIDTH: u32 = 640;

type Fixture = (SpectrumTimeline, Vec<(u64, u64)>);

fn fixture(seed: usize, quiet: bool) -> Result<Fixture, CoreError> {
    let cal = CalibrationState::Uncalibrated;
    let mut timeline = SpectrumTimeline::new(SourceKind::Synthetic, cal.clone());
    let range = FrequencyRange::try_new(Hz::from_hz(LOW), Hz::from_hz(LOW + STEP * BINS as u64))?;
    let mut truth = Vec::new();
    for t in 0..N {
        if t == 3000 {
            timeline.push_gap(AcquisitionGap::try_new(
                MonotonicNs::from_ms(30000),
                MonotonicNs::from_ms(33000),
                GapReason::IntentionalFixture,
            )?);
        }
        if (3000..3300).contains(&t) {
            continue;
        }
        let mut cells = vec![BinSample::Value(-92.0); BINS];
        if (3550..4000).contains(&t) {
            cells[7] = BinSample::Value(-65.0);
        }
        if t % 217 == 0 {
            cells[0] = BinSample::Clipped(-38.0);
        }
        if t % 71 == 0 {
            cells[1] = BinSample::Missing;
        }
        let ms = t as u64 * PERIOD;
        // Space pulses far enough apart that none share a time bucket.
        for (k, base) in [260, 780, 1320, 1910, 2530, 4270, 4800, 5350, 5800, 6310]
            .into_iter()
            .enumerate()
        {
            if !quiet && t == base + (seed * 37 + k * 23) % 128 {
                let bin = 2 + (seed * 5 + 3 * k) % 14;
                cells[bin] = BinSample::Value(-42.0);
                truth.push((ms, LOW + STEP * bin as u64));
            }
        }
        timeline.push_sweep(SweepRow::try_new(
            TimestampPair {
                monotonic: MonotonicNs::from_ms(ms),
                wall_utc: None,
                provenance: TimestampProvenance::SyntheticDeterministic,
            },
            range,
            Hz::from_hz(STEP),
            &cal,
            None,
            cells,
        )?)?;
    }
    Ok((timeline, truth))
}
#[derive(Clone, Copy, Default)]
struct Row {
    best: Option<(f32, u64, u64)>,
    counts: [usize; 3],
    gap: bool,
}
fn bucket(t: usize, h: usize) -> usize {
    (((N - 1 - t) * (h - 1)) + (N - 1) / 2) / (N - 1)
}
fn summarize(tl: &SpectrumTimeline, h: usize) -> Vec<Row> {
    let mut rows = vec![Row::default(); h];
    for e in tl.entries() {
        match e {
            TimelineEntry::Gap(g) => {
                let tick = |ns: u64| (ns / 1_000_000 / PERIOD) as usize;
                for t in tick(g.start().as_ns())..tick(g.end().as_ns()) {
                    rows[bucket(t, h)].gap = true;
                }
            }
            TimelineEntry::Sweep(s) => {
                let ms = s.timestamp().monotonic.as_ns() / 1_000_000;
                let row = &mut rows[bucket((ms / PERIOD) as usize, h)];
                for (i, b) in s.bins().iter().enumerate() {
                    match b {
                        BinSample::Missing => row.counts[1] += 1,
                        BinSample::Clipped(_) => row.counts[2] += 1,
                        BinSample::Value(db) => {
                            row.counts[0] += 1;
                            if row.best.is_none_or(|old| *db > old.0) {
                                row.best = Some((
                                    *db,
                                    ms,
                                    s.range().low().as_hz() + i as u64 * s.bin_width().as_hz(),
                                ));
                            }
                        }
                    }
                }
            }
        }
    }
    rows
}
#[derive(Clone, Copy, PartialEq)]
enum Method {
    Nearest,
    Peak,
    Margin,
}

fn draw(
    tl: &SpectrumTimeline,
    cfg: RenderConfig,
    method: Method,
) -> Result<(FrameBuffer, Vec<Row>), CoreError> {
    let mut image = render_instrument(tl, cfg)?;
    if method == Method::Nearest {
        return Ok((image, Vec::new()));
    }
    let (x, w) = plot_x_bounds(cfg.width);
    let (y, h) = waterfall_y_bounds(cfg.height);
    let rows = summarize(tl, h as usize);
    let palette = PaletteLut::cached(cfg.palette);
    for (j, row) in rows.iter().enumerate() {
        if row.gap {
            continue;
        }
        if let Some((db, _, hz)) = row.best
            && db >= THRESHOLD
        {
            let c = palette.sample((db - cfg.scale.min_db) / (cfg.scale.max_db - cfg.scale.min_db));
            let bin = ((hz - LOW) / STEP) as i32;
            let (left, right) = if method == Method::Peak {
                (x + w * bin / BINS as i32, x + w * (bin + 1) / BINS as i32)
            } else {
                (x + w + 3, x + w + 9)
            };
            for col in left..right {
                let off = ((y as usize + j) * cfg.width as usize + col as usize) * 3;
                image.rgb[off..off + 3].copy_from_slice(&[c.r, c.g, c.b]);
            }
        }
    }
    Ok((image, rows))
}
fn config(h: usize) -> RenderConfig {
    let height = (240..1200)
        .find(|&v| waterfall_y_bounds(v).1 == h as i32)
        .unwrap_or_default();
    RenderConfig {
        width: WIDTH,
        height,
        ..Default::default()
    }
}
fn compare(seeds: std::ops::Range<usize>, save: bool) -> Result<(), CoreError> {
    println!(
        "seed,rows,flashes,nearest_hits,peak_hits,marked_hits,false_marks,nearest_us,peak_us,marked_us"
    );
    for seed in seeds {
        let (tl, truth) = fixture(seed, false)?;
        let (quiet, _) = fixture(seed, true)?;
        for h in [100, 300, 600] {
            let cfg = config(h);
            let control = render_instrument(&quiet, cfg)?;
            let (marked_control, null) = draw(&quiet, cfg, Method::Margin)?;
            assert_eq!(control.rgb, marked_control.rgb);
            let false_marks = null
                .iter()
                .filter(|r| r.best.is_some_and(|v| v.0 >= THRESHOLD))
                .count();
            assert_eq!(false_marks, 0);
            assert_eq!(truth.len(), 10);
            let mut us = [[0u128; 3]; 3];
            let mut hits = [0usize; 3];
            for turn in [0, 1, 2] {
                for pos in 0..3 {
                    let index = (seed + pos + turn) % 3;
                    let method = [Method::Nearest, Method::Peak, Method::Margin][index];
                    let start = Instant::now();
                    let (im, rows) = black_box(draw(&tl, cfg, method)?);
                    us[index][turn] = start.elapsed().as_micros();
                    if turn != 0 {
                        continue;
                    }
                    if save && seed == 12 && h == 300 {
                        use std::io::Write;
                        let mut file = std::fs::File::create_new(format!("flash-{index}.png"))
                            .map_err(|e| CoreError::Render(e.to_string()))?;
                        file.write_all(&im.to_png_bytes())
                            .map_err(|e| CoreError::Render(e.to_string()))?;
                    }
                    let (x, w) = plot_x_bounds(WIDTH);
                    let y = waterfall_y_bounds(cfg.height).0;
                    for &(ms, hz) in &truth {
                        let j = bucket((ms / PERIOD) as usize, h);
                        let bin = ((hz - LOW) / STEP) as i32;
                        let col = if method == Method::Margin {
                            x + w + 5
                        } else {
                            x + w * (2 * bin + 1) / (2 * BINS as i32)
                        };
                        let off = ((y as usize + j) * WIDTH as usize + col as usize) * 3;
                        if im.rgb[off..off + 3] != control.rgb[off..off + 3] {
                            hits[index] += 1;
                        }
                        if method != Method::Nearest {
                            assert_eq!(rows[j].best, Some((-42.0, ms, hz)));
                            assert!(!rows[j].gap);
                        }
                    }
                }
            }
            assert_eq!(hits[1], truth.len());
            assert_eq!(hits[2], truth.len());
            for samples in &mut us {
                samples.sort_unstable();
            }
            println!(
                "{seed},{h},{},{},{},{},{false_marks},{},{},{}",
                truth.len(),
                hits[0],
                hits[1],
                hits[2],
                us[0][1],
                us[1][1],
                us[2][1]
            );
        }
    }
    Ok(())
}

fn main() -> Result<(), CoreError> {
    compare(0..24, std::env::args().any(|a| a == "--frames"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rendered_peaks_and_marks_are_visible() -> Result<(), CoreError> {
        compare(12..13, false)
    }
    #[test]
    fn preserves_real_sources_and_separates_gaps() -> Result<(), CoreError> {
        for seed in [0, 23] {
            let (tl, truth) = fixture(seed, false)?;
            assert_eq!(truth.len(), 10);
            for h in [100, 300, 600] {
                let cfg = config(h);
                assert_eq!(waterfall_y_bounds(cfg.height).1, h as i32);
                let (plain, _) = draw(&tl, cfg, Method::Nearest)?;
                let (marked, rows) = draw(&tl, cfg, Method::Margin)?;
                assert_eq!(
                    rows.iter().flat_map(|r| r.counts).sum::<usize>(),
                    6300 * BINS
                );
                assert!(rows.iter().any(|r| r.counts[1] > 0 && r.counts[2] > 0));
                assert!(rows.iter().any(|r| r.gap && r.best.is_none()));
                for &(ms, hz) in &truth {
                    let row = rows[bucket((ms / PERIOD) as usize, h)];
                    assert_eq!(row.best, Some((-42.0, ms, hz)));
                }
                let (x, w) = plot_x_bounds(WIDTH);
                for (a, b) in plain
                    .rgb
                    .as_chunks::<{ WIDTH as usize * 3 }>()
                    .0
                    .iter()
                    .zip(marked.rgb.as_chunks::<{ WIDTH as usize * 3 }>().0.iter())
                {
                    let end = (x + w) as usize * 3;
                    assert_eq!(&a[..end], &b[..end]);
                }
            }
        }
        Ok(())
    }
}
