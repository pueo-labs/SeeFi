//! Mode 1: Interactive 3D Topographic Spectral Landscape (`Frequency x Time x Power`).
//!
//! Renders any `SpectrumTimeline` (`SYNTHETIC`, `REPLAY`, or `LIVE`) into a physically honest
//! 3D elevation surface using `render3d::Canvas3D` (pure Rust, zero external crates):
//! - Every vertex height is an exact positive-peak reduced spectral bin measurement across
//!   both frequency and time buckets so one-sweep bursts are never silently dropped.
//! - Explicit acquisition gaps and missing bins carve unbridged canyons (zero bridging triangles).
//! - Two explicitly labeled presentations share the exact same mesh geometry, camera, peak
//!   retention, time range, locked dB LUT, and data-driven annotations:
//!   - [`TerrainViewMode::Studio`]: expressive Gouraud-lit surface with iso-time ridges and crest glow.
//!   - [`TerrainViewMode::Calibrated`]: measurement-oriented unlit scalar LUT mapping evaluated per
//!     pixel after perspective-correct interpolation, with a subdued neutral plinth, optional
//!     value-derived iso-dB contour hairlines, and zero lighting distortion or additive crest glow.

use crate::error::CoreError;
use crate::font::measure_text;
use crate::palette::{PaletteKind, PaletteLut, Rgb8, tokens};
use crate::provenance::SourceKind;
use crate::render::{FrameBuffer, ScaleBounds};
use crate::render3d::{Canvas3D, OrbitCamera, Vec3, scale_rgb};
use crate::spectrum::{
    AcquisitionGap, BinSample, GapReason, SpectrumTimeline, SweepRow, TimelineEntry,
};
use crate::summary::WindowSummary;
use crate::units::PowerUnit;

const TERRAIN_HX: f32 = 3.6;
const TERRAIN_HY: f32 = 2.7;
const TERRAIN_MAX_Z: f32 = 2.15;
const TERRAIN_PLINTH_Z: f32 = -0.22;
const TERRAIN_NX: usize = 176;
const TERRAIN_NY: usize = 96;

/// Presentation mode for the 3D Topographic Spectral Landscape.
///
/// Both views consume the exact same peak-retained mesh geometry, camera pose, time span,
/// locked dB scale, gap mask, and `WindowSummary` annotations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TerrainViewMode {
    /// Expressive studio-lit Gouraud topography with iso-time ridge hairlines and peak crest glow.
    #[default]
    Studio,
    /// Measurement-oriented unlit scalar view evaluating the locked LUT per pixel after
    /// perspective-correct interpolation, with a subdued neutral plinth and optional
    /// value-derived iso-dB contour hairlines (zero lighting distortion or additive glow).
    Calibrated,
}

impl TerrainViewMode {
    /// Short uppercase badge label for window chrome and diagnostics.
    #[must_use]
    pub const fn as_label(self) -> &'static str {
        match self {
            Self::Studio => "STUDIO",
            Self::Calibrated => "CALIBRATED",
        }
    }
}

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
    /// Expressive studio-lit or measurement-oriented calibrated unlit scalar view.
    pub view_mode: TerrainViewMode,
    /// Draw iso-dB contour hairlines derived strictly from sampled values in `Calibrated` mode.
    pub show_contours: bool,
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
            view_mode: TerrainViewMode::Studio,
            show_contours: true,
        }
    }
}

/// Exact retained spectral bin or explicit acquisition gap resolved from a 3D terrain pixel.
///
/// Always reconciles back to the retained bin measurement, never by inverting a shaded pixel.
#[derive(Debug, Clone, PartialEq)]
pub enum TerrainPick {
    /// A retained spectral measurement cell (`Value` or `Clipped`, never `Missing`).
    Sample {
        /// Monotonic timestamp of the retained sweep in milliseconds.
        timestamp_ms: u64,
        /// Zero-based bin index within the sweep.
        bin_index: usize,
        /// Inclusive lower frequency bound of the bin in Hz.
        freq_lo_hz: u64,
        /// Exclusive upper frequency bound of the bin in Hz.
        freq_hi_hz: u64,
        /// Exact retained sample value.
        sample: BinSample,
        /// Power unit declared by the timeline's calibration state.
        unit: PowerUnit,
        /// Provenance of the timeline.
        source: SourceKind,
        /// Normalized scalar position `v in [0, 1]` on the active display scale.
        normalized_v: f32,
        /// Exact unlit LUT RGB corresponding to `normalized_v` on the active palette.
        calibrated_rgb: Rgb8,
        /// 3D world-space position of the retained mesh vertex.
        world_pos: Vec3,
        /// Projected screen coordinate `(sx, sy)` of the retained mesh vertex.
        screen_xy: (f32, f32),
    },
    /// An explicit unbridged acquisition gap canyon (no power value invented).
    Gap {
        /// Gap start timestamp in milliseconds.
        start_ms: u64,
        /// Gap end timestamp in milliseconds.
        end_ms: u64,
        /// Recorded reason for the acquisition gap.
        reason: GapReason,
    },
}

impl TerrainPick {
    /// Format a compact, honest readout string preserving provenance, units, and gap semantics.
    #[must_use]
    pub fn format_readout(&self) -> String {
        match self {
            Self::Sample {
                timestamp_ms,
                bin_index,
                freq_lo_hz,
                freq_hi_hz,
                sample,
                unit,
                source,
                ..
            } => {
                let center_mhz = ((*freq_lo_hz + *freq_hi_hz) as f64) * 0.5 / 1_000_000.0;
                let t_s = (*timestamp_ms as f64) / 1000.0;
                let level = match sample {
                    BinSample::Value(db) => format!("{db:.2} {}", unit.display_label()),
                    BinSample::Clipped(db) => format!("{db:.2} {} [CLIPPED]", unit.display_label()),
                    BinSample::Missing => "MISSING".to_owned(),
                };
                format!(
                    "{center_mhz:.3} MHz (bin {}) @ {t_s:.2}s : {level} [{}]",
                    bin_index + 1,
                    source.badge()
                )
            }
            Self::Gap {
                start_ms,
                end_ms,
                reason,
            } => {
                format!(
                    "GAP {:.2}s..{:.2}s ({}) : POWER UNKNOWN (UNBRIDGED)",
                    (*start_ms as f64) / 1000.0,
                    (*end_ms as f64) / 1000.0,
                    reason.as_label()
                )
            }
        }
    }
}

/// Structural integrity and memory summary for the peak-retained 3D terrain mesh.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerrainMeshStats {
    /// Number of valid measured mesh vertices (`Value` or `Clipped`).
    pub valid_vertices: usize,
    /// Number of vertices skipped due to `BinSample::Missing` or missing sweep coverage.
    pub missing_vertices: usize,
    /// Number of time rows falling inside explicit acquisition gaps or lacking coverage.
    pub gap_rows: usize,
    /// Total terrain surface triangles emitted.
    pub triangles_emitted: usize,
    /// Count of emitted terrain triangles whose time span overlaps any explicit gap (must be `0`).
    pub triangles_bridging_gaps: usize,
    /// Approximate heap footprint of the mesh grid arrays in bytes.
    pub estimated_mesh_bytes: usize,
}

#[derive(Debug, Clone, Copy)]
struct RetainedCell {
    v: f32,
    timestamp_ms: u64,
    bin_index: usize,
    freq_lo_hz: u64,
    freq_hi_hz: u64,
    sample: BinSample,
}

struct TerrainMesh {
    nx: usize,
    ny: usize,
    t_start_ns: u64,
    t_end_ns: u64,
    t_span_ns: u64,
    scale: ScaleBounds,
    unit: PowerUnit,
    source: SourceKind,
    gaps: Vec<AcquisitionGap>,
    row_t_ns: Vec<u64>,
    row_y: Vec<f32>,
    /// True if row `iy` and row `iy + 1` must NOT be connected (gap or missing row between them).
    row_gap_after: Vec<bool>,
    /// `row_cells[iy]` is `Some(vec of nx Option<RetainedCell>)` or `None` for an explicit gap row.
    row_cells: Vec<Option<Vec<Option<RetainedCell>>>>,
}

