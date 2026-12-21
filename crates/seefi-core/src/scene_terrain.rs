//! Mode 1: Interactive 3D Topographic Spectral Landscape (`Frequency x Time x Power`).
//!
//! Renders any `SpectrumTimeline` (`SYNTHETIC`, `REPLAY`, or `LIVE`) into a physically honest
//! 3D elevation surface using `render3d::Canvas3D` (pure Rust, zero external crates):
//! - Every vertex height is an exact positive-peak reduced spectral bin measurement.
//! - Explicit acquisition gaps carve an unbridged sunken matte hatched canyon (never interpolated).
//! - Glowing iso-time ridge hairlines, machined anodized pedestal, calibrated right colorbar,
//!   and data-driven 3D callouts derived directly from `WindowSummary`.

use crate::error::CoreError;
use crate::font::measure_text;
use crate::palette::{PaletteKind, PaletteLut, Rgb8, tokens};
use crate::provenance::DetectorMode;
use crate::render::{FrameBuffer, ScaleBounds};
use crate::render3d::{Canvas3D, OrbitCamera, Vec3, scale_rgb};
use crate::spectrum::{BinSample, SpectrumTimeline, SweepRow, TimelineEntry};
use crate::summary::WindowSummary;

/// Configuration for rendering the 3D Spectral Landscape (`Frequency x Time x Power`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Terrain3DConfig {
    /// Output viewport width in physical pixels (minimum `320`).
    pub width: u32,
    /// Output viewport height in physical pixels (minimum `240`).
    pub height: u32,
    /// Active colormap (`RadioLight` or CIE-Y-matched `Mono`).
    pub palette: PaletteKind,
    /// Display dynamic-range bounds in the timeline's declared unit.
    pub scale: ScaleBounds,
    /// Interactive orbit camera pose.
    pub camera: OrbitCamera,
    /// Optional freeze horizon in milliseconds.
    pub freeze_at_ms: Option<u64>,
    /// Show data-driven 3D peak/hop/gap callout annotations.
    pub show_callouts: bool,
}

impl Default for Terrain3DConfig {
    fn default() -> Self {
        Self {
            width: 1440,
            height: 860,
            palette: PaletteKind::RadioLight,
            scale: ScaleBounds::default(),
            camera: OrbitCamera {
                target: Vec3::new(0.10, 0.0, 0.42),
                distance: 11.4,
                yaw_deg: -25.0,
                pitch_deg: 27.0,
                fov_y_deg: 36.0,
            },
            freeze_at_ms: None,
            show_callouts: true,
        }
    }
}

/// Render a 3D Topographic Spectral Landscape from a `SpectrumTimeline`.
pub fn render_terrain_3d(
    timeline: &SpectrumTimeline,
    config: Terrain3DConfig,
) -> Result<FrameBuffer, CoreError> {
    render_terrain_3d_with(timeline, &WindowSummary::from_timeline(timeline), config)
}

