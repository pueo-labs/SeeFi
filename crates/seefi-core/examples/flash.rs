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
const MAX_EVENTS_PER_ROW: usize = 8;

type Fixture = (SpectrumTimeline, Vec<(u64, u64)>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TruthKind {
    Isolated,
    OverlapPrimary,
    OverlapSecondary,
    GapEdge,
    GapSplitBurst,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TruthEvent {
    start_ms: u64,
    end_ms: u64,
    hz: u64,
    sweeps: usize,
    kind: TruthKind,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct BucketEvent {
    peak_db: f32,
    start_ms: u64,
    end_ms: u64,
    sweeps: usize,
    hz: u64,
    adjacent_gap: bool,
}

#[derive(Clone, Default)]
struct MultiRow {
    events: Vec<BucketEvent>,
    counts: [usize; 3],
    gap: bool,
}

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

fn overlap_pair_ticks(base: usize, offset: usize) -> (usize, usize) {
    let mut t0 = base + offset;
    // Guarantee both sweeps land in the same bucket at 100, 300 and 600 rows.
    for delta in 0..12 {
        let cand = base + offset + delta;
        let same = [100usize, 300, 600]
            .into_iter()
            .all(|h| bucket(cand, h) == bucket(cand + 2, h));
        if same {
            t0 = cand;
            break;
        }
    }
    (t0, t0 + 2)
}

fn overlap_fixture(
    seed: usize,
    quiet: bool,
) -> Result<(SpectrumTimeline, Vec<TruthEvent>), CoreError> {
    let cal = CalibrationState::Uncalibrated;
    let mut timeline = SpectrumTimeline::new(SourceKind::Synthetic, cal.clone());
    let range = FrequencyRange::try_new(Hz::from_hz(LOW), Hz::from_hz(LOW + STEP * BINS as u64))?;
    let mut truth = Vec::new();

    let (ov0_a, ov0_b) = overlap_pair_ticks(780, (seed * 37 + 23) % 96);
    let (ov1_a, ov1_b) = overlap_pair_ticks(4800, (seed * 37 + 161) % 96);
    let gap_burst_bin = 2 + (seed * 3 + 1) % 13;
    let pre_gap_bin = 2 + (gap_burst_bin + 3) % 14;
    let post_gap_bin = 2 + (gap_burst_bin + 6) % 14;

    if !quiet {
        truth.push(TruthEvent {
            start_ms: 3000 * PERIOD,
            end_ms: 3002 * PERIOD,
            hz: LOW + STEP * gap_burst_bin as u64,
            sweeps: 3,
            kind: TruthKind::GapSplitBurst,
        });
        truth.push(TruthEvent {
            start_ms: 3307 * PERIOD,
            end_ms: 3309 * PERIOD,
            hz: LOW + STEP * gap_burst_bin as u64,
            sweeps: 3,
            kind: TruthKind::GapSplitBurst,
        });
    }

    for t in 0..N {
        if t == 3005 {
            timeline.push_gap(AcquisitionGap::try_new(
                MonotonicNs::from_ms(30050),
                MonotonicNs::from_ms(33050),
                GapReason::IntentionalFixture,
            )?);
        }
        if (3005..3305).contains(&t) {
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
        if !quiet {
            for (k, base) in [260usize, 1320, 2530, 4270, 5350, 6310]
                .into_iter()
                .enumerate()
            {
                if t == base + (seed * 37 + k * 23) % 128 {
                    let bin = 2 + (seed * 5 + 3 * k) % 14;
                    cells[bin] = BinSample::Value(-42.0);
                    truth.push(TruthEvent {
                        start_ms: ms,
                        end_ms: ms,
                        hz: LOW + STEP * bin as u64,
                        sweeps: 1,
                        kind: TruthKind::Isolated,
                    });
                }
            }
            for (pair_idx, (ta, tb)) in [(ov0_a, ov0_b), (ov1_a, ov1_b)].into_iter().enumerate() {
                let bin_a = 2 + (seed * 5 + pair_idx * 4) % 14;
                let bin_b = 2 + (bin_a + 3) % 14;
                if t == ta {
                    cells[bin_a] = BinSample::Value(-42.0);
                    truth.push(TruthEvent {
                        start_ms: ms,
                        end_ms: ms,
                        hz: LOW + STEP * bin_a as u64,
                        sweeps: 1,
                        kind: TruthKind::OverlapPrimary,
                    });
                }
                if t == tb {
                    cells[bin_b] = BinSample::Value(-48.0);
                    truth.push(TruthEvent {
                        start_ms: ms,
                        end_ms: ms,
                        hz: LOW + STEP * bin_b as u64,
                        sweeps: 1,
                        kind: TruthKind::OverlapSecondary,
                    });
                }
            }
            if t == 3004 {
                cells[pre_gap_bin] = BinSample::Value(-42.0);
                truth.push(TruthEvent {
                    start_ms: ms,
                    end_ms: ms,
                    hz: LOW + STEP * pre_gap_bin as u64,
                    sweeps: 1,
                    kind: TruthKind::GapEdge,
                });
            }
            if t == 3305 {
                cells[post_gap_bin] = BinSample::Value(-42.0);
                truth.push(TruthEvent {
                    start_ms: ms,
                    end_ms: ms,
                    hz: LOW + STEP * post_gap_bin as u64,
                    sweeps: 1,
                    kind: TruthKind::GapEdge,
                });
            }
            if (3000..=3002).contains(&t) || (3307..=3309).contains(&t) {
                cells[gap_burst_bin] = BinSample::Value(-46.0);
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

fn push_bucket_event(rows: &mut [MultiRow], h: usize, ev: BucketEvent) {
    let j = bucket((ev.start_ms / PERIOD) as usize, h);
    let list = &mut rows[j].events;
    list.push(ev);
    list.sort_by(|a, b| {
        b.peak_db
            .total_cmp(&a.peak_db)
            .then_with(|| a.start_ms.cmp(&b.start_ms))
            .then_with(|| a.hz.cmp(&b.hz))
    });
    if list.len() > MAX_EVENTS_PER_ROW {
        list.truncate(MAX_EVENTS_PER_ROW);
    }
}

fn summarize_multi(tl: &SpectrumTimeline, h: usize) -> Vec<MultiRow> {
    let mut rows = vec![MultiRow::default(); h];
    let mut active: Vec<Option<BucketEvent>> = vec![None; BINS];
    let mut prev_ms: Option<u64> = None;

    for e in tl.entries() {
        match e {
            TimelineEntry::Gap(g) => {
                // Never bridge or invent event duration across an acquisition gap.
                for slot in &mut active {
                    if let Some(ev) = slot.take() {
                        push_bucket_event(&mut rows, h, ev);
                    }
                }
                prev_ms = None;
                let tick = |ns: u64| (ns / 1_000_000 / PERIOD) as usize;
                for t in tick(g.start().as_ns())..tick(g.end().as_ns()) {
                    rows[bucket(t, h)].gap = true;
                }
            }
            TimelineEntry::Sweep(s) => {
                let ms = s.timestamp().monotonic.as_ns() / 1_000_000;
                if prev_ms.is_some_and(|p| p + PERIOD != ms) {
                    for slot in &mut active {
                        if let Some(ev) = slot.take() {
                            push_bucket_event(&mut rows, h, ev);
                        }
                    }
                }
                prev_ms = Some(ms);
                let j = bucket((ms / PERIOD) as usize, h);
                for (i, b) in s.bins().iter().enumerate() {
                    match b {
                        BinSample::Missing => {
                            rows[j].counts[1] += 1;
                            if let Some(ev) = active[i].take() {
                                push_bucket_event(&mut rows, h, ev);
                            }
                        }
                        BinSample::Clipped(_) => {
                            rows[j].counts[2] += 1;
                            if let Some(ev) = active[i].take() {
                                push_bucket_event(&mut rows, h, ev);
                            }
                        }
                        BinSample::Value(db) => {
                            rows[j].counts[0] += 1;
                            if *db >= THRESHOLD {
                                let hz = s.range().low().as_hz() + i as u64 * s.bin_width().as_hz();
                                match &mut active[i] {
                                    Some(ev) => {
                                        ev.end_ms = ms;
                                        ev.sweeps += 1;
                                        if *db > ev.peak_db {
                                            ev.peak_db = *db;
                                        }
                                    }
                                    None => {
                                        active[i] = Some(BucketEvent {
                                            peak_db: *db,
                                            start_ms: ms,
                                            end_ms: ms,
                                            sweeps: 1,
                                            hz,
                                            adjacent_gap: false,
                                        });
                                    }
                                }
                            } else if let Some(ev) = active[i].take() {
                                push_bucket_event(&mut rows, h, ev);
                            }
                        }
                    }
                }
            }
        }
    }
    for slot in &mut active {
        if let Some(ev) = slot.take() {
            push_bucket_event(&mut rows, h, ev);
        }
    }
    for row in &mut rows {
        if row.gap {
            for ev in &mut row.events {
                ev.adjacent_gap = true;
            }
        }
    }
    rows
}

fn draw_multi(
    tl: &SpectrumTimeline,
    cfg: RenderConfig,
) -> Result<(FrameBuffer, Vec<MultiRow>), CoreError> {
    let mut image = render_instrument(tl, cfg)?;
    let (x, w) = plot_x_bounds(cfg.width);
    let (y, h) = waterfall_y_bounds(cfg.height);
    let rows = summarize_multi(tl, h as usize);
    let palette = PaletteLut::cached(cfg.palette);
    for (j, row) in rows.iter().enumerate() {
        let Some(first) = row.events.first() else {
            continue;
        };
        let c1 = palette
            .sample((first.peak_db - cfg.scale.min_db) / (cfg.scale.max_db - cfg.scale.min_db));
        let c2 = row.events.get(1).map(|second| {
            palette
                .sample((second.peak_db - cfg.scale.min_db) / (cfg.scale.max_db - cfg.scale.min_db))
        });
        for col in (x + w + 3)..(x + w + 9) {
            let color = if col >= x + w + 7 {
                c2.unwrap_or(c1)
            } else {
                c1
            };
            let off = ((y as usize + j) * cfg.width as usize + col as usize) * 3;
            image.rgb[off..off + 3].copy_from_slice(&[color.r, color.g, color.b]);
        }
    }
    Ok((image, rows))
}

fn compare_overlap(seeds: std::ops::Range<usize>) -> Result<(), CoreError> {
    println!(
        "seed,rows,total_events,nearest_hits,single_hits,multi_hits,single_overlap_hits,multi_overlap_hits,single_gap_edge_hits,multi_gap_edge_hits,multi_duration_errors,false_marks,nearest_us,single_us,multi_us"
    );
    for seed in seeds {
        let (tl, truth) = overlap_fixture(seed, false)?;
        let (quiet, _) = overlap_fixture(seed, true)?;
        for h in [100, 300, 600] {
            let cfg = config(h);
            let control = render_instrument(&quiet, cfg)?;
            let (marked_quiet, quiet_rows) = draw_multi(&quiet, cfg)?;
            assert_eq!(control.rgb, marked_quiet.rgb);
            let false_marks: usize = quiet_rows.iter().map(|r| r.events.len()).sum();
            assert_eq!(false_marks, 0);

            let mut us = [[0u128; 3]; 3];
            let mut nearest_hits = 0usize;
            let mut single_hits = 0usize;
            let mut multi_hits = 0usize;
            let mut single_overlap_hits = 0usize;
            let mut multi_overlap_hits = 0usize;
            let mut single_gap_edge_hits = 0usize;
            let mut multi_gap_edge_hits = 0usize;
            let mut multi_duration_errors = 0usize;

            for turn in [0, 1, 2] {
                for pos in 0..3 {
                    let index = (seed + pos + turn) % 3;
                    let start = Instant::now();
                    match index {
                        0 => {
                            let (im, _) = black_box(draw(&tl, cfg, Method::Nearest)?);
                            us[0][turn] = start.elapsed().as_micros();
                            if turn == 0 {
                                let (x, w) = plot_x_bounds(WIDTH);
                                let y = waterfall_y_bounds(cfg.height).0;
                                for ev in &truth {
                                    let j = bucket((ev.start_ms / PERIOD) as usize, h);
                                    let bin = ((ev.hz - LOW) / STEP) as i32;
                                    let col = x + w * (2 * bin + 1) / (2 * BINS as i32);
                                    let off =
                                        ((y as usize + j) * WIDTH as usize + col as usize) * 3;
                                    if im.rgb[off..off + 3] != control.rgb[off..off + 3] {
                                        nearest_hits += 1;
                                    }
                                }
                            }
                        }
                        1 => {
                            let (_, rows) = black_box(draw(&tl, cfg, Method::Margin)?);
                            us[1][turn] = start.elapsed().as_micros();
                            if turn == 0 {
                                for ev in &truth {
                                    let j = bucket((ev.start_ms / PERIOD) as usize, h);
                                    let row = rows[j];
                                    let found = !row.gap
                                        && row.best.is_some_and(|(db, ms, hz)| {
                                            db >= THRESHOLD && ms == ev.start_ms && hz == ev.hz
                                        });
                                    if found {
                                        single_hits += 1;
                                        if matches!(
                                            ev.kind,
                                            TruthKind::OverlapPrimary | TruthKind::OverlapSecondary
                                        ) {
                                            single_overlap_hits += 1;
                                        }
                                        if ev.kind == TruthKind::GapEdge {
                                            single_gap_edge_hits += 1;
                                        }
                                    }
                                }
                            }
                        }
                        _ => {
                            let (im, rows) = black_box(draw_multi(&tl, cfg)?);
                            us[2][turn] = start.elapsed().as_micros();
                            if turn == 0 {
                                let (x, w) = plot_x_bounds(WIDTH);
                                let y = waterfall_y_bounds(cfg.height).0;
                                for ev in &truth {
                                    let j = bucket((ev.start_ms / PERIOD) as usize, h);
                                    let tick_off = ((y as usize + j) * WIDTH as usize
                                        + (x + w + 5) as usize)
                                        * 3;
                                    let tick_visible = im.rgb[tick_off..tick_off + 3]
                                        != control.rgb[tick_off..tick_off + 3];
                                    let matched = rows[j].events.iter().find(|found| {
                                        found.start_ms == ev.start_ms && found.hz == ev.hz
                                    });
                                    if let Some(found) = matched {
                                        if tick_visible {
                                            multi_hits += 1;
                                            if matches!(
                                                ev.kind,
                                                TruthKind::OverlapPrimary
                                                    | TruthKind::OverlapSecondary
                                            ) {
                                                multi_overlap_hits += 1;
                                            }
                                            if ev.kind == TruthKind::GapEdge {
                                                multi_gap_edge_hits += 1;
                                            }
                                        }
                                        if found.sweeps != ev.sweeps || found.end_ms != ev.end_ms {
                                            multi_duration_errors += 1;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            for samples in &mut us {
                samples.sort_unstable();
            }
            println!(
                "{seed},{h},{},{nearest_hits},{single_hits},{multi_hits},{single_overlap_hits},{multi_overlap_hits},{single_gap_edge_hits},{multi_gap_edge_hits},{multi_duration_errors},{false_marks},{},{},{}",
                truth.len(),
                us[0][1],
                us[1][1],
                us[2][1]
            );
        }
    }
    Ok(())
}

fn main() -> Result<(), CoreError> {
    if std::env::args().any(|a| a == "--overlap") {
        return compare_overlap(0..24);
    }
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

    #[test]
    fn overlap_and_gap_edge_flashes_stay_findable_with_honest_duration() -> Result<(), CoreError> {
        for seed in [0, 12, 23] {
            let (tl, truth) = overlap_fixture(seed, false)?;
            let (quiet, _) = overlap_fixture(seed, true)?;
            assert_eq!(truth.len(), 14);
            for h in [100, 300, 600] {
                let cfg = config(h);
                let (plain, _) = draw(&tl, cfg, Method::Nearest)?;
                let (_, single_rows) = draw(&tl, cfg, Method::Margin)?;
                let (multi_im, multi_rows) = draw_multi(&tl, cfg)?;
                let (quiet_im, quiet_rows) = draw_multi(&quiet, cfg)?;
                let quiet_plain = render_instrument(&quiet, cfg)?;

                // Zero false marks on quiet controls and untouched plot RGB.
                assert_eq!(quiet_im.rgb, quiet_plain.rgb);
                assert_eq!(quiet_rows.iter().map(|r| r.events.len()).sum::<usize>(), 0);
                let (x, w) = plot_x_bounds(WIDTH);
                for (a, b) in plain
                    .rgb
                    .as_chunks::<{ WIDTH as usize * 3 }>()
                    .0
                    .iter()
                    .zip(multi_im.rgb.as_chunks::<{ WIDTH as usize * 3 }>().0.iter())
                {
                    let end = (x + w) as usize * 3;
                    assert_eq!(&a[..end], &b[..end]);
                }

                // Single-winner margin misses both weaker overlapping pulses and gap-edge pulses.
                let mut single_overlap_secondary = 0usize;
                let mut single_gap_edge = 0usize;
                for ev in &truth {
                    let j = bucket((ev.start_ms / PERIOD) as usize, h);
                    if !single_rows[j].gap
                        && single_rows[j]
                            .best
                            .is_some_and(|(_, ms, hz)| ms == ev.start_ms && hz == ev.hz)
                    {
                        if ev.kind == TruthKind::OverlapSecondary {
                            single_overlap_secondary += 1;
                        }
                        if ev.kind == TruthKind::GapEdge {
                            single_gap_edge += 1;
                        }
                    }
                    // Multi-event summary recovers every event with exact sweep count and no bridged gap.
                    let found = multi_rows[j]
                        .events
                        .iter()
                        .find(|e| e.start_ms == ev.start_ms && e.hz == ev.hz);
                    assert!(
                        found.is_some(),
                        "missing {:?} at seed={seed} h={h}",
                        ev.kind
                    );
                    if let Some(found) = found {
                        assert_eq!(found.sweeps, ev.sweeps);
                        assert_eq!(found.end_ms, ev.end_ms);
                        if ev.kind == TruthKind::GapEdge {
                            assert!(found.adjacent_gap);
                        }
                    }
                }
                assert_eq!(single_overlap_secondary, 0);
                assert_eq!(single_gap_edge, 0);

                // Gap-split bursts remain two separate 3-sweep runs, never bridged.
                let burst_events: Vec<&BucketEvent> = multi_rows
                    .iter()
                    .flat_map(|r| r.events.iter())
                    .filter(|e| e.sweeps > 1)
                    .collect();
                assert_eq!(burst_events.len(), 2);
                for b in burst_events {
                    assert_eq!(b.sweeps, 3);
                    assert_eq!(b.end_ms - b.start_ms, 2 * PERIOD);
                }
            }
        }
        Ok(())
    }
}