impl TerrainMesh {
    fn build(timeline: &SpectrumTimeline, config: Terrain3DConfig) -> Result<Self, CoreError> {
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
                    min_t_ns =
                        Some(min_t_ns.map_or(g.start().as_ns(), |m| m.min(g.start().as_ns())));
                    max_t_ns = max_t_ns.max(g_end);
                    gaps.push(*g);
                }
            }
        }

        let scale = if !config.scale.locked && !sweeps.is_empty() {
            config.scale.fitted_to(&sweeps)
        } else {
            config.scale
        };

        let t_start_ns = min_t_ns.unwrap_or(0);
        let t_end_ns = config
            .freeze_at_ms
            .map_or(max_t_ns, |ms| max_t_ns.max(ms.saturating_mul(1_000_000)))
            .max(t_start_ns.saturating_add(1_000_000));
        let t_span_ns = (t_end_ns - t_start_ns).max(1);

        let nx = TERRAIN_NX;
        let ny = TERRAIN_NY;
        let inv_db_span = 1.0 / (scale.max_db - scale.min_db).max(1e-3);
        let cadence_ns = estimate_cadence_ns(&sweeps).max(1_000_000);
        let max_hold_ns = cadence_ns.saturating_mul(2);

        let mut row_t_ns = Vec::with_capacity(ny);
        let mut row_y = Vec::with_capacity(ny);
        for iy in 0..ny {
            let frac_t = (iy as f64) / ((ny - 1).max(1) as f64); // 0 = newest (front), 1 = oldest (back)
            let t_ns = t_end_ns.saturating_sub((frac_t * (t_span_ns as f64)).round() as u64);
            let y = -TERRAIN_HY + (frac_t as f32) * (2.0 * TERRAIN_HY);
            row_t_ns.push(t_ns);
            row_y.push(y);
        }

        let mut row_cells: Vec<Option<Vec<Option<RetainedCell>>>> = Vec::with_capacity(ny);
        let mut bucket_sweeps: Vec<&SweepRow> = Vec::new();

        for iy in 0..ny {
            let t_ns = row_t_ns[iy];
            let in_gap = gaps
                .iter()
                .any(|g| t_ns >= g.start().as_ns() && t_ns < g.end().as_ns());
            if in_gap {
                row_cells.push(None);
                continue;
            }

            // Half-bucket time window around row `iy` so one-sweep bursts between grid rows
            // are peak-retained into the closest non-gapped row without ever crossing a gap.
            let win_hi = if iy == 0 {
                t_end_ns
            } else {
                t_ns.saturating_add(row_t_ns[iy - 1].saturating_sub(t_ns) / 2)
            };
            let win_lo = if iy + 1 == ny {
                t_start_ns
            } else {
                row_t_ns[iy + 1].saturating_add(t_ns.saturating_sub(row_t_ns[iy + 1]) / 2)
            };

            bucket_sweeps.clear();
            let lo_idx = sweeps.partition_point(|r| r.timestamp().monotonic.as_ns() < win_lo);
            for &row in &sweeps[lo_idx..] {
                let st = row.timestamp().monotonic.as_ns();
                if st > win_hi {
                    break;
                }
                if !gap_between(&gaps, st, t_ns) {
                    bucket_sweeps.push(row);
                }
            }
            if bucket_sweeps.is_empty()
                && let Some(nearest) = find_nearest_sweep(&sweeps, t_ns, max_hold_ns)
                && !gap_between(&gaps, nearest.timestamp().monotonic.as_ns(), t_ns)
            {
                bucket_sweeps.push(nearest);
            }

            if bucket_sweeps.is_empty() {
                row_cells.push(None);
                continue;
            }

            let mut cells: Vec<Option<RetainedCell>> = vec![None; nx];
            for &sweep in &bucket_sweeps {
                let bins = sweep.bins();
                let n_bins = bins.len();
                if n_bins == 0 {
                    continue;
                }
                let sweep_ms = sweep.timestamp().monotonic.as_ns() / 1_000_000;
                let low_hz = sweep.range().low().as_hz();
                let step_hz = sweep.bin_width().as_hz();

                for (ix, slot) in cells.iter_mut().enumerate().take(nx) {
                    let b0 = (ix * n_bins) / nx;
                    let b1 = (((ix + 1) * n_bins) / nx).max(b0 + 1).min(n_bins);
                    let start = b0.min(n_bins - 1);
                    let mut best: Option<(usize, BinSample, f32)> = None;
                    for (offset, &sample) in bins[start..b1].iter().enumerate() {
                        if let Some(db) = sample.as_finite_db()
                            && best.is_none_or(|(_, _, prev_db)| db > prev_db)
                        {
                            best = Some((start + offset, sample, db));
                        }
                    }
                    if let Some((bin_index, sample, db)) = best {
                        let replace = match slot {
                            None => true,
                            Some(prev) => prev
                                .sample
                                .as_finite_db()
                                .is_none_or(|prev_db| db > prev_db),
                        };
                        if replace {
                            let freq_lo_hz = low_hz.saturating_add((bin_index as u64) * step_hz);
                            let freq_hi_hz = freq_lo_hz.saturating_add(step_hz);
                            *slot = Some(RetainedCell {
                                v: ((db - scale.min_db) * inv_db_span).clamp(0.0, 1.0),
                                timestamp_ms: sweep_ms,
                                bin_index,
                                freq_lo_hz,
                                freq_hi_hz,
                                sample,
                            });
                        }
                    }
                }
            }
            row_cells.push(Some(cells));
        }

        let mut row_gap_after = vec![false; ny.saturating_sub(1)];
        for (iy, flag) in row_gap_after.iter_mut().enumerate() {
            if row_cells[iy].is_none() || row_cells[iy + 1].is_none() {
                *flag = true;
            } else {
                let t_hi = row_t_ns[iy];
                let t_lo = row_t_ns[iy + 1];
                *flag = gaps
                    .iter()
                    .any(|g| g.start().as_ns() < t_hi && g.end().as_ns() > t_lo);
            }
        }

        Ok(Self {
            nx,
            ny,
            t_start_ns,
            t_end_ns,
            t_span_ns,
            scale,
            unit: timeline.calibration().power_unit(),
            source: timeline.source(),
            gaps,
            row_t_ns,
            row_y,
            row_gap_after,
            row_cells,
        })
    }

    #[inline]
    fn x_of(&self, ix: usize) -> f32 {
        -TERRAIN_HX + ((ix as f32) / ((self.nx - 1).max(1) as f32)) * (2.0 * TERRAIN_HX)
    }

    #[inline]
    fn cell(&self, iy: usize, ix: usize) -> Option<RetainedCell> {
        self.row_cells.get(iy)?.as_ref()?.get(ix).copied().flatten()
    }

    fn stats(&self) -> TerrainMeshStats {
        let mut valid_vertices = 0usize;
        let mut missing_vertices = 0usize;
        let mut gap_rows = 0usize;
        for row in &self.row_cells {
            match row {
                None => {
                    gap_rows += 1;
                    missing_vertices += self.nx;
                }
                Some(cells) => {
                    for cell in cells {
                        if cell.is_some() {
                            valid_vertices += 1;
                        } else {
                            missing_vertices += 1;
                        }
                    }
                }
            }
        }

        let mut triangles_emitted = 0usize;
        let mut triangles_bridging_gaps = 0usize;
        for iy in 0..(self.ny - 1) {
            if self.row_gap_after[iy] {
                continue;
            }
            let t_hi = self.row_t_ns[iy];
            let t_lo = self.row_t_ns[iy + 1];
            let bridges = self
                .gaps
                .iter()
                .any(|g| g.start().as_ns() < t_hi && g.end().as_ns() > t_lo);
            for ix in 0..(self.nx - 1) {
                if self.cell(iy, ix).is_some()
                    && self.cell(iy, ix + 1).is_some()
                    && self.cell(iy + 1, ix + 1).is_some()
                    && self.cell(iy + 1, ix).is_some()
                {
                    triangles_emitted += 2;
                    if bridges {
                        triangles_bridging_gaps += 2;
                    }
                }
            }
        }

        let grid_verts = self.nx * self.ny;
        let estimated_mesh_bytes = grid_verts
            * (core::mem::size_of::<Option<RetainedCell>>()
                + core::mem::size_of::<Vec3>()
                + core::mem::size_of::<Option<(f32, f32, f32)>>()
                + core::mem::size_of::<Rgb8>());

        TerrainMeshStats {
            valid_vertices,
            missing_vertices,
            gap_rows,
            triangles_emitted,
            triangles_bridging_gaps,
            estimated_mesh_bytes,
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
    let mesh = TerrainMesh::build(timeline, config)?;
    let calibrated = config.view_mode == TerrainViewMode::Calibrated;

    let lut = PaletteLut::cached(config.palette);
    let mut canvas = Canvas3D::new(config.width, config.height, config.palette, config.camera);

    let hx = TERRAIN_HX;
    let hy = TERRAIN_HY;
    let max_z = TERRAIN_MAX_Z;
    let plinth_z = TERRAIN_PLINTH_Z;

    let (plinth_top, plinth_side, cage_grid, cage_edge, accent, gap_slab, gap_hatch) =
        match (config.palette, calibrated) {
            (PaletteKind::RadioLight, false) => (
                Rgb8::new(0x0B, 0x11, 0x1B),
                Rgb8::new(0x13, 0x1A, 0x26),
                Rgb8::new(0x23, 0x33, 0x48),
                Rgb8::new(0x3E, 0x52, 0x6C),
                tokens::AMBER_ACCENT,
                Rgb8::new(0x1D, 0x21, 0x28),
                Rgb8::new(0x3A, 0x42, 0x50),
            ),
            (PaletteKind::RadioLight, true) => (
                Rgb8::new(0x10, 0x13, 0x18),
                Rgb8::new(0x16, 0x1A, 0x20),
                Rgb8::new(0x26, 0x2E, 0x3A),
                Rgb8::new(0x42, 0x4C, 0x5A),
                tokens::AMBER_ACCENT,
                Rgb8::new(0x22, 0x26, 0x2E),
                Rgb8::new(0x48, 0x50, 0x5E),
            ),
            (PaletteKind::Mono, false) => (
                Rgb8::new(0x10, 0x10, 0x10),
                Rgb8::new(0x1A, 0x1A, 0x1A),
                Rgb8::new(0x2D, 0x2D, 0x2D),
                Rgb8::new(0x52, 0x52, 0x52),
                tokens::TEXT_PRIMARY,
                Rgb8::new(0x1E, 0x1E, 0x1E),
                Rgb8::new(0x40, 0x40, 0x40),
            ),
            (PaletteKind::Mono, true) => (
                Rgb8::new(0x11, 0x11, 0x11),
                Rgb8::new(0x18, 0x18, 0x18),
                Rgb8::new(0x2E, 0x2E, 0x2E),
                Rgb8::new(0x50, 0x50, 0x50),
                tokens::TEXT_PRIMARY,
                Rgb8::new(0x24, 0x24, 0x24),
                Rgb8::new(0x4E, 0x4E, 0x4E),
            ),
        };

    // -------------------------------------------------------------------------
    // 1. BASE PLINTH & BACK/SIDE ELEVATION GRATICULE CAGE (NON-DATA SURFACE)
    // -------------------------------------------------------------------------
    let p_fl = Vec3::new(-hx, -hy, 0.0);
    let p_fr = Vec3::new(hx, -hy, 0.0);
    let p_br = Vec3::new(hx, hy, 0.0);
    let p_bl = Vec3::new(-hx, hy, 0.0);
    let b_fl = Vec3::new(-hx, -hy, plinth_z);
    let b_fr = Vec3::new(hx, -hy, plinth_z);
    let b_br = Vec3::new(hx, hy, plinth_z);
    let b_bl = Vec3::new(-hx, hy, plinth_z);

    let (top_amb, top_diff, side_amb, side_diff) = if calibrated {
        (0.92, 0.08, 0.80, 0.16)
    } else {
        (0.90, 0.12, 0.65, 0.35)
    };
    canvas.draw_quad_lit(
        p_fl, plinth_top, p_fr, plinth_top, p_br, plinth_top, p_bl, plinth_top, top_amb, top_diff,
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
        if calibrated { 0.84 } else { 0.72 },
        side_diff,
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
        side_amb,
        side_diff,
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
        side_amb,
        side_diff,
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
        side_amb,
        side_diff,
    );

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
        canvas.draw_line_3d(a, b, cage_edge, if calibrated { 0.62 } else { 0.72 }, 0.015);
    }

    let side_x = if canvas.cam.eye.x < 0.0 { hx } else { -hx };
    for step in 1..=4 {
        let frac = (step as f32) / 4.0;
        let z = frac * max_z;
        canvas.draw_line_3d(
            Vec3::new(-hx, hy, z),
            Vec3::new(hx, hy, z),
            cage_grid,
            if calibrated { 0.44 } else { 0.50 },
            0.01,
        );
        canvas.draw_line_3d(
            Vec3::new(side_x, -hy, z),
            Vec3::new(side_x, hy, z),
            cage_grid,
            if calibrated { 0.34 } else { 0.38 },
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
            if calibrated { 0.34 } else { 0.40 },
            0.01,
        );
        let y = -hy + frac * 2.0 * hy;
        canvas.draw_line_3d(
            Vec3::new(side_x, y, 0.0),
            Vec3::new(side_x, y, max_z),
            cage_grid,
            if calibrated { 0.28 } else { 0.32 },
            0.01,
        );
    }

    // -------------------------------------------------------------------------
    // 2. EXPLICIT GAP CANYONS (UNBRIDGED MATTE HATCHED SLABS)
    // -------------------------------------------------------------------------
    for gap in &mesh.gaps {
        let f_top = ((mesh
            .t_end_ns
            .saturating_sub(gap.end().as_ns().min(mesh.t_end_ns))) as f64)
            / (mesh.t_span_ns as f64);
        let f_bot = ((mesh
            .t_end_ns
            .saturating_sub(gap.start().as_ns().max(mesh.t_start_ns))) as f64)
            / (mesh.t_span_ns as f64);
        let y0 = -hy + (f_top as f32) * (2.0 * hy);
        let y1 = -hy + (f_bot as f32) * (2.0 * hy);
        if (y1 - y0).abs() > 0.02 {
            let g0 = Vec3::new(-hx, y0, 0.008);
            let g1 = Vec3::new(hx, y0, 0.008);
            let g2 = Vec3::new(hx, y1, 0.008);
            let g3 = Vec3::new(-hx, y1, 0.008);
            canvas.draw_quad_lit(
                g0, gap_slab, g1, gap_slab, g2, gap_slab, g3, gap_slab, 0.96, 0.04,
            );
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
                        0.76,
                        0.02,
                    );
                }
                sx += 0.24;
            }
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

    // -------------------------------------------------------------------------
    // 3. SHARED PEAK-RETAINED TERRAIN MESH (STUDIO LIT vs CALIBRATED UNLIT SCALAR)
    // -------------------------------------------------------------------------
    let nx = mesh.nx;
    let ny = mesh.ny;
    let mut grid_pos: Vec<Vec3> = vec![Vec3::ZERO; ny * nx];
    let mut grid_proj: Vec<Option<(f32, f32, f32)>> = vec![None; ny * nx];
    let mut grid_val: Vec<Option<f32>> = vec![None; ny * nx];
    let mut grid_col: Vec<Rgb8> = vec![Rgb8::new(0, 0, 0); ny * nx];

    for iy in 0..ny {
        let Some(row) = &mesh.row_cells[iy] else {
            continue;
        };
        let y = mesh.row_y[iy];
        let base = iy * nx;
        for (ix, cell_opt) in row.iter().enumerate().take(nx) {
            let Some(cell) = cell_opt else {
                continue;
            };
            let p = Vec3::new(mesh.x_of(ix), y, cell.v * max_z);
            grid_pos[base + ix] = p;
            grid_proj[base + ix] = canvas.project(p);
            grid_val[base + ix] = Some(cell.v);
            if !calibrated {
                grid_col[base + ix] = lut.sample(cell.v);
            }
        }
    }

    // Emit surface triangles strictly skipping gaps and missing cells.
    for (iy, &gap_after) in mesh.row_gap_after.iter().enumerate().take(ny - 1) {
        if gap_after {
            continue;
        }
        let b0 = iy * nx;
        let b1 = (iy + 1) * nx;
        for ix in 0..(nx - 1) {
            let (Some(v00), Some(v10), Some(v11), Some(v01)) = (
                grid_val[b0 + ix],
                grid_val[b0 + ix + 1],
                grid_val[b1 + ix + 1],
                grid_val[b1 + ix],
            ) else {
                continue;
            };
            let (Some(s00), Some(s10), Some(s11), Some(s01)) = (
                grid_proj[b0 + ix],
                grid_proj[b0 + ix + 1],
                grid_proj[b1 + ix + 1],
                grid_proj[b1 + ix],
            ) else {
                continue;
            };

            if calibrated {
                canvas.draw_tri_projected_scalar(s00, v00, s10, v10, s11, v11, config.palette);
                canvas.draw_tri_projected_scalar(s00, v00, s11, v11, s01, v01, config.palette);
            } else {
                let p00 = grid_pos[b0 + ix];
                let p10 = grid_pos[b0 + ix + 1];
                let p11 = grid_pos[b1 + ix + 1];
                let p01 = grid_pos[b1 + ix];
                let c00 = grid_col[b0 + ix];
                let c10 = grid_col[b0 + ix + 1];
                let c11 = grid_col[b1 + ix + 1];
                let c01 = grid_col[b1 + ix];
                canvas.draw_tri_projected_lit(
                    p00, s00, c00, p10, s10, c10, p11, s11, c11, 0.64, 0.56,
                );
                canvas.draw_tri_projected_lit(
                    p00, s00, c00, p11, s11, c11, p01, s01, c01, 0.64, 0.56,
                );
            }
        }
    }

    // Front-edge curtain skirt (connects newest valid sweep cleanly down to base plinth)
    if let Some(front_row) = &mesh.row_cells[0] {
        let y0 = mesh.row_y[0];
        for ix in 0..(nx - 1) {
            let (Some(c_l), Some(c_r)) = (front_row[ix], front_row[ix + 1]) else {
                continue;
            };
            let v0 = c_l.v;
            let v1 = c_r.v;
            let x0 = mesh.x_of(ix);
            let x1 = mesh.x_of(ix + 1);
            if calibrated {
                let skirt_bot = Rgb8::new(0x0D, 0x10, 0x15);
                let skirt_top = Rgb8::new(0x1B, 0x20, 0x28);
                canvas.draw_quad_lit(
                    Vec3::new(x0, y0, 0.0),
                    skirt_bot,
                    Vec3::new(x1, y0, 0.0),
                    skirt_bot,
                    Vec3::new(x1, y0, v1 * max_z),
                    skirt_top,
                    Vec3::new(x0, y0, v0 * max_z),
                    skirt_top,
                    0.94,
                    0.06,
                );
                let rim = match config.palette {
                    PaletteKind::RadioLight => Rgb8::new(0x52, 0x5E, 0x70),
                    PaletteKind::Mono => Rgb8::new(0x64, 0x64, 0x64),
                };
                canvas.draw_line_3d(
                    Vec3::new(x0, y0, v0 * max_z),
                    Vec3::new(x1, y0, v1 * max_z),
                    rim,
                    0.42,
                    0.02,
                );
            } else {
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
    }

    if calibrated {
        if config.show_contours {
            // Value-derived iso-dB contour hairlines at the exact 25% / 50% / 75% colorbar ticks.
            let contour_levels: [(f32, Rgb8, Rgb8, f32); 3] = [
                (
                    0.25,
                    Rgb8::new(0xB4, 0xC2, 0xD4),
                    Rgb8::new(0xB8, 0xB8, 0xB8),
                    0.34,
                ),
                (
                    0.50,
                    Rgb8::new(0xE0, 0xE6, 0xEE),
                    Rgb8::new(0xDC, 0xDC, 0xDC),
                    0.34,
                ),
                (
                    0.75,
                    Rgb8::new(0x14, 0x18, 0x20),
                    Rgb8::new(0x14, 0x14, 0x14),
                    0.44,
                ),
            ];
            let z_lift = Vec3::new(0.0, 0.0, 0.008);
            for (iy, &gap_after) in mesh.row_gap_after.iter().enumerate().take(ny - 1) {
                if gap_after {
                    continue;
                }
                let b0 = iy * nx;
                let b1 = (iy + 1) * nx;
                for ix in 0..(nx - 1) {
                    let (Some(v00), Some(v10), Some(v11), Some(v01)) = (
                        grid_val[b0 + ix],
                        grid_val[b0 + ix + 1],
                        grid_val[b1 + ix + 1],
                        grid_val[b1 + ix],
                    ) else {
                        continue;
                    };
                    let vmin = v00.min(v10).min(v11).min(v01);
                    let vmax = v00.max(v10).max(v11).max(v01);
                    if vmax - vmin < 1e-4 {
                        continue;
                    }
                    let p00 = grid_pos[b0 + ix];
                    let p10 = grid_pos[b0 + ix + 1];
                    let p11 = grid_pos[b1 + ix + 1];
                    let p01 = grid_pos[b1 + ix];
                    for (level, col_radio, col_mono, alpha) in contour_levels {
                        if level <= vmin || level > vmax {
                            continue;
                        }
                        let col = match config.palette {
                            PaletteKind::RadioLight => col_radio,
                            PaletteKind::Mono => col_mono,
                        };
                        let mut pts = [Vec3::ZERO; 4];
                        let mut count = 0usize;
                        for (pa, va, pb, vb) in [
                            (p00, v00, p10, v10),
                            (p10, v10, p11, v11),
                            (p11, v11, p01, v01),
                            (p01, v01, p00, v00),
                        ] {
                            if (va < level && vb >= level) || (vb < level && va >= level) {
                                let t = ((level - va) / (vb - va)).clamp(0.0, 1.0);
                                pts[count] = pa.lerp(pb, t) + z_lift;
                                count += 1;
                            }
                        }
                        if count == 2 {
                            canvas.draw_line_3d(pts[0], pts[1], col, alpha, 0.018);
                        } else if count == 4 {
                            let center = 0.25 * (v00 + v10 + v11 + v01);
                            if (v00 >= level) == (center >= level) {
                                canvas.draw_line_3d(pts[0], pts[3], col, alpha, 0.018);
                                canvas.draw_line_3d(pts[1], pts[2], col, alpha, 0.018);
                            } else {
                                canvas.draw_line_3d(pts[0], pts[1], col, alpha, 0.018);
                                canvas.draw_line_3d(pts[2], pts[3], col, alpha, 0.018);
                            }
                        }
                    }
                }
            }
        }
    } else {
        // Studio expressive iso-time frequency ridge hairlines every 4 rows
        for iy in (0..ny).step_by(4) {
            let Some(row) = &mesh.row_cells[iy] else {
                continue;
            };
            let y = mesh.row_y[iy];
            for ix in 0..(nx - 1) {
                let (Some(c0), Some(c1)) = (row[ix], row[ix + 1]) else {
                    continue;
                };
                let v0 = c0.v;
                let v1 = c1.v;
                let vm = v0.max(v1);
                let c = lut.sample((vm + 0.22).min(1.0));
                let alpha = 0.16 + 0.34 * vm;
                canvas.draw_line_3d(
                    Vec3::new(mesh.x_of(ix), y, v0 * max_z + 0.008),
                    Vec3::new(mesh.x_of(ix + 1), y, v1 * max_z + 0.008),
                    c,
                    alpha,
                    0.025,
                );
            }
        }

        // Studio expressive additive volumetric glow along incandescent high-energy peak crests
        for iy in (0..ny).step_by(3) {
            let Some(row) = &mesh.row_cells[iy] else {
                continue;
            };
            let y = mesh.row_y[iy];
            for ix in (0..nx).step_by(2) {
                let Some(cell) = row[ix] else {
                    continue;
                };
                let v = cell.v;
                if v > 0.72 {
                    let c = lut.sample(v);
                    canvas.draw_volumetric_splat(
                        Vec3::new(mesh.x_of(ix), y, v * max_z + 0.03),
                        0.18,
                        c,
                        (v - 0.70) * 0.24,
                    );
                }
            }
        }
    }

    // -------------------------------------------------------------------------
    // 4. 3D AXIS LABELS ALONG FRONT FREQUENCY EDGE & TIME EDGE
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

    let time_on_left = canvas.cam.eye.x < 0.0;
    let time_edge_x = if time_on_left { -hx - 0.36 } else { hx + 0.36 };
    let short_window = mesh.t_span_ns < 8_000_000_000;
    for step in 0..=4 {
        let frac = (step as f64) / 4.0;
        let y = -hy + (frac as f32) * 2.0 * hy;
        let t_s = (mesh
            .t_end_ns
            .saturating_sub((frac * (mesh.t_span_ns as f64)).round() as u64)
            as f64)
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
    // 5. DATA-DRIVEN 3D SCIENTIFIC CALLOUTS (DERIVED STRICTLY FROM WindowSummary)
    // -------------------------------------------------------------------------
    let inv_db_span = 1.0 / (mesh.scale.max_db - mesh.scale.min_db).max(1e-3);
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
            let f = ((mesh.t_end_ns.saturating_sub(t_ns.min(mesh.t_end_ns))) as f64)
                / (mesh.t_span_ns as f64);
            -hy + (f.clamp(0.0, 1.0) as f32) * 2.0 * hy
        };

        if let Some(p0) = summary.peaks.first() {
            let px = freq_to_x(p0.freq.as_hz());
            let pz = (((p0.max_db - mesh.scale.min_db) * inv_db_span).clamp(0.0, 1.0)) * max_z;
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

        // The summary covers the whole recording. Label only what has happened by now.
        let now_ms = config.freeze_at_ms.unwrap_or(u64::MAX);

        if let Some(hop) = summary.hops.first().filter(|h| h.at_ms <= now_ms) {
            let hx_pos = freq_to_x(hop.to_freq.as_hz());
            let hy_pos = time_to_y(hop.at_ms);
            let hz_pos =
                (((hop.post_hop_db - mesh.scale.min_db) * inv_db_span).clamp(0.0, 1.0)) * max_z;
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

        if let Some(g) = summary.gaps.first().filter(|g| g.start_ms <= now_ms) {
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
    // 6. 3D CHROME, CALIBRATED COLORBAR & AXIS GIZMO
    // -------------------------------------------------------------------------
    let short_unit = match timeline.calibration().power_unit() {
        PowerUnit::CalibratedDbm => "dBm",
        PowerUnit::UncalibratedDbfsRel => "dBFS",
    };
    let t0 = format!("{:.0}", mesh.scale.max_db);
    let t1 = format!(
        "{:.0}",
        mesh.scale.min_db + 0.75 * (mesh.scale.max_db - mesh.scale.min_db)
    );
    let t2 = format!(
        "{:.0}",
        mesh.scale.min_db + 0.50 * (mesh.scale.max_db - mesh.scale.min_db)
    );
    let t3 = format!(
        "{:.0}",
        mesh.scale.min_db + 0.25 * (mesh.scale.max_db - mesh.scale.min_db)
    );
    let t4 = format!("{:.0}", mesh.scale.min_db);

    let mode_badge = if calibrated {
        "3D TERRAIN · CALIBRATED"
    } else {
        "3D TERRAIN · STUDIO"
    };
    let telemetry = if calibrated {
        format!(
            "{}  ·  {} SWEEPS  ·  GAPS {}  ·  UNLIT SCALAR LUT (EXACT LEGEND)",
            timeline.calibration().power_unit().display_label(),
            summary.sweep_count,
            summary.gaps.len(),
        )
    } else {
        format!(
            "{}  ·  {} SWEEPS  ·  GAPS {}  ·  STUDIO LIT TOPOGRAPHY",
            timeline.calibration().power_unit().display_label(),
            summary.sweep_count,
            summary.gaps.len(),
        )
    };
    let footer_left = format!(
        "CAM AZ {:.0} DEG · EL {:.0} DEG · DIST {:.1}  |  VIEW: {}  |  AXES: FREQ (X) x TIME (Y) x POWER (Z)",
        config.camera.yaw_deg,
        config.camera.pitch_deg,
        config.camera.distance,
        config.view_mode.as_label()
    );
    let footer_right = "SINGLE-RECEIVER SPECTROGRAM · NO SPATIAL HALLUCINATION";

    canvas.draw_axis_gizmo(("FREQ", "TIME", "dB"), config.palette);
    canvas.draw_studio_chrome(
        timeline.source(),
        mode_badge,
        &telemetry,
        &footer_left,
        footer_right,
        config.palette,
        short_unit,
        &[&t0, &t1, &t2, &t3, &t4],
    );

    Ok(canvas.into_framebuffer())
}

/// Reconcile a screen pixel `(px, py)` directly to the frontmost retained spectral bin or
/// explicit acquisition gap using the exact same mesh geometry and camera projection as
/// [`render_terrain_3d`].
///
/// Works identically for both [`TerrainViewMode::Studio`] and [`TerrainViewMode::Calibrated`]:
/// readouts come strictly from the retained bin measurement, never from inverting a shaded pixel.
pub fn inspect_terrain_pixel(
    timeline: &SpectrumTimeline,
    config: Terrain3DConfig,
    px: f32,
    py: f32,
) -> Result<Option<TerrainPick>, CoreError> {
    if !px.is_finite() || !py.is_finite() {
        return Ok(None);
    }
    let mesh = TerrainMesh::build(timeline, config)?;
    let (vp_x, vp_y, vp_w, vp_h) = terrain_viewport_rect(config.width, config.height);
    if px < (vp_x as f32)
        || px >= ((vp_x + vp_w) as f32)
        || py < (vp_y as f32)
        || py >= ((vp_y + vp_h) as f32)
    {
        return Ok(None);
    }

    let cam = config.camera.basis(vp_x, vp_y, vp_w, vp_h);
    let lut = PaletteLut::cached(config.palette);
    let hx = TERRAIN_HX;
    let hy = TERRAIN_HY;
    let max_z = TERRAIN_MAX_Z;

    let mut best_inv_z = 0.0_f32;
    let mut best_hit: Option<TerrainPick> = None;

    // 1. Test explicit unbridged gap canyon quads first (depth-tested against terrain below).
    for gap in &mesh.gaps {
        let f_top = ((mesh
            .t_end_ns
            .saturating_sub(gap.end().as_ns().min(mesh.t_end_ns))) as f64)
            / (mesh.t_span_ns as f64);
        let f_bot = ((mesh
            .t_end_ns
            .saturating_sub(gap.start().as_ns().max(mesh.t_start_ns))) as f64)
            / (mesh.t_span_ns as f64);
        let y0 = -hy + (f_top as f32) * (2.0 * hy);
        let y1 = -hy + (f_bot as f32) * (2.0 * hy);
        if (y1 - y0).abs() <= 0.02 {
            continue;
        }
        let g0 = Vec3::new(-hx, y0, 0.008);
        let g1 = Vec3::new(hx, y0, 0.008);
        let g2 = Vec3::new(hx, y1, 0.008);
        let g3 = Vec3::new(-hx, y1, 0.008);
        if let (Some(s0), Some(s1), Some(s2), Some(s3)) = (
            cam.project(g0),
            cam.project(g1),
            cam.project(g2),
            cam.project(g3),
        ) {
            for tri in [(s0, s1, s2), (s0, s2, s3)] {
                if let Some((inv_z, _)) = hit_projected_tri(tri.0, tri.1, tri.2, px, py)
                    && inv_z > best_inv_z
                {
                    best_inv_z = inv_z;
                    best_hit = Some(TerrainPick::Gap {
                        start_ms: gap.start().as_ns() / 1_000_000,
                        end_ms: gap.end().as_ns() / 1_000_000,
                        reason: gap.reason(),
                    });
                }
            }
        }
    }

    // 2. Test every emitted terrain surface triangle using exact Reverse-Z depth test.
    let nx = mesh.nx;
    let ny = mesh.ny;
    let mut grid_pos: Vec<Vec3> = vec![Vec3::ZERO; ny * nx];
    let mut grid_proj: Vec<Option<(f32, f32, f32)>> = vec![None; ny * nx];
    let mut grid_cell: Vec<Option<RetainedCell>> = vec![None; ny * nx];

    for iy in 0..ny {
        let Some(row) = &mesh.row_cells[iy] else {
            continue;
        };
        let y = mesh.row_y[iy];
        let base = iy * nx;
        for (ix, cell_opt) in row.iter().enumerate().take(nx) {
            let Some(cell) = cell_opt else {
                continue;
            };
            let p = Vec3::new(mesh.x_of(ix), y, cell.v * max_z);
            grid_pos[base + ix] = p;
            grid_proj[base + ix] = cam.project(p);
            grid_cell[base + ix] = Some(*cell);
        }
    }

    for iy in 0..(ny - 1) {
        if mesh.row_gap_after[iy] {
            continue;
        }
        let b0 = iy * nx;
        let b1 = (iy + 1) * nx;
        for ix in 0..(nx - 1) {
            let idx = [b0 + ix, b0 + ix + 1, b1 + ix + 1, b1 + ix];
            let (Some(s00), Some(s10), Some(s11), Some(s01)) = (
                grid_proj[idx[0]],
                grid_proj[idx[1]],
                grid_proj[idx[2]],
                grid_proj[idx[3]],
            ) else {
                continue;
            };
            if grid_cell[idx[0]].is_none()
                || grid_cell[idx[1]].is_none()
                || grid_cell[idx[2]].is_none()
                || grid_cell[idx[3]].is_none()
            {
                continue;
            }
            for (i0, i1, i2, s_a, s_b, s_c) in [
                (idx[0], idx[1], idx[2], s00, s10, s11),
                (idx[0], idx[2], idx[3], s00, s11, s01),
            ] {
                if let Some((inv_z, weights)) = hit_projected_tri(s_a, s_b, s_c, px, py)
                    && inv_z > best_inv_z
                {
                    let chosen = if weights[0] >= weights[1] && weights[0] >= weights[2] {
                        i0
                    } else if weights[1] >= weights[2] {
                        i1
                    } else {
                        i2
                    };
                    if let (Some(cell), Some((sx, sy, _))) = (grid_cell[chosen], grid_proj[chosen])
                    {
                        best_inv_z = inv_z;
                        best_hit = Some(TerrainPick::Sample {
                            timestamp_ms: cell.timestamp_ms,
                            bin_index: cell.bin_index,
                            freq_lo_hz: cell.freq_lo_hz,
                            freq_hi_hz: cell.freq_hi_hz,
                            sample: cell.sample,
                            unit: mesh.unit,
                            source: mesh.source,
                            normalized_v: cell.v,
                            calibrated_rgb: lut.sample(cell.v),
                            world_pos: grid_pos[chosen],
                            screen_xy: (sx, sy),
                        });
                    }
                }
            }
        }
    }

    Ok(best_hit)
}

/// Project the retained terrain mesh vertex nearest `(target_ms, target_hz)` onto screen space.
///
/// Useful for verifying scalar LUT pixel agreement and click-readout reconciliation against
/// known numerical samples without depending on shaded pixel inversion.
pub fn project_terrain_sample(
    timeline: &SpectrumTimeline,
    config: Terrain3DConfig,
    target_ms: u64,
    target_hz: u64,
) -> Result<Option<TerrainPick>, CoreError> {
    let mesh = TerrainMesh::build(timeline, config)?;
    let (vp_x, vp_y, vp_w, vp_h) = terrain_viewport_rect(config.width, config.height);
    let cam = config.camera.basis(vp_x, vp_y, vp_w, vp_h);
    let lut = PaletteLut::cached(config.palette);

    let mut best: Option<(u128, usize, usize, RetainedCell)> = None;
    let mut min_time_diff = u64::MAX;
    for row_opt in mesh.row_cells.iter().take(mesh.ny) {
        let Some(row) = row_opt else {
            continue;
        };
        for cell in row.iter().flatten() {
            let dt = cell.timestamp_ms.abs_diff(target_ms);
            if dt < min_time_diff {
                min_time_diff = dt;
            }
        }
    }
    if min_time_diff == u64::MAX {
        return Ok(None);
    }

    let time_tol = min_time_diff.saturating_add(50);
    for (iy, row_opt) in mesh.row_cells.iter().enumerate().take(mesh.ny) {
        let Some(row) = row_opt else {
            continue;
        };
        for (ix, cell_opt) in row.iter().enumerate() {
            let Some(cell) = cell_opt else {
                continue;
            };
            let dt = cell.timestamp_ms.abs_diff(target_ms);
            if dt > time_tol {
                continue;
            }
            let center_hz = cell.freq_lo_hz + (cell.freq_hi_hz - cell.freq_lo_hz) / 2;
            let df = center_hz.abs_diff(target_hz);
            // Weight frequency match strongly within the nearest time bucket.
            let score = u128::from(dt) * 1_000_000 + u128::from(df);
            if best.is_none_or(|(b_score, _, _, _)| score < b_score) {
                best = Some((score, iy, ix, *cell));
            }
        }
    }

    let Some((_, iy, ix, cell)) = best else {
        return Ok(None);
    };
    let world_pos = Vec3::new(mesh.x_of(ix), mesh.row_y[iy], cell.v * TERRAIN_MAX_Z);
    let Some((sx, sy, _)) = cam.project(world_pos) else {
        return Ok(None);
    };
    Ok(Some(TerrainPick::Sample {
        timestamp_ms: cell.timestamp_ms,
        bin_index: cell.bin_index,
        freq_lo_hz: cell.freq_lo_hz,
        freq_hi_hz: cell.freq_hi_hz,
        sample: cell.sample,
        unit: mesh.unit,
        source: mesh.source,
        normalized_v: cell.v,
        calibrated_rgb: lut.sample(cell.v),
        world_pos,
        screen_xy: (sx, sy),
    }))
}

/// Inspect mesh vertex counts, gap-bridging audit, and estimated memory footprint.
pub fn inspect_terrain_mesh_stats(
    timeline: &SpectrumTimeline,
    config: Terrain3DConfig,
) -> Result<TerrainMeshStats, CoreError> {
    let mesh = TerrainMesh::build(timeline, config)?;
    Ok(mesh.stats())
}

#[inline]
fn terrain_viewport_rect(width: u32, height: u32) -> (i32, i32, i32, i32) {
    let status_h = 38;
    let footer_h = 28;
    let vp_x = 0;
    let vp_y = status_h;
    let vp_w = width as i32;
    let vp_h =
        ((height as i32) - status_h - footer_h).clamp(32, (height as i32 - status_h).max(32));
    (vp_x, vp_y, vp_w, vp_h)
}

#[inline]
fn edge_fn(ax: f32, ay: f32, bx: f32, by: f32, px: f32, py: f32) -> f32 {
    (px - ax) * (by - ay) - (py - ay) * (bx - ax)
}

#[inline]
fn hit_projected_tri(
    s0: (f32, f32, f32),
    s1: (f32, f32, f32),
    s2: (f32, f32, f32),
    px: f32,
    py: f32,
) -> Option<(f32, [f32; 3])> {
    let area = edge_fn(s0.0, s0.1, s1.0, s1.1, s2.0, s2.1);
    if !area.is_finite() || area.abs() < 0.05 {
        return None;
    }
    let inv_area = 1.0 / area;
    let w0 = edge_fn(s1.0, s1.1, s2.0, s2.1, px, py) * inv_area;
    let w1 = edge_fn(s2.0, s2.1, s0.0, s0.1, px, py) * inv_area;
    let w2 = 1.0 - w0 - w1;
    if w0 >= -1e-4 && w1 >= -1e-4 && w2 >= -1e-4 {
        let iz0 = 1.0 / s0.2.max(0.05);
        let iz1 = 1.0 / s1.2.max(0.05);
        let iz2 = 1.0 / s2.2.max(0.05);
        let inv_z = iz0 + w1 * (iz1 - iz0) + w2 * (iz2 - iz0);
        Some((inv_z, [w0, w1, w2]))
    } else {
        None
    }
}

#[inline]
fn gap_between(gaps: &[AcquisitionGap], t_a: u64, t_b: u64) -> bool {
    let lo = t_a.min(t_b);
    let hi = t_a.max(t_b);
    gaps.iter()
        .any(|g| g.start().as_ns() < hi && g.end().as_ns() > lo)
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
    use super::{
        Terrain3DConfig, TerrainPick, TerrainViewMode, inspect_terrain_mesh_stats,
        inspect_terrain_pixel, project_terrain_sample, render_terrain_3d, render_terrain_3d_with,
    };
    use crate::fixture::generate_canonical_v1;
    use crate::palette::{PaletteKind, Rgb8};
    use crate::provenance::SourceKind;
    use crate::render::FrameBuffer;
    use crate::sha256::sha256_hex;
    use crate::spectrum::{AcquisitionGap, BinSample, GapReason, SpectrumTimeline, SweepRow};
    use crate::summary::WindowSummary;
    use crate::units::{
        CalibrationState, FrequencyRange, Hz, MonotonicNs, PowerUnit, TimestampPair,
        TimestampProvenance,
    };

    fn pixel_at(fb: &FrameBuffer, x: f32, y: f32) -> Rgb8 {
        let ix = (x.floor() as i32).clamp(0, fb.width as i32 - 1) as usize;
        let iy = (y.floor() as i32).clamp(0, fb.height as i32 - 1) as usize;
        let off = (iy * fb.width as usize + ix) * 3;
        Rgb8::new(fb.rgb[off], fb.rgb[off + 1], fb.rgb[off + 2])
    }

    fn rgb_l1(a: Rgb8, b: Rgb8) -> u32 {
        u32::from(a.r.abs_diff(b.r)) + u32::from(a.g.abs_diff(b.g)) + u32::from(a.b.abs_diff(b.b))
    }

    /// Build a deterministic verification fixture (`2400..2488 MHz`, 704 x 125 kHz bins = 4 bins/col):
    /// - Two mirror-orientation equal-power slopes (ascending 2402..2418 MHz, descending 2418..2434 MHz)
    /// - One-sweep burst at t = 2150 ms, 2440 MHz (-44 dBFS)
    /// - Strong steady peak at 2448 MHz (-42 dBFS) and weak steady peak at 2456 MHz (-82 dBFS)
    /// - Frequency hop 2466 -> 2478 MHz at t = 4000 ms (-54 dBFS)
    /// - Explicit acquisition gap at 5200..6200 ms followed by quiet floor
    fn build_calibration_fixture() -> SpectrumTimeline {
        let cal = CalibrationState::Uncalibrated;
        let range = FrequencyRange::try_new(Hz::from_mhz(2_400), Hz::from_mhz(2_488)).unwrap();
        let n_bins = 704usize;
        let step_hz = 125_000u64;
        let mut tl = SpectrumTimeline::new(SourceKind::Synthetic, cal.clone());

        for idx in 0..160u64 {
            let ms = idx * 50; // 0..7950 ms
            if ms == 5_200 {
                tl.push_gap(
                    AcquisitionGap::try_new(
                        MonotonicNs::from_ms(5_200),
                        MonotonicNs::from_ms(6_200),
                        GapReason::IntentionalFixture,
                    )
                    .unwrap(),
                );
            }
            if (5_200..6_200).contains(&ms) {
                continue;
            }
            let mut bins = vec![BinSample::Value(-92.0); n_bins];
            for (b, slot) in bins.iter_mut().enumerate() {
                let mhz = 2_400.0 + ((b as f64) + 0.5) * (step_hz as f64) / 1_000_000.0;
                let mut db = -92.0_f32;
                // Bit-symmetric mirror slopes during 0..4000 ms (128 bins = 32 mesh cols each):
                // Slope A ascends -84..-66 dBFS across bins 16..144; Slope B descends across bins 144..272.
                if ms <= 4_000 {
                    if (16..144).contains(&b) {
                        let u = ((b - 16) as f32) / 127.0;
                        db = db.max(-84.0 + 18.0 * u);
                    } else if (144..272).contains(&b) {
                        let u = ((271 - b) as f32) / 127.0;
                        db = db.max(-84.0 + 18.0 * u);
                    }
                }
                // One-sweep burst strictly at t = 2150 ms
                if ms == 2_150 && (mhz - 2_440.0).abs() <= 0.4 {
                    db = db.max(-44.0);
                }
                // Strong peak (-42 dBFS) and weak peak (-82 dBFS, +10 dB above floor)
                if ms < 5_200 && (mhz - 2_448.0).abs() <= 0.5 {
                    db = db.max(-42.0);
                }
                if ms < 5_200 && (mhz - 2_456.0).abs() <= 0.5 {
                    db = db.max(-82.0);
                }
                // Hop 2466 -> 2478 MHz at t = 4000 ms
                if (ms < 4_000 && (mhz - 2_466.0).abs() <= 0.5)
                    || ((4_000..5_200).contains(&ms) && (mhz - 2_478.0).abs() <= 0.5)
                {
                    db = db.max(-54.0);
                }
                *slot = BinSample::Value(db);
            }
            let row = SweepRow::try_new(
                TimestampPair {
                    monotonic: MonotonicNs::from_ms(ms),
                    wall_utc: None,
                    provenance: TimestampProvenance::SyntheticDeterministic,
                },
                range,
                Hz::from_hz(step_hz),
                &cal,
                None,
                bins,
            )
            .unwrap();
            tl.push_sweep(row).unwrap();
        }
        tl
    }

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

        let cal = render_terrain_3d(
            &tl,
            Terrain3DConfig {
                view_mode: TerrainViewMode::Calibrated,
                ..cfg
            },
        )
        .unwrap()
        .to_png_bytes();
        let cal2 = render_terrain_3d(
            &tl,
            Terrain3DConfig {
                view_mode: TerrainViewMode::Calibrated,
                ..cfg
            },
        )
        .unwrap()
        .to_png_bytes();
        assert_eq!(sha256_hex(&cal), sha256_hex(&cal2));
        assert_ne!(sha256_hex(&p1), sha256_hex(&cal));
    }

    #[test]
    fn labels_wait_for_their_moment() {
        // The fixture hops at 7.5 s and has its gap near 10 s.
        let (_, tl) = generate_canonical_v1().unwrap();
        let full = WindowSummary::from_timeline(&tl);
        let mut quiet = full.clone();
        quiet.hops.clear();
        quiet.gaps.clear();
        for view_mode in [TerrainViewMode::Studio, TerrainViewMode::Calibrated] {
            let same = |ms| {
                let cfg = Terrain3DConfig {
                    width: 640,
                    height: 400,
                    freeze_at_ms: Some(ms),
                    view_mode,
                    ..Terrain3DConfig::default()
                };
                let draw = |s| render_terrain_3d_with(&tl, s, cfg).unwrap().to_png_bytes();
                draw(&full) == draw(&quiet)
            };
            assert!(same(5_000));
            assert!(!same(8_000));
        }
    }

    #[test]
    fn calibrated_equal_power_slopes_match_lut_across_orientations_and_cameras() {
        let tl = build_calibration_fixture();
        // Mirror columns: Slope A bin 91 (2411.4375 MHz) and Slope B bin 196 (2424.5625 MHz)
        // both carry exact power -73.37 dBFS (v = 0.411, away from 0.25 and 0.50 contours).
        let mut base_cfg = Terrain3DConfig {
            width: 1440,
            height: 860,
            show_callouts: false,
            show_contours: true,
            ..Terrain3DConfig::default()
        };
        base_cfg.camera.pitch_deg = 34.0;

        for yaw_deg in [-25.0_f32, 25.0_f32] {
            let mut cal_cfg = base_cfg;
            cal_cfg.view_mode = TerrainViewMode::Calibrated;
            cal_cfg.camera.yaw_deg = yaw_deg;

            let mut studio_cfg = cal_cfg;
            studio_cfg.view_mode = TerrainViewMode::Studio;

            let fb_cal = render_terrain_3d(&tl, cal_cfg).unwrap();
            let fb_studio = render_terrain_3d(&tl, studio_cfg).unwrap();

            let pick_a = project_terrain_sample(&tl, cal_cfg, 2_000, 2_411_437_500)
                .unwrap()
                .unwrap();
            let pick_b = project_terrain_sample(&tl, cal_cfg, 2_000, 2_424_562_500)
                .unwrap()
                .unwrap();

            let (
                TerrainPick::Sample {
                    calibrated_rgb: lut_a,
                    screen_xy: xy_a,
                    sample: s_a,
                    ..
                },
                TerrainPick::Sample {
                    calibrated_rgb: lut_b,
                    screen_xy: xy_b,
                    sample: s_b,
                    ..
                },
            ) = (pick_a, pick_b)
            else {
                panic!("expected sample picks on slopes");
            };

            // Both slopes have bit-identical underlying RF power.
            assert_eq!(s_a, s_b);
            assert_eq!(lut_a, lut_b);

            // Calibrated pixels on both slopes match the exact LUT color regardless of orientation or camera.
            let cal_a = pixel_at(&fb_cal, xy_a.0, xy_a.1);
            let cal_b = pixel_at(&fb_cal, xy_b.0, xy_b.1);
            assert!(
                rgb_l1(cal_a, lut_a) <= 4,
                "calibrated slope A drifted from LUT at yaw={yaw_deg}: {cal_a:?} vs {lut_a:?}"
            );
            assert!(
                rgb_l1(cal_b, lut_b) <= 4,
                "calibrated slope B drifted from LUT at yaw={yaw_deg}: {cal_b:?} vs {lut_b:?}"
            );
            assert!(
                rgb_l1(cal_a, cal_b) <= 4,
                "calibrated equal-power slopes disagreed at yaw={yaw_deg}: {cal_a:?} vs {cal_b:?}"
            );

            // Studio lighting visibly separates opposite-facing slopes of identical power.
            let st_a = pixel_at(&fb_studio, xy_a.0, xy_a.1);
            let st_b = pixel_at(&fb_studio, xy_b.0, xy_b.1);
            assert!(
                rgb_l1(st_a, st_b) > 12,
                "expected Studio lighting to shift opposite slopes at yaw={yaw_deg}: {st_a:?} vs {st_b:?}"
            );
        }
    }

    #[test]
    fn one_sweep_burst_weak_peak_gap_reconciliation_and_zero_gap_bridging() {
        let tl = build_calibration_fixture();
        let cfg = Terrain3DConfig {
            width: 1440,
            height: 860,
            view_mode: TerrainViewMode::Calibrated,
            show_callouts: false,
            ..Terrain3DConfig::default()
        };

        // Zero triangles may bridge explicit acquisition gaps.
        let stats = inspect_terrain_mesh_stats(&tl, cfg).unwrap();
        assert!(stats.triangles_emitted > 0);
        assert!(stats.gap_rows > 0);
        assert_eq!(stats.triangles_bridging_gaps, 0);

        // One-sweep burst at t = 2150 ms, 2440 MHz (-44 dBFS) must survive mesh reduction.
        let burst = project_terrain_sample(&tl, cfg, 2_150, 2_440_000_000)
            .unwrap()
            .unwrap();
        let TerrainPick::Sample {
            timestamp_ms,
            sample,
            unit,
            source,
            screen_xy,
            ..
        } = burst
        else {
            panic!("expected sample pick on one-sweep burst");
        };
        assert_eq!(timestamp_ms, 2_150);
        assert!((sample.as_finite_db().unwrap() - (-44.0)).abs() < 0.2);
        assert_eq!(unit, PowerUnit::UncalibratedDbfsRel);
        assert_eq!(source, SourceKind::Synthetic);

        // Click reconciliation at the projected burst pixel recovers the retained bin (not shaded RGB).
        let hit_cal = inspect_terrain_pixel(&tl, cfg, screen_xy.0, screen_xy.1)
            .unwrap()
            .unwrap();
        let hit_studio = inspect_terrain_pixel(
            &tl,
            Terrain3DConfig {
                view_mode: TerrainViewMode::Studio,
                ..cfg
            },
            screen_xy.0,
            screen_xy.1,
        )
        .unwrap()
        .unwrap();
        assert_eq!(hit_cal, hit_studio);
        assert!(hit_cal.format_readout().contains("dBFS (uncal)"));
        assert!(!hit_cal.format_readout().contains("dBm"));

        // Weak peak (-82 dBFS) must remain locatable and distinct from the -92 dBFS floor.
        let weak = project_terrain_sample(&tl, cfg, 2_000, 2_456_000_000)
            .unwrap()
            .unwrap();
        if let TerrainPick::Sample { sample, .. } = weak {
            assert!((sample.as_finite_db().unwrap() - (-82.0)).abs() < 0.2);
        } else {
            panic!("expected sample on weak peak");
        }

        // Compact 320x240 and full 1440x860 both render cleanly in Color and Mono.
        for (w, h) in [(320, 240), (1440, 860)] {
            for palette in [PaletteKind::RadioLight, PaletteKind::Mono] {
                let fb = render_terrain_3d(
                    &tl,
                    Terrain3DConfig {
                        width: w,
                        height: h,
                        palette,
                        view_mode: TerrainViewMode::Calibrated,
                        ..Terrain3DConfig::default()
                    },
                )
                .unwrap();
                assert_eq!((fb.width, fb.height), (w, h));
            }
        }
    }
}