/// Like [`render_terrain_3d`], with a summary the caller kept from an earlier frame.
///
/// The summary must describe this timeline as it is now.
pub fn render_terrain_3d_with(
    timeline: &SpectrumTimeline,
    summary: &WindowSummary,
    config: Terrain3DConfig,
) -> Result<FrameBuffer, CoreError> {
    if config.width < 320 || config.height < 240 {
        return Err(CoreError::Render(
            "3D viewport must be at least 320x240 pixels".to_owned(),
        ));
    }
    if !config.scale.min_db.is_finite()
        || !config.scale.max_db.is_finite()
        || config.scale.max_db <= config.scale.min_db
    {
        return Err(CoreError::Render(
            "invalid 3D terrain scale bounds".to_owned(),
        ));
    }

    let mut sweeps: Vec<&SweepRow> = Vec::new();
    let mut gaps = Vec::new();
    let mut min_t_ns: Option<u64> = None;
    let mut max_t_ns: u64 = 0;

    for entry in timeline.entries() {
        match entry {
            TimelineEntry::Sweep(row) => {
                let t = row.timestamp().monotonic.as_ns();
                if let Some(f_ms) = config.freeze_at_ms
                    && t > f_ms.saturating_mul(1_000_000)
                {
                    continue;
                }
                min_t_ns = Some(min_t_ns.map_or(t, |m| m.min(t)));
                max_t_ns = max_t_ns.max(t);
                sweeps.push(row);
            }
            TimelineEntry::Gap(g) => {
                let mut g_end = g.end().as_ns();
                if let Some(f_ms) = config.freeze_at_ms {
                    let f_ns = f_ms.saturating_mul(1_000_000);
                    if g.start().as_ns() >= f_ns {
                        continue;
                    }
                    g_end = g_end.min(f_ns);
                }
                min_t_ns = Some(min_t_ns.map_or(g.start().as_ns(), |m| m.min(g.start().as_ns())));
                max_t_ns = max_t_ns.max(g_end);
                gaps.push(*g);
            }
        }
    }

    let mut config = config;
    if !config.scale.locked && !sweeps.is_empty() {
        let mut vals = Vec::new();
        let mut peak = f32::NEG_INFINITY;
        let row_step = (sweeps.len() / 24).max(1);
        for row in sweeps.iter().step_by(row_step) {
            let bins = row.bins();
            let b_step = (bins.len() / 128).max(1);
            for &b in bins.iter().step_by(b_step) {
                if let Some(v) = b.as_finite_db() {
                    vals.push(v);
                    if v > peak {
                        peak = v;
                    }
                }
            }
        }
        if vals.len() >= 8 && peak.is_finite() {
            vals.sort_by(f32::total_cmp);
            let p25 = vals[vals.len() / 4];
            let min_db = ((p25 - 10.0) / 5.0).floor() * 5.0;
            let max_db = (((peak + 6.0) / 5.0).ceil() * 5.0).max(min_db + 35.0);
            config.scale = ScaleBounds {
                min_db,
                max_db,
                locked: false,
            };
        }
    }

    let t_start_ns = min_t_ns.unwrap_or(0);
    let t_end_ns = config
        .freeze_at_ms
        .map_or(max_t_ns, |ms| max_t_ns.max(ms.saturating_mul(1_000_000)))
        .max(t_start_ns + 1_000_000);
    let t_span_ns = (t_end_ns - t_start_ns).max(1);

    let lut = PaletteLut::cached(config.palette);
    let mut canvas = Canvas3D::new(config.width, config.height, config.palette, config.camera);

    // Physical sculpture bounds in world coordinates
    let hx = 3.6_f32; // Frequency span X in [-hx, +hx]
    let hy = 2.7_f32; // Time span Y in [-hy (newest/front), +hy (oldest/back)]
    let max_z = 2.15_f32; // Power elevation Z in [0, max_z]
    let plinth_z = -0.22_f32;

    let (plinth_top, plinth_side, cage_grid, cage_edge, accent, gap_slab, gap_hatch) =
        match config.palette {
            PaletteKind::RadioLight => (
                Rgb8::new(0x0B, 0x11, 0x1B),
                Rgb8::new(0x13, 0x1A, 0x26),
                Rgb8::new(0x23, 0x33, 0x48),
                Rgb8::new(0x3E, 0x52, 0x6C),
                tokens::AMBER_ACCENT,
                Rgb8::new(0x1D, 0x21, 0x28),
                Rgb8::new(0x3A, 0x42, 0x50),
            ),
            PaletteKind::Mono => (
                Rgb8::new(0x10, 0x10, 0x10),
                Rgb8::new(0x1A, 0x1A, 0x1A),
                Rgb8::new(0x2D, 0x2D, 0x2D),
                Rgb8::new(0x52, 0x52, 0x52),
                tokens::TEXT_PRIMARY,
                Rgb8::new(0x1E, 0x1E, 0x1E),
                Rgb8::new(0x40, 0x40, 0x40),
            ),
        };

    // -------------------------------------------------------------------------
    // 1. MACHINED ANODIZED BASE PLINTH & BACK/SIDE ELEVATION GRATICULE CAGE
    // -------------------------------------------------------------------------
    let p_fl = Vec3::new(-hx, -hy, 0.0);
    let p_fr = Vec3::new(hx, -hy, 0.0);
    let p_br = Vec3::new(hx, hy, 0.0);
    let p_bl = Vec3::new(-hx, hy, 0.0);
    let b_fl = Vec3::new(-hx, -hy, plinth_z);
    let b_fr = Vec3::new(hx, -hy, plinth_z);
    let b_br = Vec3::new(hx, hy, plinth_z);
    let b_bl = Vec3::new(-hx, hy, plinth_z);

    // Base plinth floor + machined side faces
    canvas.draw_quad_lit(
        p_fl, plinth_top, p_fr, plinth_top, p_br, plinth_top, p_bl, plinth_top, 0.90, 0.12,
    );
    canvas.draw_quad_lit(
        b_fl,
        plinth_side,
        b_fr,
        plinth_side,
        p_fr,
        plinth_side,
        p_fl,
        plinth_side,
        0.72,
        0.35,
    );
    canvas.draw_quad_lit(
        b_fr,
        plinth_side,
        b_br,
        plinth_side,
        p_br,
        plinth_side,
        p_fr,
        plinth_side,
        0.65,
        0.35,
    );
    canvas.draw_quad_lit(
        b_bl,
        plinth_side,
        b_fl,
        plinth_side,
        p_fl,
        plinth_side,
        p_bl,
        plinth_side,
        0.65,
        0.35,
    );
    canvas.draw_quad_lit(
        b_br,
        plinth_side,
        b_bl,
        plinth_side,
        p_bl,
        plinth_side,
        p_br,
        plinth_side,
        0.65,
        0.35,
    );

    // Crisp plinth edge bevel lines
    for (a, b) in [
        (p_fl, p_fr),
        (p_fr, p_br),
        (p_br, p_bl),
        (p_bl, p_fl),
        (b_fl, b_fr),
        (b_fr, b_br),
        (b_br, b_bl),
        (b_bl, b_fl),
        (p_fl, b_fl),
        (p_fr, b_fr),
        (p_br, b_br),
        (p_bl, b_bl),
    ] {
        canvas.draw_line_3d(a, b, cage_edge, 0.72, 0.015);
    }

    // Back-wall (Y = +hy) and far-side vertical dB reference grid
    let side_x = if canvas.cam.eye.x < 0.0 { hx } else { -hx };
    for step in 1..=4 {
        let frac = (step as f32) / 4.0;
        let z = frac * max_z;
        canvas.draw_line_3d(
            Vec3::new(-hx, hy, z),
            Vec3::new(hx, hy, z),
            cage_grid,
            0.50,
            0.01,
        );
        canvas.draw_line_3d(
            Vec3::new(side_x, -hy, z),
            Vec3::new(side_x, hy, z),
            cage_grid,
            0.38,
            0.01,
        );
    }
    for step in 0..=4 {
        let frac = (step as f32) / 4.0;
        let x = -hx + frac * 2.0 * hx;
        canvas.draw_line_3d(
            Vec3::new(x, hy, 0.0),
            Vec3::new(x, hy, max_z),
            cage_grid,
            0.40,
            0.01,
        );
        let y = -hy + frac * 2.0 * hy;
        canvas.draw_line_3d(
            Vec3::new(side_x, y, 0.0),
            Vec3::new(side_x, y, max_z),
            cage_grid,
            0.32,
            0.01,
        );
    }

    // -------------------------------------------------------------------------
    // 2. RESAMPLE TIMELINE ONTO HIGH-DETAIL 3D TERRAIN MESH (PEAK-PRESERVING)
    // -------------------------------------------------------------------------
    let nx: usize = 176;
    let ny: usize = 96;
    let inv_db_span = 1.0 / (config.scale.max_db - config.scale.min_db).max(1e-3);
    let cadence_ns = estimate_cadence_ns(&sweeps).max(1_000_000);
    let max_hold_ns = cadence_ns.saturating_mul(2);

    // `row_vals[iy]` is `Some(vec of nx normalized heights in [0, 1])` or `None` for explicit gap
    let mut row_vals: Vec<Option<Vec<f32>>> = Vec::with_capacity(ny);
    let mut row_y: Vec<f32> = Vec::with_capacity(ny);

    for iy in 0..ny {
        let frac_t = (iy as f64) / ((ny - 1).max(1) as f64); // 0 = newest (front), 1 = oldest (back)
        let t_ns = t_end_ns.saturating_sub((frac_t * (t_span_ns as f64)).round() as u64);
        let y = -hy + (frac_t as f32) * (2.0 * hy);
        row_y.push(y);

        let in_gap = gaps
            .iter()
            .any(|g| t_ns >= g.start().as_ns() && t_ns < g.end().as_ns());
        if in_gap {
            row_vals.push(None);
            continue;
        }
        if let Some(sweep) = find_nearest_sweep(&sweeps, t_ns, max_hold_ns) {
            let bins = sweep.bins();
            let n_bins = bins.len();
            let mut heights = vec![0.0_f32; nx];
            if n_bins > 0 {
                for (ix, slot) in heights.iter_mut().enumerate().take(nx) {
                    let b0 = (ix * n_bins) / nx;
                    let b1 = (((ix + 1) * n_bins) / nx).max(b0 + 1).min(n_bins);
                    let reduced = DetectorMode::PositivePeak.reduce(&bins[b0.min(n_bins - 1)..b1]);
                    if let BinSample::Value(db) | BinSample::Clipped(db) = reduced {
                        *slot = ((db - config.scale.min_db) * inv_db_span).clamp(0.0, 1.0);
                    }
                }
            }
            row_vals.push(Some(heights));
        } else {
            row_vals.push(None);
        }
    }

    let x_of = |ix: usize| -> f32 { -hx + ((ix as f32) / ((nx - 1).max(1) as f32)) * (2.0 * hx) };

    // Render explicit gap canyons FIRST (sunken matte slab + 45-degree 3D hatch + amber rails)
    for gap in &gaps {
        let f_top = ((t_end_ns.saturating_sub(gap.end().as_ns().min(t_end_ns))) as f64)
            / (t_span_ns as f64);
        let f_bot = ((t_end_ns.saturating_sub(gap.start().as_ns().max(t_start_ns))) as f64)
            / (t_span_ns as f64);
        let y0 = -hy + (f_top as f32) * (2.0 * hy);
        let y1 = -hy + (f_bot as f32) * (2.0 * hy);
        if (y1 - y0).abs() > 0.02 {
            let g0 = Vec3::new(-hx, y0, 0.008);
            let g1 = Vec3::new(hx, y0, 0.008);
            let g2 = Vec3::new(hx, y1, 0.008);
            let g3 = Vec3::new(-hx, y1, 0.008);
            canvas.draw_quad_lit(
                g0, gap_slab, g1, gap_slab, g2, gap_slab, g3, gap_slab, 0.95, 0.05,
            );
            // Crisp diagonal 45-degree hatch across the canyon floor
            let mut sx = -hx - (y1 - y0);
            while sx < hx + (y1 - y0) {
                let x_a = sx.clamp(-hx, hx);
                let y_a = (y0 + (x_a - sx)).clamp(y0, y1);
                let x_b = (sx + (y1 - y0)).clamp(-hx, hx);
                let y_b = (y0 + (x_b - sx)).clamp(y0, y1);
                if (x_b - x_a).abs() > 0.02 || (y_b - y_a).abs() > 0.02 {
                    canvas.draw_line_3d(
                        Vec3::new(x_a, y_a, 0.012),
                        Vec3::new(x_b, y_b, 0.012),
                        gap_hatch,
                        0.72,
                        0.02,
                    );
                }
                sx += 0.24;
            }
            // Glowing warm-amber canyon boundary rails
            canvas.draw_line_3d_thick(
                Vec3::new(-hx, y0, 0.02),
                Vec3::new(hx, y0, 0.02),
                accent,
                0.85,
                0.02,
            );
            canvas.draw_line_3d_thick(
                Vec3::new(-hx, y1, 0.02),
                Vec3::new(hx, y1, 0.02),
                accent,
                0.85,
                0.02,
            );
        }
    }

    // Pre-project every terrain grid vertex ONCE (eliminates 6x redundant camera projections)
    let mut grid_pos: Vec<Vec3> = vec![Vec3::ZERO; ny * nx];
    let mut grid_proj: Vec<Option<(f32, f32, f32)>> = vec![None; ny * nx];
    let mut grid_col: Vec<Rgb8> = vec![Rgb8::new(0, 0, 0); ny * nx];
    for iy in 0..ny {
        let Some(row) = &row_vals[iy] else {
            continue;
        };
        let y = row_y[iy];
        let base = iy * nx;
        for (ix, &v) in row.iter().enumerate().take(nx) {
            let p = Vec3::new(x_of(ix), y, v * max_z);
            grid_pos[base + ix] = p;
            grid_proj[base + ix] = canvas.project(p);
            grid_col[base + ix] = lut.sample(v);
        }
    }

    // Render Z-buffered Gouraud-shaded Oklab topographic mesh (strictly skipping gap boundaries!)
    for iy in 0..(ny - 1) {
        if row_vals[iy].is_none() || row_vals[iy + 1].is_none() {
            continue;
        }
        let b0 = iy * nx;
        let b1 = (iy + 1) * nx;
        for ix in 0..(nx - 1) {
            let (Some(s00), Some(s10), Some(s11), Some(s01)) = (
                grid_proj[b0 + ix],
                grid_proj[b0 + ix + 1],
                grid_proj[b1 + ix + 1],
                grid_proj[b1 + ix],
            ) else {
                continue;
            };
            let p00 = grid_pos[b0 + ix];
            let p10 = grid_pos[b0 + ix + 1];
            let p11 = grid_pos[b1 + ix + 1];
            let p01 = grid_pos[b1 + ix];
            let c00 = grid_col[b0 + ix];
            let c10 = grid_col[b0 + ix + 1];
            let c11 = grid_col[b1 + ix + 1];
            let c01 = grid_col[b1 + ix];

            canvas.draw_tri_projected_lit(p00, s00, c00, p10, s10, c10, p11, s11, c11, 0.64, 0.56);
            canvas.draw_tri_projected_lit(p00, s00, c00, p11, s11, c11, p01, s01, c01, 0.64, 0.56);
        }
    }

    // Front-edge luminous 1D curtain skirt (connects newest sweep cleanly down to base plinth)
    if let Some(front_row) = &row_vals[0] {
        let y0 = row_y[0];
        for ix in 0..(nx - 1) {
            let v0 = front_row[ix];
            let v1 = front_row[ix + 1];
            let x0 = x_of(ix);
            let x1 = x_of(ix + 1);
            let c0 = scale_rgb(lut.sample(v0), 0.52);
            let c1 = scale_rgb(lut.sample(v1), 0.52);
            canvas.draw_quad_lit(
                Vec3::new(x0, y0, 0.0),
                Rgb8::new(0x09, 0x10, 0x1A),
                Vec3::new(x1, y0, 0.0),
                Rgb8::new(0x09, 0x10, 0x1A),
                Vec3::new(x1, y0, v1 * max_z),
                c1,
                Vec3::new(x0, y0, v0 * max_z),
                c0,
                0.92,
                0.08,
            );
            let crest_c = lut.sample((v0.max(v1) + 0.16).min(1.0));
            canvas.draw_line_3d_thick(
                Vec3::new(x0, y0, v0 * max_z),
                Vec3::new(x1, y0, v1 * max_z),
                crest_c,
                0.95,
                0.03,
            );
        }
    }

    // Crisp Joy-Division / topographic iso-time frequency ridge hairlines every 4 rows
    for iy in (0..ny).step_by(4) {
        let Some(row) = &row_vals[iy] else {
            continue;
        };
        let y = row_y[iy];
        for ix in 0..(nx - 1) {
            let v0 = row[ix];
            let v1 = row[ix + 1];
            let vm = v0.max(v1);
            let c = lut.sample((vm + 0.22).min(1.0));
            let alpha = 0.16 + 0.34 * vm;
            canvas.draw_line_3d(
                Vec3::new(x_of(ix), y, v0 * max_z + 0.008),
                Vec3::new(x_of(ix + 1), y, v1 * max_z + 0.008),
                c,
                alpha,
                0.025,
            );
        }
    }

    // Subtle additive volumetric glow along incandescent high-energy peak crests (v > 0.72)
    for iy in (0..ny).step_by(3) {
        let Some(row) = &row_vals[iy] else {
            continue;
        };
        let y = row_y[iy];
        for ix in (0..nx).step_by(2) {
            let v = row[ix];
            if v > 0.72 {
                let c = lut.sample(v);
                canvas.draw_volumetric_splat(
                    Vec3::new(x_of(ix), y, v * max_z + 0.03),
                    0.18,
                    c,
                    (v - 0.70) * 0.24,
                );
            }
        }
    }

    // -------------------------------------------------------------------------
    // 3. 3D AXIS LABELS ALONG FRONT FREQUENCY EDGE & TIME EDGE
    // -------------------------------------------------------------------------
    if let Some(range) = summary.range {
        let lo_mhz = (range.low().as_hz() as f64) / 1_000_000.0;
        let span_mhz = (range.span().as_hz() as f64) / 1_000_000.0;
        let digits = crate::render::mhz_decimals(span_mhz * 1e6 / 4.0, 0);
        for step in 0..=4 {
            let frac = (step as f32) / 4.0;
            let x = -hx + frac * 2.0 * hx;
            let mhz = lo_mhz + f64::from(frac) * span_mhz;
            let lbl = if step == 0 || step == 4 {
                format!("{mhz:.digits$} MHz")
            } else {
                format!("{mhz:.digits$}")
            };
            if let Some((sx, sy, _)) = canvas.project(Vec3::new(x, -hy - 0.28, -0.18)) {
                let tw = measure_text(&lbl, 9.5);
                canvas.fb().draw_text_aa(
                    sx - tw * 0.5,
                    sy,
                    &lbl,
                    9.5,
                    1.15,
                    tokens::TEXT_MUTED,
                    0.92,
                );
            }
        }
    }

    // Time axis labels along the unobstructed camera-facing side edge
    let time_on_left = canvas.cam.eye.x < 0.0;
    let time_edge_x = if time_on_left { -hx - 0.36 } else { hx + 0.36 };
    let short_window = t_span_ns < 8_000_000_000;
    for step in 0..=4 {
        let frac = (step as f64) / 4.0;
        let y = -hy + (frac as f32) * 2.0 * hy;
        let t_s = (t_end_ns.saturating_sub((frac * (t_span_ns as f64)).round() as u64) as f64)
            / 1_000_000_000.0;
        let lbl = if short_window {
            format!("{t_s:.1}s")
        } else {
            format!("{:.0}s", t_s.round())
        };
        if let Some((sx, sy, _)) = canvas.project(Vec3::new(time_edge_x, y, -0.06)) {
            let draw_x = if time_on_left {
                sx - measure_text(&lbl, 9.5)
            } else {
                sx
            };
            canvas
                .fb()
                .draw_text_aa(draw_x, sy - 4.0, &lbl, 9.5, 1.15, tokens::TEXT_MUTED, 0.90);
        }
    }

    // -------------------------------------------------------------------------
    // 4. DATA-DRIVEN 3D SCIENTIFIC CALLOUTS (DERIVED STRICTLY FROM WindowSummary)
    // -------------------------------------------------------------------------
    if config.show_callouts
        && let Some(range) = summary.range
    {
        let lo_hz = range.low().as_hz() as f64;
        let span_hz = range.span().as_hz().max(1) as f64;
        let freq_to_x = |hz: u64| -> f32 {
            let f = (((hz as f64) - lo_hz) / span_hz).clamp(0.0, 1.0) as f32;
            -hx + f * 2.0 * hx
        };
        let time_to_y = |ms: u64| -> f32 {
            let t_ns = ms.saturating_mul(1_000_000);
            let f = ((t_end_ns.saturating_sub(t_ns.min(t_end_ns))) as f64) / (t_span_ns as f64);
            -hy + (f.clamp(0.0, 1.0) as f32) * 2.0 * hy
        };

        // Dominant steady carrier callout
        if let Some(p0) = summary.peaks.first() {
            let px = freq_to_x(p0.freq.as_hz());
            let pz = (((p0.max_db - config.scale.min_db) * inv_db_span).clamp(0.0, 1.0)) * max_z;
            let title = format!("{:.1} MHz CARRIER", (p0.freq.as_hz() as f64) / 1_000_000.0);
            let sub = format!(
                "{:.1} {} · {:.0}% OCC",
                p0.max_db,
                summary.unit.display_label(),
                p0.occupancy_fraction * 100.0
            );
            canvas.draw_3d_callout(
                Vec3::new(px, -hy * 0.82, pz),
                (-195.0, -96.0),
                &title,
                Some(&sub),
                accent,
            );
        }

        // Detected frequency hop callout
        if let Some(hop) = summary.hops.first() {
            let hx_pos = freq_to_x(hop.to_freq.as_hz());
            let hy_pos = time_to_y(hop.at_ms);
            let hz_pos =
                (((hop.post_hop_db - config.scale.min_db) * inv_db_span).clamp(0.0, 1.0)) * max_z;
            let title = format!("HOP · {:.2} s", (hop.at_ms as f64) / 1000.0);
            let sub = format!(
                "{:.0} -> {:.0} MHz",
                (hop.from_freq.as_hz() as f64) / 1_000_000.0,
                (hop.to_freq.as_hz() as f64) / 1_000_000.0
            );
            canvas.draw_3d_callout(
                Vec3::new(hx_pos, hy_pos, hz_pos),
                (34.0, -68.0),
                &title,
                Some(&sub),
                accent,
            );
        }

        // Explicit acquisition gap canyon callout
        if let Some(g) = summary.gaps.first() {
            let mid_ms = (g.start_ms + g.end_ms) / 2;
            let gy = time_to_y(mid_ms);
            let title = format!("GAP CANYON · {:.2} s", (g.duration_ms as f64) / 1000.0);
            let sub = format!("{} · UNBRIDGED", g.reason.as_label());
            canvas.draw_3d_callout(
                Vec3::new(-hx * 0.65, gy, 0.04),
                (-175.0, -56.0),
                &title,
                Some(&sub),
                accent,
            );
        }
    }

    // -------------------------------------------------------------------------
    // 5. STUDIO 3D CHROME, CALIBRATED COLORBAR & AXIS GIZMO
    // -------------------------------------------------------------------------
    let short_unit = match timeline.calibration().power_unit() {
        crate::units::PowerUnit::CalibratedDbm => "dBm",
        crate::units::PowerUnit::UncalibratedDbfsRel => "dBFS",
    };
    let t0 = format!("{:.0}", config.scale.max_db);
    let t1 = format!(
        "{:.0}",
        config.scale.min_db + 0.75 * (config.scale.max_db - config.scale.min_db)
    );
    let t2 = format!(
        "{:.0}",
        config.scale.min_db + 0.50 * (config.scale.max_db - config.scale.min_db)
    );
    let t3 = format!(
        "{:.0}",
        config.scale.min_db + 0.25 * (config.scale.max_db - config.scale.min_db)
    );
    let t4 = format!("{:.0}", config.scale.min_db);

    let telemetry = format!(
        "{}  ·  {} SWEEPS  ·  GAPS {}  ·  PEAK-PRESERVING 3D TOPOGRAPHY",
        timeline.calibration().power_unit().display_label(),
        summary.sweep_count,
        summary.gaps.len(),
    );
    let footer_left = format!(
        "CAM AZ {:.0} DEG · EL {:.0} DEG · DIST {:.1}  |  AXES: FREQ (X) x TIME (Y) x POWER (Z)",
        config.camera.yaw_deg, config.camera.pitch_deg, config.camera.distance
    );
    let footer_right = "SINGLE-RECEIVER SPECTROGRAM · NO SPATIAL HALLUCINATION";

    canvas.draw_axis_gizmo(("FREQ", "TIME", "dB"), config.palette);
    canvas.draw_studio_chrome(
        timeline.source(),
        "3D TERRAIN",
        &telemetry,
        &footer_left,
        footer_right,
        config.palette,
        short_unit,
        &[&t0, &t1, &t2, &t3, &t4],
    );

    Ok(canvas.into_framebuffer())
}

fn estimate_cadence_ns(sweeps: &[&SweepRow]) -> u64 {
    if sweeps.len() < 2 {
        return 50_000_000;
    }
    let mut diffs = Vec::with_capacity(sweeps.len() - 1);
    for w in sweeps.windows(2) {
        let dt = w[1]
            .timestamp()
            .monotonic
            .as_ns()
            .saturating_sub(w[0].timestamp().monotonic.as_ns());
        if dt > 0 {
            diffs.push(dt);
        }
    }
    if diffs.is_empty() {
        return 50_000_000;
    }
    diffs.sort_unstable();
    diffs[diffs.len() / 2]
}

fn find_nearest_sweep<'a>(
    sweeps: &[&'a SweepRow],
    target_ns: u64,
    max_delta_ns: u64,
) -> Option<&'a SweepRow> {
    if sweeps.is_empty() {
        return None;
    }
    let idx = sweeps.partition_point(|r| r.timestamp().monotonic.as_ns() < target_ns);
    let mut best: Option<(&'a SweepRow, u64)> = None;
    for cand in [idx.saturating_sub(1), idx] {
        if let Some(&row) = sweeps.get(cand) {
            let d = row.timestamp().monotonic.as_ns().abs_diff(target_ns);
            if d <= max_delta_ns && best.is_none_or(|(_, bd)| d < bd) {
                best = Some((row, d));
            }
        }
    }
    best.map(|(r, _)| r)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::{Terrain3DConfig, render_terrain_3d};
    use crate::fixture::generate_canonical_v1;
    use crate::palette::PaletteKind;
    use crate::sha256::sha256_hex;

    #[test]
    fn terrain_3d_render_is_deterministic_valid_png_and_supports_mono() {
        let (_, tl) = generate_canonical_v1().unwrap();
        let cfg = Terrain3DConfig {
            width: 800,
            height: 600,
            ..Terrain3DConfig::default()
        };
        let p1 = render_terrain_3d(&tl, cfg).unwrap().to_png_bytes();
        let p2 = render_terrain_3d(&tl, cfg).unwrap().to_png_bytes();
        assert_eq!(&p1[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        assert_eq!(sha256_hex(&p1), sha256_hex(&p2));

        let mono = render_terrain_3d(
            &tl,
            Terrain3DConfig {
                palette: PaletteKind::Mono,
                ..cfg
            },
        )
        .unwrap()
        .to_png_bytes();
        assert_ne!(sha256_hex(&p1), sha256_hex(&mono));
    }
}
