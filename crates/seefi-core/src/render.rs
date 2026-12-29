//! Zero-dependency CPU instrument rasterizer, RFC 1951 fixed-Huffman PNG encoder, SVG exporter,
//! and terminal preview renderer.
//!
//! Renders the exact signature SeeFi screen specified in `docs/visual-direction.md`,
//! `docs/foundations/05`, and `docs/foundations/08`:
//! - Top compact status strip (`SYNTHETIC`/`REPLAY`/`LIVE`, live/frozen state, units, detector, scale, gaps),
//! - Pixel-aligned 1D M4 `[min, max]` frequency trace directly above,
//! - Edge-to-edge time-faithful waterfall (newest at top, oldest falling away, explicit matte
//!   45-degree hatched labeled gap bands — never zero-filled or row-stitched),
//! - Narrow value-tied vertical colorbar legend on the right margin,
//! - Shared vertical hairline crosshair cursor + compact tabular readout pill.
//!
//! Because this rasterizer lives in zero-dep `seefi-core`, Wave 3's `seefi-ui` (`winit` +
//! `softbuffer`) can blit the exact same pixel buffer for bit-exact headless/live parity.

use std::fmt::Write as _;
use std::time::Instant;

use crate::csi::MotionVerdict;
use crate::error::CoreError;
use crate::flash_margin::{
    FlashMarginSummary, draw_flash_margin_overlay, summarize_flash_margin_with_bounds,
};
use crate::font::{dist_sq_point_to_segment, draw_text_aa, measure_text};
use crate::palette::{PaletteKind, PaletteLut, Rgb8, nearest_u8, tokens};
use crate::provenance::{DetectorMode, SourceKind};
use crate::spectrum::{BinSample, SpectrumTimeline, SweepRow, TimelineEntry};
use crate::summary::WindowSummary;
use crate::units::{FrequencyRange, Hz};

/// Display dynamic-range bounds in the timeline's declared power unit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScaleBounds {
    /// Bottom of the sequential luminance ramp (`v = 0.0`).
    pub min_db: f32,
    /// Top of the sequential luminance ramp (`v = 1.0`).
    pub max_db: f32,
    /// Whether the bounds are locked for A/B inspection.
    pub locked: bool,
}

impl Default for ScaleBounds {
    fn default() -> Self {
        // Default 60 dB dynamic-range span per `docs/foundations/05` §1.4 weak-signal JND proof:
        // noise floor near -92 dB sits ~6 dB above -98 dB (v ~ 0.10), preserving +3..+5 dB weak tracks.
        Self {
            min_db: -98.0,
            max_db: -38.0,
            locked: true,
        }
    }
}

impl ScaleBounds {
    /// Bounds that show the noise floor and the strongest signal of these sweeps. Unchanged when
    /// they hold too few levels to tell. The result is not locked.
    #[must_use]
    pub fn fitted_to(self, sweeps: &[&SweepRow]) -> Self {
        let mut vals = Vec::new();
        let step_row = (sweeps.len() / 24).max(1);
        for row in sweeps.iter().step_by(step_row) {
            let bins = row.bins();
            let step_b = (bins.len() / 128).max(1);
            vals.extend(bins.iter().step_by(step_b).filter_map(|b| b.as_finite_db()));
        }
        vals.sort_by(f32::total_cmp);
        let (Some(peak), true) = (vals.last(), vals.len() >= 8) else {
            return self;
        };
        let min_db = ((vals[vals.len() / 4] - 10.0) / 5.0).floor() * 5.0;
        let max_db = (((peak + 6.0) / 5.0).ceil() * 5.0).max(min_db + 35.0);
        Self {
            min_db,
            max_db,
            locked: false,
        }
    }
}

/// Optional separate text-only Track 2 CSI status strip (`None` by default on Track 1).
///
/// Enforces `docs/visual-direction.md`: never overlays silhouettes, outlines, or room maps
/// onto the spectrum; displays only plain-word tri-state verdicts and qualification state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CsiStripStatus {
    /// Provenance of the separate CSI input (`Synthetic`, `Replay`, or `Live`).
    pub source: SourceKind,
    /// True only if the physical room link passed Gate G5 spillover & multi-day qualification.
    pub qualified: bool,
    /// Exhaustive tri-state motion verdict.
    pub verdict: MotionVerdict,
}

/// Complete rendering configuration for one deterministic instrument snapshot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderConfig {
    /// Output width in physical pixels (minimum `320`).
    pub width: u32,
    /// Output height in physical pixels (minimum `240`).
    pub height: u32,
    /// Active colormap (`RadioLight` or luminance-matched `Mono`).
    pub palette: PaletteKind,
    /// Active horizontal bin-to-pixel detector (`PositivePeak` or `LinearRms`).
    pub detector: DetectorMode,
    /// Visible dB scale range.
    pub scale: ScaleBounds,
    /// Optional active playback horizon in ms (caps window WITHOUT marking `FROZEN`).
    pub playhead_ms: Option<u64>,
    /// Optional freeze timestamp in ms (pins the displayed window and marks `FROZEN`).
    pub freeze_at_ms: Option<u64>,
    /// Optional crosshair cursor frequency in Hz.
    pub cursor_freq_hz: Option<u64>,
    /// Optional zoomed frequency sub-range `[low, high)`. When `None`, renders full sweep span.
    pub freq_view: Option<FrequencyRange>,
    /// When `true`, renders the compact keyboard-controls help overlay (hidden by default).
    pub show_help_overlay: bool,
    /// Optional separate text-only Track 2 CSI strip (`None` for pure Track 1 spectrum).
    pub csi_strip: Option<CsiStripStatus>,
    /// Optional finite threshold (in the timeline's declared power unit) enabling the opt-in
    /// peak-preserving right-margin flash ticks and exact cell-inspection summary (#47).
    /// `None` by default so ordinary rendering stays byte-for-byte unchanged.
    pub flash_margin_threshold_db: Option<f32>,
}

impl Default for RenderConfig {
    fn default() -> Self {
        Self {
            width: 1440,
            height: 860,
            palette: PaletteKind::RadioLight,
            detector: DetectorMode::PositivePeak,
            scale: ScaleBounds::default(),
            playhead_ms: None,
            freeze_at_ms: None,
            cursor_freq_hz: None,
            freq_view: None,
            show_help_overlay: false,
            csi_strip: None,
            flash_margin_threshold_db: None,
        }
    }
}

/// Measured redraw latency distribution for Gate G2 performance qualification.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderLatencyStats {
    /// Viewport width in pixels.
    pub width: u32,
    /// Viewport height in pixels.
    pub height: u32,
    /// Number of sustained frames measured.
    pub frames: usize,
    /// Time to First Meaningful Frame (cold first render) in milliseconds.
    pub ttfmf_ms: f64,
    /// Median (`p50`) redraw latency in milliseconds.
    pub p50_ms: f64,
    /// 95th-percentile (`p95`) redraw latency in milliseconds.
    pub p95_ms: f64,
    /// 99th-percentile (`p99`) redraw latency in milliseconds.
    pub p99_ms: f64,
    /// 99.9th-percentile (`p99.9`) redraw latency in milliseconds.
    pub p999_ms: f64,
    /// Worst-case (`max`) redraw latency in milliseconds.
    pub max_ms: f64,
}

/// Rendered RGB24 framebuffer with explicit layout geometry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameBuffer {
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// Tightly packed row-major RGB bytes (`width * height * 3`).
    pub rgb: Vec<u8>,
}

impl FrameBuffer {
    pub(crate) fn new(width: u32, height: u32, fill: Rgb8) -> Self {
        let w = width as usize;
        let h = height as usize;
        let mut row = Vec::with_capacity(w * 3);
        for _ in 0..w {
            row.push(fill.r);
            row.push(fill.g);
            row.push(fill.b);
        }
        let mut rgb = vec![0u8; w.saturating_mul(h).saturating_mul(3)];
        for chunk in rgb.chunks_exact_mut(w * 3) {
            chunk.copy_from_slice(&row);
        }
        Self { width, height, rgb }
    }

    pub(crate) fn set_px(&mut self, x: i32, y: i32, c: Rgb8) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return;
        }
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 3;
        if idx + 2 < self.rgb.len() {
            self.rgb[idx] = c.r;
            self.rgb[idx + 1] = c.g;
            self.rgb[idx + 2] = c.b;
        }
    }

    #[inline]
    pub(crate) fn blend_px(&mut self, x: i32, y: i32, c: Rgb8, alpha: f32) {
        if alpha <= 0.003 || x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return;
        }
        let a = alpha.min(1.0);
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 3;
        if idx + 2 < self.rgb.len() {
            let inv = 1.0 - a;
            self.rgb[idx] = nearest_u8(f32::from(self.rgb[idx]) * inv + f32::from(c.r) * a);
            self.rgb[idx + 1] = nearest_u8(f32::from(self.rgb[idx + 1]) * inv + f32::from(c.g) * a);
            self.rgb[idx + 2] = nearest_u8(f32::from(self.rgb[idx + 2]) * inv + f32::from(c.b) * a);
        }
    }

    pub(crate) fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: Rgb8) {
        if w <= 0 || h <= 0 {
            return;
        }
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.width as i32);
        let y1 = (y + h).min(self.height as i32);
        for py in y0..y1 {
            for px in x0..x1 {
                self.set_px(px, py, c);
            }
        }
    }

    pub(crate) fn fill_rect_alpha(&mut self, x: i32, y: i32, w: i32, h: i32, c: Rgb8, alpha: f32) {
        if w <= 0 || h <= 0 || alpha <= 0.003 {
            return;
        }
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.width as i32);
        let y1 = (y + h).min(self.height as i32);
        for py in y0..y1 {
            for px in x0..x1 {
                self.blend_px(px, py, c, alpha);
            }
        }
    }

    /// Anti-aliased SDF rounded rectangle with optional translucent fill and 1px hairline border.
    #[allow(clippy::too_many_arguments)]
    /// Draw a solid rounded rectangle with optional 1px anti-aliased border and alpha blend.
    pub fn fill_rounded_rect_aa(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        radius: f32,
        fill: Rgb8,
        fill_alpha: f32,
        border: Option<(Rgb8, f32)>,
    ) {
        if w <= 1 || h <= 1 {
            return;
        }
        let r = radius.min((w as f32) * 0.5).min((h as f32) * 0.5);
        let cx = (x as f32) + (w as f32) * 0.5;
        let cy = (y as f32) + (h as f32) * 0.5;
        let half_w = (w as f32) * 0.5 - r;
        let half_h = (h as f32) * 0.5 - r;

        let x0 = (x - 1).max(0);
        let y0 = (y - 1).max(0);
        let x1 = (x + w + 1).min(self.width as i32);
        let y1 = (y + h + 1).min(self.height as i32);

        for py in y0..y1 {
            let dy = ((py as f32) + 0.5 - cy).abs() - half_h;
            for px in x0..x1 {
                let dx = ((px as f32) + 0.5 - cx).abs() - half_w;
                // Fast interior path: well inside the rounded box -> full fill, zero border
                if dx < -1.5 && dy < -1.5 {
                    if fill_alpha > 0.004 {
                        self.blend_px(px, py, fill, fill_alpha);
                    }
                    continue;
                }
                let outside = if dx > 0.0 || dy > 0.0 {
                    dx.max(0.0).hypot(dy.max(0.0))
                } else {
                    0.0
                };
                let inside = dx.max(dy).min(0.0);
                let sdf = outside + inside - r;

                let fill_cov = (0.5 - sdf).clamp(0.0, 1.0);
                if fill_cov > 0.004 && fill_alpha > 0.004 {
                    self.blend_px(px, py, fill, fill_cov * fill_alpha);
                }
                if let Some((bc, ba)) = border {
                    let ring_cov = (1.0 - (sdf + 0.5).abs()).clamp(0.0, 1.0);
                    if ring_cov > 0.004 && ba > 0.004 {
                        self.blend_px(px, py, bc, ring_cov * ba);
                    }
                }
            }
        }
    }

    /// Anti-aliased SDF capsule line segment for crisp scientific curves and hairlines.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_line_aa(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        thickness: f32,
        c: Rgb8,
        alpha: f32,
    ) {
        let half = (thickness * 0.5).max(0.35);
        let aa = 0.70_f32;
        let max_d = half + aa;
        let max_d_sq = max_d * max_d;
        let inv_2aa = 1.0 / (2.0 * aa);
        let pad = (max_d + 1.0).ceil() as i32;
        let min_x = (x0.min(x1).floor() as i32 - pad).max(0);
        let max_x = (x0.max(x1).ceil() as i32 + pad).min(self.width as i32 - 1);
        let min_y = (y0.min(y1).floor() as i32 - pad).max(0);
        let max_y = (y0.max(y1).ceil() as i32 + pad).min(self.height as i32 - 1);

        for py in min_y..=max_y {
            let pfy = (py as f32) + 0.5;
            for px in min_x..=max_x {
                let pfx = (px as f32) + 0.5;
                let d_sq = dist_sq_point_to_segment(pfx, pfy, x0, y0, x1, y1);
                if d_sq < max_d_sq {
                    let cov = ((max_d - d_sq.sqrt()) * inv_2aa).clamp(0.0, 1.0);
                    let a = cov * alpha;
                    if a > 0.004 {
                        self.blend_px(px, py, c, a);
                    }
                }
            }
        }
    }

    /// Anti-aliased SDF circle ring (for cursor target reticle on the 1D spectrum trace).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_circle_ring_aa(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        thickness: f32,
        c: Rgb8,
        alpha: f32,
    ) {
        let half = (thickness * 0.5).max(0.4);
        let aa = 0.65_f32;
        let pad = (radius + half + aa + 1.0).ceil() as i32;
        let x0 = (cx.floor() as i32 - pad).max(0);
        let x1 = (cx.ceil() as i32 + pad).min(self.width as i32 - 1);
        let y0 = (cy.floor() as i32 - pad).max(0);
        let y1 = (cy.ceil() as i32 + pad).min(self.height as i32 - 1);

        for py in y0..=y1 {
            let dy = (py as f32) + 0.5 - cy;
            for px in x0..=x1 {
                let dx = (px as f32) + 0.5 - cx;
                let d = (dx.hypot(dy) - radius).abs();
                let cov = ((half + aa - d) / (2.0 * aa)).clamp(0.0, 1.0);
                if cov > 0.004 {
                    self.blend_px(px, py, c, cov * alpha);
                }
            }
        }
    }

    /// Anti-aliased SDF filled disc.
    pub(crate) fn fill_circle_aa(&mut self, cx: f32, cy: f32, radius: f32, c: Rgb8, alpha: f32) {
        let aa = 0.65_f32;
        let pad = (radius + aa + 1.0).ceil() as i32;
        let x0 = (cx.floor() as i32 - pad).max(0);
        let x1 = (cx.ceil() as i32 + pad).min(self.width as i32 - 1);
        let y0 = (cy.floor() as i32 - pad).max(0);
        let y1 = (cy.ceil() as i32 + pad).min(self.height as i32 - 1);

        for py in y0..=y1 {
            let dy = (py as f32) + 0.5 - cy;
            for px in x0..=x1 {
                let dx = (px as f32) + 0.5 - cx;
                let d = dx.hypot(dy);
                let cov = ((radius + aa - d) / (2.0 * aa)).clamp(0.0, 1.0);
                if cov > 0.004 {
                    self.blend_px(px, py, c, cov * alpha);
                }
            }
        }
    }

    pub(crate) fn hline(&mut self, x0: i32, x1: i32, y: i32, c: Rgb8) {
        let a = x0.min(x1);
        let b = x0.max(x1);
        for x in a..=b {
            self.set_px(x, y, c);
        }
    }

    pub(crate) fn hline_alpha(&mut self, x0: i32, x1: i32, y: i32, c: Rgb8, alpha: f32) {
        let a = x0.min(x1);
        let b = x0.max(x1);
        for x in a..=b {
            self.blend_px(x, y, c, alpha);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn hline_dashed_alpha(
        &mut self,
        x0: i32,
        x1: i32,
        y: i32,
        dash: i32,
        gap: i32,
        c: Rgb8,
        alpha: f32,
    ) {
        let a = x0.min(x1);
        let b = x0.max(x1);
        let period = (dash + gap).max(2);
        for x in a..=b {
            if ((x - a) % period) < dash {
                self.blend_px(x, y, c, alpha);
            }
        }
    }

    pub(crate) fn vline(&mut self, x: i32, y0: i32, y1: i32, c: Rgb8) {
        let a = y0.min(y1);
        let b = y0.max(y1);
        for y in a..=b {
            self.set_px(x, y, c);
        }
    }

    pub(crate) fn vline_alpha(&mut self, x: i32, y0: i32, y1: i32, c: Rgb8, alpha: f32) {
        let a = y0.min(y1);
        let b = y0.max(y1);
        for y in a..=b {
            self.blend_px(x, y, c, alpha);
        }
    }

    pub(crate) fn stroke_rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: Rgb8) {
        if w <= 1 || h <= 1 {
            return;
        }
        self.hline(x, x + w - 1, y, c);
        self.hline(x, x + w - 1, y + h - 1, c);
        self.vline(x, y, y + h - 1, c);
        self.vline(x + w - 1, y, y + h - 1, c);
    }

    #[allow(clippy::too_many_arguments)]
    /// Draw anti-aliased SDF vector text into the framebuffer.
    pub fn draw_text_aa(
        &mut self,
        x: f32,
        y: f32,
        text: &str,
        height_px: f32,
        stroke_px: f32,
        color: Rgb8,
        alpha: f32,
    ) {
        draw_text_aa(
            &mut self.rgb,
            self.width,
            self.height,
            x,
            y,
            text,
            height_px,
            stroke_px,
            color,
            alpha,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_text_right_aa(
        &mut self,
        right_x: f32,
        y: f32,
        text: &str,
        height_px: f32,
        stroke_px: f32,
        color: Rgb8,
        alpha: f32,
    ) {
        let w = measure_text(text, height_px);
        self.draw_text_aa(right_x - w, y, text, height_px, stroke_px, color, alpha);
    }

    /// Encode this framebuffer into a standards-compliant compressed PNG (pure Rust, 0 external crates).
    #[must_use]
    pub fn to_png_bytes(&self) -> Vec<u8> {
        encode_png_rgb24(self.width, self.height, &self.rgb)
    }

    /// Convert tightly packed RGB24 pixels into `0x00RRGGBB` `u32` words for `softbuffer` blitting.
    pub fn write_xrgb_u32(&self, dst: &mut [u32]) {
        let count = dst.len().min(self.rgb.len() / 3);
        for (i, slot) in dst.iter_mut().take(count).enumerate() {
            let base = i * 3;
            let r = u32::from(self.rgb[base]);
            let g = u32::from(self.rgb[base + 1]);
            let b = u32::from(self.rgb[base + 2]);
            *slot = (r << 16) | (g << 8) | b;
        }
    }
}

/// Horizontal plot area geometry `(plot_x, plot_w)` for exact mouse-to-frequency mapping.
#[must_use]
pub fn plot_x_bounds(width: u32) -> (i32, i32) {
    let w = width as i32;
    let pad_left = 68;
    let pad_right = 76;
    let plot_w = (w - pad_left - pad_right).max(64);
    (pad_left, plot_w)
}

/// Top and height of the waterfall in an image `height` pixels high, without a motion strip.
#[must_use]
pub fn waterfall_y_bounds(height: u32) -> (i32, i32) {
    let h = height as i32;
    let y = trace_top() + trace_height(h) + 16;
    (y, (h - y - FOOTER_H).max(16))
}

const STATUS_H: i32 = 38;
const FOOTER_H: i32 = 30;

const fn trace_top() -> i32 {
    STATUS_H + 18
}

fn trace_height(h: i32) -> i32 {
    let least = if h < 320 { 48.0 } else { 108.0 };
    ((h as f32) * 0.24).round().clamp(least, 210.0) as i32
}

/// Measure TTFMF and sustained redraw latency percentiles (`p50`, `p95`, `p99`, `p99.9`, `max`).
pub fn benchmark_render_latency(
    timeline: &SpectrumTimeline,
    config: RenderConfig,
    frames: usize,
) -> Result<RenderLatencyStats, CoreError> {
    let frames = frames.max(1);
    let t0 = Instant::now();
    let _first = render_instrument(timeline, config)?;
    let ttfmf_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let mut samples_ms = Vec::with_capacity(frames);
    let mut xrgb = vec![0u32; (config.width as usize).saturating_mul(config.height as usize)];

    for i in 0..frames {
        let mut frame_cfg = config;
        // Simulate sustained replay horizon advancement across the timeline.
        if frame_cfg.freeze_at_ms.is_none() {
            let t_ms = 2_000 + ((i as u64 * 100) % 14_000);
            frame_cfg.freeze_at_ms = Some(t_ms);
        }
        let start = Instant::now();
        let fb = render_instrument(timeline, frame_cfg)?;
        fb.write_xrgb_u32(&mut xrgb);
        samples_ms.push(start.elapsed().as_secs_f64() * 1000.0);
    }

    samples_ms.sort_by(f64::total_cmp);
    let pct = |p: f64| -> f64 {
        let idx = (((samples_ms.len() - 1) as f64) * p).round() as usize;
        samples_ms
            .get(idx.min(samples_ms.len() - 1))
            .copied()
            .unwrap_or(0.0)
    };

    Ok(RenderLatencyStats {
        width: config.width,
        height: config.height,
        frames,
        ttfmf_ms,
        p50_ms: pct(0.50),
        p95_ms: pct(0.95),
        p99_ms: pct(0.99),
        p999_ms: pct(0.999),
        max_ms: samples_ms.last().copied().unwrap_or(0.0),
    })
}

/// Decimals a MHz axis label needs so ticks `step_hz` apart read differently, at least `min`.
pub(crate) fn mhz_decimals(step_hz: f64, min: usize) -> usize {
    (min..6)
        .find(|&d| step_hz >= 10f64.powi(6 - d as i32))
        .unwrap_or(6)
}

/// Render the signature SeeFi instrument screen from a `SpectrumTimeline`.
pub fn render_instrument(
    timeline: &SpectrumTimeline,
    config: RenderConfig,
) -> Result<FrameBuffer, CoreError> {
    render_instrument_with_flash_margin(timeline, config).map(|(fb, _)| fb)
}

/// Render the signature SeeFi instrument screen and, when `config.flash_margin_threshold_db`
/// is `Some(threshold_db)`, also compute and paint the opt-in peak-preserving right-margin
/// ticks plus return the exact duration-honest `FlashMarginSummary` (#47).
pub fn render_instrument_with_flash_margin(
    timeline: &SpectrumTimeline,
    config: RenderConfig,
) -> Result<(FrameBuffer, Option<FlashMarginSummary>), CoreError> {
    if config.width < 320 || config.height < 240 {
        return Err(CoreError::Render(
            "viewport must be at least 320x240 pixels".to_owned(),
        ));
    }
    if !config.scale.min_db.is_finite()
        || !config.scale.max_db.is_finite()
        || config.scale.max_db <= config.scale.min_db
    {
        return Err(CoreError::Render("invalid scale bounds".to_owned()));
    }

    let lut = PaletteLut::cached(config.palette);
    let mut fb = FrameBuffer::new(config.width, config.height, tokens::CHASSIS);
    let w = config.width as i32;
    let h = config.height as i32;

    // Studio-metrology layout geometry: balanced 1D optical cavity + deep 2D waterfall + calibrated right colorbar.
    let status_h = STATUS_H;
    let (plot_x, plot_w) = plot_x_bounds(config.width);
    let trace_y = trace_top();
    let footer_h = FOOTER_H;
    let csi_strip_h = if config.csi_strip.is_some() { 26 } else { 0 };
    let trace_h = trace_height(h);
    let divider_y = trace_y + trace_h + 12;
    let wf_y = divider_y + 4;
    let avail_wf = (h - wf_y - footer_h - csi_strip_h).max(16);
    let wf_h = avail_wf.min((h - wf_y).max(16));
    let cbar_x = plot_x + plot_w + 14;
    let cbar_w = 14;

    // Filter sweeps/gaps up to active horizon (`freeze_at_ms` takes precedence over `playhead_ms`).
    let horizon_ms = config.freeze_at_ms.or(config.playhead_ms);
    let mut sweeps: Vec<&SweepRow> = Vec::new();
    let mut gaps = Vec::new();
    let mut min_t_ns: Option<u64> = None;
    let mut max_t_ns: u64 = 0;

    for entry in timeline.entries() {
        match entry {
            TimelineEntry::Sweep(row) => {
                let t_ns = row.timestamp().monotonic.as_ns();
                if let Some(h_ms) = horizon_ms
                    && t_ns > h_ms.saturating_mul(1_000_000)
                {
                    continue;
                }
                min_t_ns = Some(min_t_ns.map_or(t_ns, |m| m.min(t_ns)));
                max_t_ns = max_t_ns.max(t_ns);
                sweeps.push(row);
            }
            TimelineEntry::Gap(gap) => {
                let mut g_end = gap.end().as_ns();
                if let Some(h_ms) = horizon_ms {
                    let h_ns = h_ms.saturating_mul(1_000_000);
                    if gap.start().as_ns() >= h_ns {
                        continue;
                    }
                    g_end = g_end.min(h_ns);
                }
                min_t_ns =
                    Some(min_t_ns.map_or(gap.start().as_ns(), |m| m.min(gap.start().as_ns())));
                max_t_ns = max_t_ns.max(g_end);
                gaps.push(*gap);
            }
        }
    }

    let mut config = config;
    if !config.scale.locked && !sweeps.is_empty() {
        config.scale = config.scale.fitted_to(&sweeps);
    }

    let t_start_ns = min_t_ns.unwrap_or(0);
    let t_end_ns = horizon_ms
        .map_or(max_t_ns, |ms| max_t_ns.max(ms.saturating_mul(1_000_000)))
        .max(t_start_ns.saturating_add(1_000_000));
    let t_span_ns = (t_end_ns - t_start_ns).max(1);

    // Palette-matched surface & instrumentation tokens (strictly achromatic in Mono mode).
    let (
        floor_color,
        bezel_color,
        gap_bg,
        gap_hatch,
        gap_rule,
        grid_color,
        accent,
        env_color,
        max_hold_color,
        prov_fill,
        prov_border,
        frozen_fill,
    ) = match config.palette {
        PaletteKind::RadioLight => (
            tokens::PLOT_FLOOR,
            Rgb8::new(0x28, 0x31, 0x3E),
            Rgb8::new(0x20, 0x24, 0x2B),
            Rgb8::new(0x34, 0x3B, 0x47),
            Rgb8::new(0x4A, 0x54, 0x64),
            Rgb8::new(0x23, 0x30, 0x42),
            tokens::AMBER_ACCENT,
            tokens::TRACE_ENVELOPE,
            Rgb8::new(0x7C, 0xB8, 0xCE),
            Rgb8::new(0x18, 0x28, 0x36),
            Rgb8::new(0x36, 0x57, 0x70),
            Rgb8::new(0x30, 0x24, 0x12),
        ),
        PaletteKind::Mono => (
            Rgb8::new(0x09, 0x09, 0x09),
            Rgb8::new(0x32, 0x32, 0x32),
            Rgb8::new(0x22, 0x22, 0x22),
            Rgb8::new(0x38, 0x38, 0x38),
            Rgb8::new(0x52, 0x52, 0x52),
            Rgb8::new(0x28, 0x28, 0x28),
            tokens::TEXT_PRIMARY,
            tokens::TRACE_ENVELOPE_MONO,
            Rgb8::new(0xA6, 0xA6, 0xA6),
            Rgb8::new(0x24, 0x24, 0x24),
            Rgb8::new(0x50, 0x50, 0x50),
            Rgb8::new(0x2E, 0x2E, 0x2E),
        ),
    };

    // Resolve active zoomed frequency window (or full sweep range).
    let active_range = sweeps.first().map(|first| {
        let full = first.range();
        match config.freq_view {
            Some(view) => {
                let lo = view.low().as_hz().max(full.low().as_hz());
                let hi = view.high().as_hz().min(full.high().as_hz());
                if lo < hi {
                    FrequencyRange::try_new(Hz::from_hz(lo), Hz::from_hz(hi)).unwrap_or(full)
                } else {
                    full
                }
            }
            None => full,
        }
    });

    let bin_window = |row: &SweepRow| -> (usize, usize) {
        let total = row.bins().len();
        let Some(view) = active_range else {
            return (0, total);
        };
        let full = row.range();
        let span = full.span().as_hz().max(1);
        let lo_off = view.low().as_hz().saturating_sub(full.low().as_hz());
        let hi_off = view.high().as_hz().saturating_sub(full.low().as_hz());
        let b0 = ((u128::from(lo_off) * (total as u128)) / u128::from(span)) as usize;
        let b1 = ((u128::from(hi_off) * (total as u128)) / u128::from(span)) as usize;
        let start = b0.min(total.saturating_sub(1));
        let end = b1.max(start + 1).min(total);
        (start, end)
    };

    // Fast sampled median noise floor for colorbar caret & subtle reference cue.
    let median_floor_db = estimate_median_floor_db(&sweeps);

    // -------------------------------------------------------------------------
    // 1. TOP ANODIZED CHROME BAR (38 px)
    // -------------------------------------------------------------------------
    for y in 0..status_h {
        let t = (y as f32) / ((status_h - 1).max(1) as f32);
        let r = (28.0 - 7.0 * t).round() as u8;
        let g = (33.0 - 8.0 * t).round() as u8;
        let b = (40.0 - 9.0 * t).round() as u8;
        fb.hline(0, w - 1, y, Rgb8::new(r, g, b));
    }
    fb.hline(0, w - 1, 0, Rgb8::new(0x2A, 0x32, 0x3F)); // subtle 1px top specular bevel
    fb.hline(0, w - 1, status_h - 1, bezel_color);

    let is_frozen = config.freeze_at_ms.is_some();
    let mode_word = if is_frozen {
        "FROZEN"
    } else if timeline.source() == SourceKind::Live {
        "LIVE-RUN"
    } else {
        "REPLAY"
    };
    let bins_per_px = sweeps.first().map_or(1.0, |r| {
        let (s, e) = bin_window(r);
        ((e - s) as f32) / (plot_w as f32)
    });
    let scale_tag = if config.scale.locked { "LOCK" } else { "AUTO" };

    let mut cur_x = 14.0_f32;
    let pill_y = 8;
    let pill_h = 22;

    if w >= 960 {
        fb.draw_text_aa(cur_x, 13.0, "SEEFI", 11.5, 1.5, tokens::TEXT_PRIMARY, 0.96);
        cur_x += measure_text("SEEFI", 11.5) + 10.0;
        fb.vline_alpha(cur_x as i32, 11, 27, tokens::TEXT_MUTED, 0.30);
        cur_x += 11.0;
    }

    // Provenance pill (SYNTHETIC / REPLAY / LIVE)
    let prov_label = timeline.source().badge();
    let prov_tw = measure_text(prov_label, 10.0);
    let prov_pw = (prov_tw + 16.0).round() as i32;
    let (p_fill, p_border, p_text) = if timeline.source() == SourceKind::Live {
        (frozen_fill, accent, accent)
    } else {
        (prov_fill, prov_border, tokens::TEXT_PRIMARY)
    };
    fb.fill_rounded_rect_aa(
        cur_x as i32,
        pill_y,
        prov_pw,
        pill_h,
        4.5,
        p_fill,
        0.95,
        Some((p_border, 0.90)),
    );
    fb.draw_text_aa(cur_x + 8.0, 14.0, prov_label, 10.0, 1.25, p_text, 0.98);
    cur_x += (prov_pw as f32) + 8.0;

    // Mode pill (REPLAY / LIVE-RUN / FROZEN)
    let mode_tw = measure_text(mode_word, 10.0);
    let mode_extra = if is_frozen { 12.0 } else { 0.0 };
    let mode_pw = (mode_tw + 16.0 + mode_extra).round() as i32;
    let (m_fill, m_border, m_text) = if is_frozen {
        (frozen_fill, accent, accent)
    } else {
        (Rgb8::new(0x1C, 0x22, 0x2B), bezel_color, tokens::TEXT_MUTED)
    };
    fb.fill_rounded_rect_aa(
        cur_x as i32,
        pill_y,
        mode_pw,
        pill_h,
        4.5,
        m_fill,
        0.95,
        Some((m_border, 0.90)),
    );
    if is_frozen {
        // Minimal pause bars icon inside FROZEN pill
        let ix = (cur_x as i32) + 8;
        fb.fill_rect(ix, 14, 2, 10, accent);
        fb.fill_rect(ix + 4, 14, 2, 10, accent);
    }
    fb.draw_text_aa(
        cur_x + 8.0 + mode_extra,
        14.0,
        mode_word,
        10.0,
        1.25,
        m_text,
        0.98,
    );
    cur_x += (mode_pw as f32) + 12.0;

    // Inline metrological telemetry (adaptive density for 800px vs 1440px)
    let telemetry = if w >= 1120 {
        format!(
            "{}  ·  {} ({:.2} b/px)  ·  {} {:.0}..{:.0} dB  ·  GAPS {}  ·  {}",
            timeline.calibration().power_unit().display_label(),
            config.detector.as_label(),
            bins_per_px,
            scale_tag,
            config.scale.min_db,
            config.scale.max_db,
            gaps.len(),
            config.palette.as_label(),
        )
    } else {
        format!(
            "{} · {} · {:.0}..{:.0} · GAPS {}",
            timeline.calibration().power_unit().display_label(),
            config.detector.as_label(),
            config.scale.min_db,
            config.scale.max_db,
            gaps.len(),
        )
    };
    let tel_h = if w >= 1120 { 10.5 } else { 9.5 };
    let tel_w = measure_text(&telemetry, tel_h);

    // Right-aligned tactile rounded control pills: [SPACE] FREEZE/RESUME + [?] HELP
    let freeze_btn = if is_frozen {
        "[SPACE] RESUME"
    } else {
        "[SPACE] FREEZE"
    };
    let help_btn = "[?] HELP";
    let btn_h_px = 9.5_f32;
    let help_pw = (measure_text(help_btn, btn_h_px) + 16.0).round() as i32;
    let freeze_pw = (measure_text(freeze_btn, btn_h_px) + 16.0).round() as i32;
    let help_x = w - 12 - help_pw;
    let freeze_x = help_x - 8 - freeze_pw;

    if (cur_x + tel_w + 14.0) < (freeze_x as f32) {
        fb.draw_text_aa(
            cur_x,
            13.8,
            &telemetry,
            tel_h,
            1.15,
            tokens::TEXT_MUTED,
            0.96,
        );
    }

    if freeze_x > (cur_x as i32) + 8 {
        let (f_fill, f_border, f_txt) = if is_frozen {
            (frozen_fill, accent, accent)
        } else {
            (
                Rgb8::new(0x1E, 0x24, 0x2E),
                Rgb8::new(0x36, 0x41, 0x52),
                tokens::TEXT_PRIMARY,
            )
        };
        fb.fill_rounded_rect_aa(
            freeze_x,
            pill_y,
            freeze_pw,
            pill_h,
            4.5,
            f_fill,
            0.95,
            Some((f_border, 0.90)),
        );
        fb.draw_text_aa(
            (freeze_x as f32) + 8.0,
            14.2,
            freeze_btn,
            btn_h_px,
            1.15,
            f_txt,
            0.96,
        );

        let (h_fill, h_border, h_txt) = if config.show_help_overlay {
            (frozen_fill, accent, accent)
        } else {
            (Rgb8::new(0x1B, 0x20, 0x29), bezel_color, tokens::TEXT_MUTED)
        };
        fb.fill_rounded_rect_aa(
            help_x,
            pill_y,
            help_pw,
            pill_h,
            4.5,
            h_fill,
            0.95,
            Some((h_border, 0.90)),
        );
        fb.draw_text_aa(
            (help_x as f32) + 8.0,
            14.2,
            help_btn,
            btn_h_px,
            1.15,
            h_txt,
            0.95,
        );
    }

    // -------------------------------------------------------------------------
    // 2. 1D FREQUENCY SPECTRUM OPTICAL CAVITY
    // -------------------------------------------------------------------------
    fb.fill_rect(plot_x, trace_y, plot_w, trace_h, floor_color);

    // Subtle horizontal dB graticule + exterior left ticks + right-aligned tabular labels
    let major_x_divs: usize = if w >= 1000 { 8 } else { 4 };
    for step in 0..=4 {
        let frac = (step as f32) / 4.0;
        let gy = trace_y + ((1.0 - frac) * ((trace_h - 1) as f32)).round() as i32;
        if step > 0 && step < 4 {
            fb.hline_dashed_alpha(plot_x + 1, plot_x + plot_w - 2, gy, 3, 4, grid_color, 0.80);
        }
        // Crisp 4px exterior tick
        fb.hline(plot_x - 5, plot_x - 1, gy, tokens::TEXT_MUTED);
        let db_val = config.scale.min_db + frac * (config.scale.max_db - config.scale.min_db);
        let lbl = format!("{db_val:.0}");
        fb.draw_text_right_aa(
            (plot_x - 9) as f32,
            (gy as f32 - 5.0).clamp(trace_y as f32, (trace_y + trace_h - 11) as f32),
            &lbl,
            10.0,
            1.15,
            tokens::TEXT_MUTED,
            0.92,
        );
    }
    // Subtle unit micro-header above the left dB axis
    let short_unit = match timeline.calibration().power_unit() {
        crate::units::PowerUnit::CalibratedDbm => "dBm",
        crate::units::PowerUnit::UncalibratedDbfsRel => "dBFS",
    };
    fb.draw_text_right_aa(
        (plot_x - 9) as f32,
        (trace_y - 14) as f32,
        short_unit,
        8.5,
        1.05,
        tokens::TEXT_MUTED,
        0.78,
    );

    // Subtle vertical MHz guide hairlines inside 1D cavity (aligned identically with footer ticks)
    for step in 1..major_x_divs {
        let frac = (step as f64) / (major_x_divs as f64);
        let fx = plot_x + (frac * ((plot_w - 1) as f64)).round() as i32;
        fb.vline_alpha(fx, trace_y + 1, trace_y + trace_h - 2, grid_color, 0.48);
    }

    // Compute honest derived Max-Hold in bin space across visible sweeps (O(N_bins) cache-friendly),
    // then map once into pixel columns for fast Gate G2 performance.
    let plot_w_us = plot_w as usize;
    let mut max_hold_db = vec![f32::NEG_INFINITY; plot_w_us];
    if sweeps.len() >= 2
        && let Some(first_row) = sweeps.first()
    {
        let (ws, we) = bin_window(first_row);
        let n_vis = we.saturating_sub(ws);
        if n_vis > 0 {
            let mut max_hold_bins = vec![f32::NEG_INFINITY; n_vis];
            let stride = (sweeps.len() / 96).max(1);
            for (idx, row) in sweeps.iter().enumerate() {
                if idx % stride != 0 && idx + 1 != sweeps.len() {
                    continue;
                }
                let bins = row.bins();
                if we <= bins.len() {
                    for (dst, &s) in max_hold_bins.iter_mut().zip(&bins[ws..we]) {
                        if let Some(v) = s.as_finite_db()
                            && v > *dst
                        {
                            *dst = v;
                        }
                    }
                }
            }
            for (px, slot) in max_hold_db.iter_mut().enumerate().take(plot_w_us) {
                let (b0, b1) = pixel_bin_range(px, plot_w_us, n_vis);
                let mut m = f32::NEG_INFINITY;
                for &v in &max_hold_bins[b0..b1] {
                    if v > m {
                        m = v;
                    }
                }
                *slot = m;
            }
        }
    }

    // Draw 1D live spectrum trace: smooth vertical optical underfill, M4 spread, Max-Hold whisper,
    // and anti-aliased SDF capsule live contour.
    let trace_bottom = trace_y + trace_h - 1;
    let mut live_y_per_px: Vec<Option<(f32, f32, bool)>> = vec![None; plot_w_us];

    if let Some(latest) = sweeps.last() {
        let (ws, we) = bin_window(latest);
        let visible_bins = &latest.bins()[ws..we];

        // Pass 1: optical gradient underfill + M4 [min, max] envelope + whisper fill
        for (px, slot) in live_y_per_px.iter_mut().enumerate().take(plot_w_us) {
            let (b0, b1) = pixel_bin_range(px, plot_w_us, visible_bins.len());
            let slice = &visible_bins[b0..b1];
            let mut min_v = f32::INFINITY;
            let mut max_v = f32::NEG_INFINITY;
            let mut clipped = false;
            for &s in slice {
                if let Some(v) = s.as_finite_db() {
                    min_v = min_v.min(v);
                    max_v = max_v.max(v);
                    if s.is_clipped() {
                        clipped = true;
                    }
                }
            }
            if max_v.is_finite() && min_v.is_finite() {
                let y_max_f = db_to_y_f32(max_v, config.scale, trace_y, trace_h);
                let y_max_i = y_max_f.round() as i32;
                let y_min_i = db_to_y_f32(min_v, config.scale, trace_y, trace_h).round() as i32;
                let v_norm = normalize_db(max_v, config.scale);
                let base_col = lut.sample((v_norm + 0.08).min(1.0));
                let x_px = plot_x + (px as i32);

                // Subtle Max-Hold vertical whisper tint strictly between max_hold and live
                let mh = max_hold_db[px];
                if mh.is_finite() && mh > max_v + 0.8 {
                    let y_mh = db_to_y_f32(mh, config.scale, trace_y, trace_h).round() as i32;
                    let top_mh = y_mh.max(trace_y + 1);
                    let bot_mh = y_max_i.min(trace_bottom);
                    for py in top_mh..bot_mh {
                        fb.blend_px(x_px, py, max_hold_color, 0.065);
                    }
                }

                // Smooth vertical optical gradient underfill beneath live trace (x^1.5 fast sqrt)
                let inv_col_h = 1.0 / ((trace_bottom - y_min_i).max(1) as f32);
                let start_y = y_min_i.max(trace_y + 1);
                let energy_scale = 0.45 + 0.55 * v_norm;
                for py in start_y..trace_bottom {
                    let rem = (1.0 - ((py - y_min_i) as f32) * inv_col_h).clamp(0.0, 1.0);
                    let a = (0.30 * rem * rem.sqrt() + 0.025) * energy_scale;
                    fb.blend_px(x_px, py, base_col, a);
                }

                // M4 [min, max] spread column when multiple bins map onto one pixel
                if y_min_i > y_max_i {
                    fb.vline_alpha(x_px, y_max_i, y_min_i, env_color, 0.85);
                }
                if clipped {
                    fb.fill_rect(x_px, trace_y + 1, 1, 4, tokens::CLIPPED_PEAK);
                }
                *slot = Some((y_max_f, v_norm, clipped));
            }
        }

        // Pass 2: anti-aliased Max-Hold whisper polyline (honest memory of pre-hop & burst peaks)
        if sweeps.len() >= 2 {
            let mut prev_mh: Option<(f32, f32)> = None;
            for (px, &mh) in max_hold_db.iter().enumerate().take(plot_w_us) {
                if mh.is_finite() {
                    let x = (plot_x as f32) + (px as f32) + 0.5;
                    let y = db_to_y_f32(mh, config.scale, trace_y, trace_h);
                    if let Some((px0, py0)) = prev_mh {
                        fb.draw_line_aa(px0, py0, x, y, 1.05, max_hold_color, 0.44);
                    }
                    prev_mh = Some((x, y));
                } else {
                    prev_mh = None;
                }
            }
        }

        // Pass 3: crisp anti-aliased SDF capsule live 1D spectrum contour
        let mut prev_live: Option<(f32, f32)> = None;
        for (px, item) in live_y_per_px.iter().enumerate().take(plot_w_us) {
            if let Some((y_f, v_norm, clipped)) = *item {
                let x = (plot_x as f32) + (px as f32) + 0.5;
                let contour_c = if clipped {
                    tokens::CLIPPED_PEAK
                } else {
                    lut.sample((v_norm + 0.16).min(1.0))
                };
                if let Some((px0, py0)) = prev_live {
                    fb.draw_line_aa(px0, py0, x, y_f, 1.75, contour_c, 0.98);
                    if v_norm > 0.65 && !clipped {
                        fb.draw_line_aa(px0, py0, x, y_f, 0.85, tokens::CLIPPED_PEAK, 0.30);
                    }
                } else {
                    fb.fill_circle_aa(x, y_f, 0.9, contour_c, 0.98);
                }
                prev_live = Some((x, y_f));
            } else {
                prev_live = None;
            }
        }
    }

    // Subtle recessed 1px bezel around 1D optical cavity
    fb.stroke_rect(
        plot_x - 1,
        trace_y - 1,
        plot_w + 2,
        trace_h + 2,
        bezel_color,
    );

    // Compact top-left trace legend pill (LIVE + MAX-HOLD) inside 1D cavity
    if plot_w >= 260 {
        let leg_w = if sweeps.len() >= 2 { 132 } else { 54 };
        let leg_x = plot_x + 8;
        let leg_y = trace_y + 7;
        fb.fill_rounded_rect_aa(
            leg_x,
            leg_y,
            leg_w,
            18,
            3.5,
            Rgb8::new(0x0B, 0x10, 0x18),
            0.78,
            Some((bezel_color, 0.65)),
        );
        let live_sw = lut.sample(0.76);
        fb.hline(leg_x + 7, leg_x + 15, leg_y + 9, live_sw);
        fb.hline(leg_x + 7, leg_x + 15, leg_y + 10, live_sw);
        fb.draw_text_aa(
            (leg_x + 20) as f32,
            (leg_y + 5) as f32,
            "LIVE",
            8.5,
            1.1,
            tokens::TEXT_PRIMARY,
            0.90,
        );
        if sweeps.len() >= 2 {
            fb.hline_alpha(leg_x + 56, leg_x + 64, leg_y + 9, max_hold_color, 0.72);
            fb.draw_text_aa(
                (leg_x + 69) as f32,
                (leg_y + 5) as f32,
                "MAX-HOLD",
                8.5,
                1.05,
                max_hold_color,
                0.85,
            );
        }
    }

    // -------------------------------------------------------------------------
    // 3. 2D TIME-FAITHFUL WATERFALL (packed byte-row memcpy cache)
    // -------------------------------------------------------------------------
    let cadence_ns = estimate_cadence_ns(&sweeps).max(1_000_000);
    let max_row_hold_ns = cadence_ns.saturating_mul(2);
    let row_byte_len = plot_w_us * 3;
    let mut cached_sweep_ptr: usize = 0;
    let mut cached_row_bytes = vec![0u8; row_byte_len];
    let mut gap_row_bytes = vec![0u8; row_byte_len];

    for py in 0..wf_h {
        let frac_from_top = (py as f64) / ((wf_h - 1).max(1) as f64);
        let row_t_ns = t_end_ns.saturating_sub((frac_from_top * (t_span_ns as f64)).round() as u64);
        let row_base = ((wf_y + py) as usize * (fb.width as usize) + (plot_x as usize)) * 3;
        let dst_slice = &mut fb.rgb[row_base..row_base + row_byte_len];

        let active_gap = gaps
            .iter()
            .find(|g| row_t_ns >= g.start().as_ns() && row_t_ns < g.end().as_ns());
        if active_gap.is_some() {
            for px in 0..plot_w_us {
                let phase = ((px as i32) + py).rem_euclid(10);
                let c = if phase == 0 { gap_hatch } else { gap_bg };
                let o = px * 3;
                gap_row_bytes[o] = c.r;
                gap_row_bytes[o + 1] = c.g;
                gap_row_bytes[o + 2] = c.b;
            }
            dst_slice.copy_from_slice(&gap_row_bytes);
            continue;
        }

        if let Some(sweep) = find_nearest_sweep(&sweeps, row_t_ns, max_row_hold_ns) {
            let ptr_id = (sweep as *const SweepRow) as usize;
            if ptr_id != cached_sweep_ptr {
                let (ws, we) = bin_window(sweep);
                let visible_bins = &sweep.bins()[ws..we];
                let n_vis = visible_bins.len();
                let inv_span_db = 1.0 / (config.scale.max_db - config.scale.min_db);
                let min_db = config.scale.min_db;
                let lut_entries = lut.entries();
                for px in 0..plot_w_us {
                    let (b0, b1) = pixel_bin_range(px, plot_w_us, n_vis);
                    let reduced = if b1 == b0 + 1 {
                        visible_bins[b0]
                    } else {
                        config.detector.reduce(&visible_bins[b0..b1])
                    };
                    let c = match reduced {
                        BinSample::Missing => tokens::MISSING_BIN,
                        BinSample::Clipped(_) => tokens::CLIPPED_PEAK,
                        BinSample::Value(db) => {
                            let v = ((db - min_db) * inv_span_db).clamp(0.0, 1.0);
                            lut_entries[((v * 255.0).round() as usize).min(255)]
                        }
                    };
                    let o = px * 3;
                    cached_row_bytes[o] = c.r;
                    cached_row_bytes[o + 1] = c.g;
                    cached_row_bytes[o + 2] = c.b;
                }
                cached_sweep_ptr = ptr_id;
            }
            dst_slice.copy_from_slice(&cached_row_bytes);
        } else {
            for px in 0..plot_w_us {
                let phase = ((px as i32) + py).rem_euclid(10);
                let c = if phase == 0 { gap_hatch } else { gap_bg };
                let o = px * 3;
                gap_row_bytes[o] = c.r;
                gap_row_bytes[o + 1] = c.g;
                gap_row_bytes[o + 2] = c.b;
            }
            dst_slice.copy_from_slice(&gap_row_bytes);
        }
    }

    // Subtle translucent vertical MHz alignment hairlines over waterfall
    let wf_guide_c = match config.palette {
        PaletteKind::RadioLight => Rgb8::new(0x9A, 0xB4, 0xCC),
        PaletteKind::Mono => Rgb8::new(0xA0, 0xA0, 0xA0),
    };
    for step in 1..major_x_divs {
        let frac = (step as f64) / (major_x_divs as f64);
        let fx = plot_x + (frac * ((plot_w - 1) as f64)).round() as i32;
        fb.vline_alpha(fx, wf_y, wf_y + wf_h - 1, wf_guide_c, 0.085);
    }

    // Crisp recessed bezel around 2D waterfall
    fb.stroke_rect(plot_x - 1, wf_y - 1, plot_w + 2, wf_h + 2, bezel_color);

    // Explicit gap boundary rules, warm-amber left gutter markers, and glass-dark gap pills
    for gap in &gaps {
        let y_top = time_to_wf_y(
            gap.end().as_ns().min(t_end_ns),
            t_start_ns,
            t_end_ns,
            wf_y,
            wf_h,
        );
        let y_bot = time_to_wf_y(
            gap.start().as_ns().max(t_start_ns),
            t_start_ns,
            t_end_ns,
            wf_y,
            wf_h,
        );
        let band_h = (y_bot - y_top).max(2);
        fb.hline(plot_x, plot_x + plot_w - 1, y_top, gap_rule);
        fb.hline(
            plot_x,
            plot_x + plot_w - 1,
            y_bot.min(wf_y + wf_h - 1),
            gap_rule,
        );
        fb.fill_rect(plot_x - 7, y_top, 3, band_h, accent);

        if band_h >= 18 {
            let dur_s = (gap.duration_ns() as f64) / 1_000_000_000.0;
            let label = format!(
                "GAP  ·  {dur_s:.2} s  ·  {}  ·  NO SAMPLES",
                gap.reason().as_label()
            );
            let txt_h = 9.5_f32;
            let tw = measure_text(&label, txt_h);
            let pill_w = (tw + 24.0).round() as i32;
            let gp_h = 19;
            let gx = plot_x + 12;
            let gy = y_top + (band_h - gp_h) / 2;
            if gx + pill_w < plot_x + plot_w - 8 {
                fb.fill_rounded_rect_aa(
                    gx,
                    gy,
                    pill_w,
                    gp_h,
                    4.0,
                    Rgb8::new(0x13, 0x17, 0x1E),
                    0.92,
                    Some((gap_rule, 0.90)),
                );
                fb.fill_rect(gx + 1, gy + 3, 2, gp_h - 6, accent);
                fb.draw_text_aa(
                    (gx + 10) as f32,
                    (gy + 5) as f32,
                    &label,
                    txt_h,
                    1.15,
                    tokens::TEXT_PRIMARY,
                    0.95,
                );
            }
        }
    }

    // Left time-axis exterior ticks & right-aligned tabular timestamps
    let time_divs: usize = if wf_h >= 420 { 4 } else { 3 };
    for step in 0..=time_divs {
        let frac = (step as f64) / (time_divs as f64);
        let ty = wf_y + (frac * ((wf_h - 1) as f64)).round() as i32;
        fb.hline(plot_x - 5, plot_x - 1, ty, tokens::TEXT_MUTED);
        let t_s = (t_end_ns.saturating_sub((frac * (t_span_ns as f64)).round() as u64) as f64)
            / 1_000_000_000.0;
        let t_rounded = (t_s * 10.0).round() / 10.0;
        let lbl = format!("{t_rounded:.1}s");
        fb.draw_text_right_aa(
            (plot_x - 9) as f32,
            (ty as f32 - 5.0).clamp(wf_y as f32, (wf_y + wf_h - 11) as f32),
            &lbl,
            10.0,
            1.15,
            tokens::TEXT_MUTED,
            0.92,
        );
    }

    // -------------------------------------------------------------------------
    // 4. RIGHT-MARGIN CALIBRATED COLORBAR WITH NOISE-FLOOR CARET
    // -------------------------------------------------------------------------
    for dy in 0..wf_h {
        let v = 1.0 - (dy as f32) / ((wf_h - 1).max(1) as f32);
        let c = lut.sample(v);
        fb.hline(cbar_x, cbar_x + cbar_w - 1, wf_y + dy, c);
    }
    fb.stroke_rect(cbar_x - 1, wf_y - 1, cbar_w + 2, wf_h + 2, bezel_color);
    fb.draw_text_aa(
        (cbar_x - 2) as f32,
        (wf_y - 15) as f32,
        short_unit,
        8.5,
        1.05,
        tokens::TEXT_MUTED,
        0.78,
    );

    for step in 0..=4 {
        let frac = (step as f32) / 4.0;
        let cy = wf_y + ((1.0 - frac) * ((wf_h - 1) as f32)).round() as i32;
        fb.hline(
            cbar_x + cbar_w + 1,
            cbar_x + cbar_w + 4,
            cy,
            tokens::TEXT_MUTED,
        );
        let db_val = config.scale.min_db + frac * (config.scale.max_db - config.scale.min_db);
        let lbl = format!("{db_val:.0}");
        fb.draw_text_aa(
            (cbar_x + cbar_w + 7) as f32,
            (cy as f32 - 4.8).clamp(wf_y as f32, (wf_y + wf_h - 10) as f32),
            &lbl,
            9.5,
            1.1,
            tokens::TEXT_MUTED,
            0.92,
        );
    }

    // Measured median noise-floor caret on left edge of colorbar
    if let Some(floor_db) = median_floor_db {
        let v = normalize_db(floor_db, config.scale);
        let fy = wf_y + ((1.0 - v) * ((wf_h - 1) as f32)).round() as i32;
        let tip_x = cbar_x - 2;
        for d in 0..=3 {
            let span_y = 3 - d;
            fb.vline(tip_x - d, fy - span_y, fy + span_y, tokens::TEXT_PRIMARY);
        }
    }

    // -------------------------------------------------------------------------
    // 5. FOOTER FREQUENCY AXIS & BAND-SPAN TELEMETRY
    // -------------------------------------------------------------------------
    let footer_y = wf_y + wf_h + 1;
    fb.fill_rect(0, footer_y, w, footer_h, tokens::BAR_BG);
    fb.hline(0, w - 1, footer_y, bezel_color);

    if let (Some(latest), Some(view)) = (sweeps.last(), active_range) {
        let lo = view.low().as_hz();
        let span = view.span().as_hz();

        // Minor intermediate ticks
        let minor_divs = major_x_divs * 2;
        for step in 0..=minor_divs {
            let frac = (step as f64) / (minor_divs as f64);
            let fx = plot_x + (frac * ((plot_w - 1) as f64)).round() as i32;
            let tick_len = if step % 2 == 0 { 5 } else { 3 };
            let tick_a = if step % 2 == 0 { 0.85 } else { 0.40 };
            fb.vline_alpha(
                fx,
                footer_y + 1,
                footer_y + tick_len,
                tokens::TEXT_MUTED,
                tick_a,
            );
        }

        let digits = mhz_decimals(span as f64 / major_x_divs as f64, 1);
        // Both ends first; a label between them is left out if it would touch another.
        let mut taken: Vec<(f32, f32)> = Vec::new();
        for step in [0, major_x_divs].into_iter().chain(1..major_x_divs) {
            let frac = (step as f64) / (major_x_divs as f64);
            let fx = plot_x + (frac * ((plot_w - 1) as f64)).round() as i32;
            let mhz = ((lo as f64) + frac * (span as f64)) / 1_000_000.0;
            let lbl = if step == 0 || step == major_x_divs {
                format!("{mhz:.digits$} MHz")
            } else {
                format!("{mhz:.digits$}")
            };
            let tw = measure_text(&lbl, 10.0);
            let lo_x = plot_x as f32;
            let hi_x = ((plot_x + plot_w) as f32 - tw).max(lo_x);
            let lx = ((fx as f32) - tw * 0.5).clamp(lo_x, hi_x);
            if taken
                .iter()
                .any(|(a, b)| lx < b + 6.0 && lx + tw + 6.0 > *a)
            {
                continue;
            }
            taken.push((lx, lx + tw));
            fb.draw_text_aa(
                lx,
                (footer_y + 11) as f32,
                &lbl,
                10.0,
                1.15,
                tokens::TEXT_MUTED,
                0.95,
            );
        }

        // Subtle right-margin RBW caption in footer gutter
        let rbw_hz = latest.bin_width().as_hz();
        let rbw_lbl = if rbw_hz < 1_000 {
            format!("{rbw_hz} Hz")
        } else {
            format!("{:.0} kHz", (rbw_hz as f64) / 1_000.0)
        };
        fb.draw_text_right_aa(
            (w - 10) as f32,
            (footer_y + 11) as f32,
            &rbw_lbl,
            9.0,
            1.05,
            tokens::TEXT_MUTED,
            0.65,
        );

        // ---------------------------------------------------------------------
        // 6. SHARED TRANSLUCENT CROSSHAIR, 1D TARGET RETICLE & READOUT CARD
        // ---------------------------------------------------------------------
        if let Some(cur_hz) = config.cursor_freq_hz
            && view.contains(Hz::from_hz(cur_hz))
        {
            let frac = ((cur_hz - lo) as f64) / (span.max(1) as f64);
            let cx = plot_x + (frac * ((plot_w - 1) as f64)).round() as i32;

            // Translucent vertical hairline across both 1D cavity and 2D waterfall
            fb.vline_alpha(cx, trace_y, trace_y + trace_h - 1, accent, 0.72);
            fb.vline_alpha(cx, wf_y, wf_y + wf_h - 1, accent, 0.62);
            // Crisp divider & footer anchor pip
            fb.fill_rect(cx - 1, divider_y - 1, 3, 4, accent);
            fb.fill_rect(cx - 1, footer_y, 3, 4, accent);

            let cur_db = cursor_level(latest, cur_hz);

            // Precision SDF target reticle snapped onto the 1D live spectrum trace
            if let Some(db) = cur_db {
                let cy_f = db_to_y_f32(db, config.scale, trace_y, trace_h);
                let cx_f = (cx as f32) + 0.5;
                fb.fill_circle_aa(cx_f, cy_f, 6.2, Rgb8::new(0x05, 0x0A, 0x13), 0.75);
                fb.draw_circle_ring_aa(cx_f, cy_f, 5.0, 1.45, accent, 0.98);
                fb.fill_circle_aa(cx_f, cy_f, 1.7, tokens::CLIPPED_PEAK, 0.98);
            }

            // Glass-dark 2-line floating readout card with warm-amber left accent bar
            let line1 = format!("{:.3} MHz", (cur_hz as f64) / 1_000_000.0);
            let level_str = cur_db.map_or_else(|| "MISSING".to_owned(), |v| format!("{v:.2}"));
            let line2 = format!(
                "{level_str} {} · t = {:.2} s",
                timeline.calibration().power_unit().display_label(),
                (t_end_ns as f64) / 1_000_000_000.0,
            );
            let w1 = measure_text(&line1, 11.5);
            let w2 = measure_text(&line2, 9.5);
            let card_w = (w1.max(w2) + 26.0).round() as i32;
            let card_h = 40;
            // Avoid colliding with the top-left LIVE/MAX-HOLD micro-legend
            let prefer_right = cx + 12 + card_w < plot_x + plot_w - 6;
            let mut card_x = if prefer_right {
                cx + 12
            } else {
                (cx - card_w - 12).max(plot_x + 6)
            };
            let card_y = if card_x < plot_x + 148 {
                trace_y + 30
            } else {
                trace_y + 8
            };
            card_x = card_x.clamp(plot_x + 6, (plot_x + plot_w - card_w - 6).max(plot_x + 6));

            fb.fill_rounded_rect_aa(
                card_x,
                card_y,
                card_w,
                card_h,
                5.0,
                Rgb8::new(0x10, 0x15, 0x1D),
                0.91,
                Some((Rgb8::new(0x36, 0x43, 0x55), 0.90)),
            );
            fb.fill_rect(card_x + 1, card_y + 5, 3, card_h - 10, accent);
            fb.draw_text_aa(
                (card_x + 12) as f32,
                (card_y + 7) as f32,
                &line1,
                11.5,
                1.40,
                tokens::TEXT_PRIMARY,
                0.98,
            );
            fb.draw_text_aa(
                (card_x + 12) as f32,
                (card_y + 23) as f32,
                &line2,
                9.5,
                1.10,
                tokens::TEXT_MUTED,
                0.95,
            );
        }
    }

    // -------------------------------------------------------------------------
    // 7. OPTIONAL SEPARATE TEXT-ONLY TRACK 2 CSI STATUS STRIP
    // -------------------------------------------------------------------------
    if let Some(csi) = config.csi_strip {
        let strip_y = footer_y + footer_h;
        fb.fill_rect(0, strip_y, w, csi_strip_h, tokens::CHASSIS);
        fb.hline(0, w - 1, strip_y, bezel_color);
        let qual_tag = if csi.qualified {
            "QUALIFIED"
        } else {
            "UNQUALIFIED"
        };
        let detail = match csi.verdict {
            MotionVerdict::ChangeDetected { score, baseline_id } => {
                format!("CHANGE DETECTED ({baseline_id}, SCORE={score:.2})")
            }
            MotionVerdict::NoChangeDetected { score, baseline_id } => {
                format!("NO CHANGE DETECTED ({baseline_id}, SCORE={score:.2} - NOT EMPTY)")
            }
            MotionVerdict::Abstain(reason) => {
                format!("UNAVAILABLE ({})", reason.as_label().to_ascii_uppercase())
            }
        };
        let csi_line = format!(
            "CSI LINK [{} / {}]: {}",
            csi.source.badge(),
            qual_tag,
            detail
        );
        let text_c = match csi.verdict {
            MotionVerdict::ChangeDetected { .. } => accent,
            MotionVerdict::NoChangeDetected { .. } => tokens::TEXT_PRIMARY,
            MotionVerdict::Abstain(_) => tokens::TEXT_MUTED,
        };
        fb.draw_text_aa(
            14.0,
            (strip_y + 8) as f32,
            &csi_line,
            10.0,
            1.15,
            text_c,
            0.95,
        );
    }

    // -------------------------------------------------------------------------
    // 7b. OPT-IN PEAK-PRESERVING RIGHT-MARGIN FLASH TICKS (#47)
    // -------------------------------------------------------------------------
    let flash_summary = if let Some(threshold_db) = config.flash_margin_threshold_db {
        let horizon_ns = horizon_ms.map(|ms| ms.saturating_mul(1_000_000));
        let summary = summarize_flash_margin_with_bounds(
            timeline,
            horizon_ns,
            config.freq_view,
            wf_h as usize,
            t_start_ns,
            t_end_ns,
            cadence_ns,
            threshold_db,
        )?;
        draw_flash_margin_overlay(&mut fb, config, &summary);
        Some(summary)
    } else {
        None
    };

    // -------------------------------------------------------------------------
    // 8. KEYBOARD HELP OVERLAY (? OR H)
    // -------------------------------------------------------------------------
    if config.show_help_overlay {
        // Subtle dark backdrop scrim over plot canvas
        fb.fill_rect_alpha(
            0,
            status_h,
            w,
            h - status_h,
            Rgb8::new(0x08, 0x0B, 0x10),
            0.56,
        );

        let bindings: [(&str, &str); 12] = [
            ("1 - 7", "Switch 2D Spectrum & 3D RF physics modes"),
            ("SPACE", "Freeze / resume timeline or 3D motion"),
            ("UP / DOWN", "Scrub frozen time +/- 200 ms (or 3D pitch)"),
            ("M", "Toggle Radio-Light / Mono palette"),
            ("D", "Toggle Peak / Linear RMS detector"),
            ("L", "Toggle dB scale lock"),
            ("+ / - / WHL", "Zoom frequency span or 3D camera"),
            ("LEFT / RIGHT", "Pan zoomed band (or 3D orbit yaw)"),
            ("[ / ]", "Shift display floor +/- 5 dB"),
            ("S", "Save bit-exact PNG still"),
            ("R", "Reset view, orbit & scale"),
            ("Q / ESC", "Close help or quit"),
        ];

        let box_w = 436.min(w - 32);
        let row_h = 24;
        let box_h = 46 + (bindings.len() as i32) * row_h + 14;
        let bx = (w - box_w) / 2;
        let by = (status_h + ((h - status_h - box_h) / 2)).max(status_h + 10);

        fb.fill_rounded_rect_aa(
            bx,
            by,
            box_w,
            box_h,
            8.0,
            Rgb8::new(0x15, 0x1A, 0x22),
            0.96,
            Some((Rgb8::new(0x38, 0x45, 0x57), 0.95)),
        );
        fb.fill_rect(bx + 12, by + 1, box_w - 24, 2, accent);
        fb.draw_text_aa(
            (bx + 18) as f32,
            (by + 15) as f32,
            "SEEFI KEYBOARD CONTROLS",
            11.5,
            1.40,
            accent,
            0.98,
        );
        fb.draw_text_right_aa(
            (bx + box_w - 18) as f32,
            (by + 16) as f32,
            "? OR ESC TO CLOSE",
            9.0,
            1.10,
            tokens::TEXT_MUTED,
            0.85,
        );
        fb.hline_alpha(bx + 16, bx + box_w - 16, by + 35, bezel_color, 0.90);

        for (idx, (key, desc)) in bindings.iter().enumerate() {
            let ry = by + 44 + (idx as i32) * row_h;
            let key_w = 104;
            fb.fill_rounded_rect_aa(
                bx + 18,
                ry,
                key_w,
                19,
                3.5,
                Rgb8::new(0x1E, 0x25, 0x30),
                0.95,
                Some((Rgb8::new(0x36, 0x42, 0x52), 0.90)),
            );
            let ktw = measure_text(key, 9.2);
            fb.draw_text_aa(
                (bx + 18) as f32 + ((key_w as f32) - ktw) * 0.5,
                (ry + 5) as f32,
                key,
                9.2,
                1.15,
                tokens::TEXT_PRIMARY,
                0.95,
            );
            fb.draw_text_aa(
                (bx + 136) as f32,
                (ry + 4) as f32,
                desc,
                10.5,
                1.15,
                tokens::TEXT_PRIMARY,
                0.92,
            );
        }
    }

    Ok((fb, flash_summary))
}

/// Export a publication-grade vector SVG of the 1D frequency trace, Max-Hold envelope, and peak markers.
pub fn render_trace_svg(
    timeline: &SpectrumTimeline,
    config: RenderConfig,
) -> Result<String, CoreError> {
    let summary = WindowSummary::from_timeline(timeline);
    let w = config.width.max(640);
    let h = 340u32;
    let pad_l = 68.0_f64;
    let pad_r = 28.0_f64;
    let pad_t = 48.0_f64;
    let pad_b = 42.0_f64;
    let pw = f64::from(w) - pad_l - pad_r;
    let ph = f64::from(h) - pad_t - pad_b;

    let stroke = match config.palette {
        PaletteKind::RadioLight => tokens::AMBER_ACCENT.to_hex(),
        PaletteKind::Mono => tokens::TEXT_PRIMARY.to_hex(),
    };
    let mh_stroke = match config.palette {
        PaletteKind::RadioLight => "#7CB8CE",
        PaletteKind::Mono => "#A6A6A6",
    };

    let mut svg = String::new();
    let _ = writeln!(
        svg,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\">"
    );
    let _ = writeln!(svg, "  <defs>");
    let _ = writeln!(
        svg,
        "    <linearGradient id=\"seefiUnderfill\" x1=\"0\" y1=\"0\" x2=\"0\" y2=\"1\">"
    );
    let _ = writeln!(
        svg,
        "      <stop offset=\"0%\" stop-color=\"{stroke}\" stop-opacity=\"0.28\"/>"
    );
    let _ = writeln!(
        svg,
        "      <stop offset=\"100%\" stop-color=\"{stroke}\" stop-opacity=\"0.02\"/>"
    );
    let _ = writeln!(svg, "    </linearGradient>");
    let _ = writeln!(svg, "  </defs>");
    let _ = writeln!(
        svg,
        "  <rect width=\"100%\" height=\"100%\" fill=\"{}\"/>",
        tokens::CHASSIS.to_hex()
    );
    let _ = writeln!(
        svg,
        "  <rect x=\"{pad_l}\" y=\"{pad_t}\" width=\"{pw}\" height=\"{ph}\" fill=\"{}\" stroke=\"#28313E\"/>",
        tokens::PLOT_FLOOR.to_hex(),
    );

    let header = format!(
        "SEEFI  |  {}  |  {}  |  SWEEPS {}  |  GAPS {}  |  SCALE {:.0}..{:.0} dB",
        summary.source.badge(),
        summary.unit.display_label(),
        summary.sweep_count,
        summary.gaps.len(),
        config.scale.min_db,
        config.scale.max_db,
    );
    let _ = writeln!(
        svg,
        "  <text x=\"{pad_l}\" y=\"29\" fill=\"{}\" font-family=\"ui-monospace,SFMono-Regular,Consolas,monospace\" font-size=\"12\" font-weight=\"600\">{header}</text>",
        tokens::TEXT_PRIMARY.to_hex()
    );

    // Horizontal dB graticule & labels
    for step in 0..=4 {
        let frac = f64::from(step) / 4.0;
        let gy = pad_t + (1.0 - frac) * ph;
        let db = f64::from(config.scale.min_db)
            + frac * f64::from(config.scale.max_db - config.scale.min_db);
        if step > 0 && step < 4 {
            let _ = writeln!(
                svg,
                "  <line x1=\"{pad_l}\" y1=\"{gy:.1}\" x2=\"{:.1}\" y2=\"{gy:.1}\" stroke=\"#233042\" stroke-dasharray=\"3,4\"/>",
                pad_l + pw
            );
        }
        let _ = writeln!(
            svg,
            "  <text x=\"{:.1}\" y=\"{:.1}\" fill=\"{}\" font-family=\"ui-monospace,Consolas,monospace\" font-size=\"11\" text-anchor=\"end\">{db:.0}</text>",
            pad_l - 8.0,
            gy + 4.0,
            tokens::TEXT_MUTED.to_hex()
        );
    }

    let sweeps: Vec<&SweepRow> = timeline
        .entries()
        .iter()
        .filter_map(|e| match e {
            TimelineEntry::Sweep(r) => Some(r),
            TimelineEntry::Gap(_) => None,
        })
        .collect();

    if let Some(last) = sweeps.last() {
        let n = last.bins().len().max(1);
        let lo_mhz = (last.range().low().as_hz() as f64) / 1_000_000.0;
        let span_mhz = (last.range().span().as_hz() as f64) / 1_000_000.0;

        // Vertical MHz graticule & labels
        let digits = mhz_decimals(span_mhz * 1e6 / 8.0, 1);
        for step in 0..=8 {
            let frac = f64::from(step) / 8.0;
            let fx = pad_l + frac * pw;
            let mhz = lo_mhz + frac * span_mhz;
            if step > 0 && step < 8 {
                let _ = writeln!(
                    svg,
                    "  <line x1=\"{fx:.1}\" y1=\"{pad_t}\" x2=\"{fx:.1}\" y2=\"{:.1}\" stroke=\"#1C2634\"/>",
                    pad_t + ph
                );
            }
            let lbl = if step == 0 || step == 8 {
                format!("{mhz:.digits$} MHz")
            } else {
                format!("{mhz:.digits$}")
            };
            let _ = writeln!(
                svg,
                "  <text x=\"{fx:.1}\" y=\"{:.1}\" fill=\"{}\" font-family=\"ui-monospace,Consolas,monospace\" font-size=\"11\" text-anchor=\"middle\">{lbl}</text>",
                pad_t + ph + 20.0,
                tokens::TEXT_MUTED.to_hex()
            );
        }

        // Honest derived Max-Hold polyline across all sweeps
        if sweeps.len() >= 2 {
            let mut mh_bins = vec![f32::NEG_INFINITY; n];
            for row in &sweeps {
                for (i, &s) in row.bins().iter().enumerate().take(n) {
                    if let Some(db) = s.as_finite_db()
                        && db > mh_bins[i]
                    {
                        mh_bins[i] = db;
                    }
                }
            }
            let mut mh_pts = String::new();
            for (i, &db) in mh_bins.iter().enumerate() {
                if db.is_finite() {
                    let x = pad_l + (i as f64 / (n.saturating_sub(1).max(1) as f64)) * pw;
                    let v = f64::from(normalize_db(db, config.scale));
                    let y = pad_t + (1.0 - v) * ph;
                    let _ = write!(mh_pts, "{x:.1},{y:.1} ");
                }
            }
            let _ = writeln!(
                svg,
                "  <polyline fill=\"none\" stroke=\"{mh_stroke}\" stroke-opacity=\"0.55\" stroke-width=\"1.2\" points=\"{mh_pts}\"/>"
            );
        }

        // Optical gradient underfill + live trace polyline
        let mut pts = String::new();
        let mut area_pts = String::new();
        let _ = write!(area_pts, "{pad_l:.1},{:.1} ", pad_t + ph);
        for (i, &sample) in last.bins().iter().enumerate() {
            if let Some(db) = sample.as_finite_db() {
                let x = pad_l + (i as f64 / (n.saturating_sub(1).max(1) as f64)) * pw;
                let v = f64::from(normalize_db(db, config.scale));
                let y = pad_t + (1.0 - v) * ph;
                let _ = write!(pts, "{x:.1},{y:.1} ");
                let _ = write!(area_pts, "{x:.1},{y:.1} ");
            }
        }
        let _ = write!(area_pts, "{:.1},{:.1}", pad_l + pw, pad_t + ph);
        let _ = writeln!(
            svg,
            "  <polygon fill=\"url(#seefiUnderfill)\" points=\"{area_pts}\"/>"
        );
        let _ = writeln!(
            svg,
            "  <polyline fill=\"none\" stroke=\"{stroke}\" stroke-width=\"1.7\" points=\"{pts}\"/>"
        );
    }

    let _ = writeln!(svg, "</svg>");
    Ok(svg)
}

/// Produce a compact pure-ASCII terminal preview of a waterfall (explicitly marking gaps with `/`).
#[must_use]
pub fn render_ascii_preview(
    timeline: &SpectrumTimeline,
    cols: usize,
    rows: usize,
    scale: ScaleBounds,
) -> String {
    const SHADES: &[u8; 8] = b" .:-=+*#";
    let cols = cols.clamp(24, 120);
    let rows = rows.clamp(6, 48);
    let mut sweeps = Vec::new();
    let mut gaps = Vec::new();
    let mut t_min: Option<u64> = None;
    let mut t_max: u64 = 0;

    for e in timeline.entries() {
        match e {
            TimelineEntry::Sweep(r) => {
                let t = r.timestamp().monotonic.as_ns();
                t_min = Some(t_min.map_or(t, |m| m.min(t)));
                t_max = t_max.max(t);
                sweeps.push(r);
            }
            TimelineEntry::Gap(g) => {
                t_min = Some(t_min.map_or(g.start().as_ns(), |m| m.min(g.start().as_ns())));
                t_max = t_max.max(g.end().as_ns());
                gaps.push(*g);
            }
        }
    }

    let t0 = t_min.unwrap_or(0);
    let t1 = t_max.max(t0.saturating_add(1_000_000));
    let span = (t1 - t0).max(1);
    let cadence = estimate_cadence_ns(&sweeps).max(1_000_000);

    let mut out = String::new();
    let _ = writeln!(
        out,
        "[{}] {} | ASCII WATERFALL (newest top, '///' = explicit gap)",
        timeline.source().badge(),
        timeline.calibration().power_unit().display_label()
    );
    for r in 0..rows {
        let frac = (r as f64) / ((rows - 1).max(1) as f64);
        let row_t = t1.saturating_sub((frac * (span as f64)).round() as u64);
        let t_s = (row_t as f64) / 1_000_000_000.0;
        let _ = write!(out, "{t_s:>5.1}s |");
        if gaps
            .iter()
            .any(|g| row_t >= g.start().as_ns() && row_t < g.end().as_ns())
        {
            for _ in 0..cols {
                out.push('/');
            }
            let _ = writeln!(out, "| GAP");
            continue;
        }
        if let Some(s) = find_nearest_sweep(&sweeps, row_t, cadence.saturating_mul(2)) {
            for c in 0..cols {
                let (b0, b1) = pixel_bin_range(c, cols, s.bins().len());
                match DetectorMode::PositivePeak.reduce(&s.bins()[b0..b1]) {
                    BinSample::Missing => out.push('?'),
                    BinSample::Clipped(_) => out.push('!'),
                    BinSample::Value(db) => {
                        let v = normalize_db(db, scale);
                        let idx = ((v * 7.0).round() as usize).min(7);
                        out.push(SHADES[idx] as char);
                    }
                }
            }
            let _ = writeln!(out, "|");
        } else {
            for _ in 0..cols {
                out.push('/');
            }
            let _ = writeln!(out, "| GAP");
        }
    }
    out
}

fn normalize_db(db: f32, scale: ScaleBounds) -> f32 {
    if !db.is_finite() {
        return 0.0;
    }
    ((db - scale.min_db) / (scale.max_db - scale.min_db)).clamp(0.0, 1.0)
}

fn db_to_y_f32(db: f32, scale: ScaleBounds, trace_y: i32, trace_h: i32) -> f32 {
    let v = normalize_db(db, scale);
    (trace_y as f32) + (1.0 - v) * ((trace_h - 1).max(1) as f32)
}

/// Fast subsampled median noise-floor estimate across visible sweeps for the colorbar caret.
fn estimate_median_floor_db(sweeps: &[&SweepRow]) -> Option<f32> {
    if sweeps.is_empty() {
        return None;
    }
    let row_step = (sweeps.len() / 24).max(1);
    let mut vals = Vec::with_capacity(2048);
    for row in sweeps.iter().step_by(row_step) {
        let bins = row.bins();
        let bin_step = (bins.len() / 64).max(1);
        for s in bins.iter().step_by(bin_step) {
            if let Some(v) = s.as_finite_db() {
                vals.push(v);
            }
        }
    }
    if vals.is_empty() {
        return None;
    }
    vals.sort_by(f32::total_cmp);
    vals.get(vals.len() / 2).copied()
}

fn time_to_wf_y(t_ns: u64, t_start_ns: u64, t_end_ns: u64, wf_y: i32, wf_h: i32) -> i32 {
    let span = (t_end_ns.saturating_sub(t_start_ns)).max(1);
    let clamped = t_ns.clamp(t_start_ns, t_end_ns);
    let frac = ((t_end_ns - clamped) as f64) / (span as f64);
    wf_y + (frac * ((wf_h - 1) as f64)).round() as i32
}

fn pixel_bin_range(px: usize, width: usize, num_bins: usize) -> (usize, usize) {
    if num_bins == 0 || width == 0 {
        return (0, 0);
    }
    let b0 = (px * num_bins) / width;
    let b1 = (((px + 1) * num_bins) / width).max(b0 + 1).min(num_bins);
    (b0.min(num_bins - 1), b1)
}

fn estimate_cadence_ns(sweeps: &[&SweepRow]) -> u64 {
    if sweeps.len() < 2 {
        return 100_000_000;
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
        return 100_000_000;
    }
    diffs.sort_unstable();
    diffs[diffs.len() / 2]
}

fn cursor_level(row: &SweepRow, hz: u64) -> Option<f32> {
    // Each bin owns [low, high). Rounding a bin center selects its neighbor.
    if !row.range().contains(Hz::from_hz(hz)) {
        return None;
    }
    let offset = hz - row.range().low().as_hz();
    let index = usize::try_from(offset / row.bin_width().as_hz()).ok()?;
    row.bins().get(index)?.as_finite_db()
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
    for cand_idx in [idx.saturating_sub(1), idx] {
        if let Some(&row) = sweeps.get(cand_idx) {
            let d = row.timestamp().monotonic.as_ns().abs_diff(target_ns);
            if d <= max_delta_ns && best.is_none_or(|(_, bd)| d < bd) {
                best = Some((row, d));
            }
        }
    }
    best.map(|(r, _)| r)
}

/// Encode frames and their display times (ms) as an endlessly looping animated PNG.
///
/// Viewers without APNG support show the first frame.
pub fn encode_apng(frames: &[(FrameBuffer, u16)]) -> Result<Vec<u8>, CoreError> {
    let Some((first, _)) = frames.first() else {
        return Err(CoreError::Render("animation has no frames".to_owned()));
    };
    let (width, height) = (first.width, first.height);
    if frames
        .iter()
        .any(|(f, _)| (f.width, f.height) != (width, height))
    {
        return Err(CoreError::Render(
            "animation frames differ in size".to_owned(),
        ));
    }
    let mut out = png_header(width, height);
    let mut actl = (frames.len() as u32).to_be_bytes().to_vec();
    actl.extend_from_slice(&0u32.to_be_bytes()); // loop forever
    write_png_chunk(&mut out, b"acTL", &actl);

    let mut sequence = 0u32;
    let mut next_sequence = || {
        let s = sequence.to_be_bytes();
        sequence += 1;
        s
    };
    for (i, (frame, delay_ms)) in frames.iter().enumerate() {
        let mut fctl = next_sequence().to_vec();
        for v in [width, height, 0, 0] {
            fctl.extend_from_slice(&v.to_be_bytes());
        }
        fctl.extend_from_slice(&delay_ms.to_be_bytes());
        fctl.extend_from_slice(&1_000u16.to_be_bytes());
        fctl.extend_from_slice(&[0, 0]); // keep the frame, replace every pixel
        write_png_chunk(&mut out, b"fcTL", &fctl);
        let data = compress_png_pixels(width, height, &frame.rgb);
        if i == 0 {
            write_png_chunk(&mut out, b"IDAT", &data);
        } else {
            let mut fdat = next_sequence().to_vec();
            fdat.extend_from_slice(&data);
            write_png_chunk(&mut out, b"fdAT", &fdat);
        }
    }
    write_png_chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

/// Zero-dependency RFC 2083 PNG encoder using adaptive Sub/Up filtering + RFC 1951 fixed-Huffman LZ77.
fn encode_png_rgb24(width: u32, height: u32, rgb: &[u8]) -> Vec<u8> {
    let mut out = png_header(width, height);
    write_png_chunk(&mut out, b"IDAT", &compress_png_pixels(width, height, rgb));
    write_png_chunk(&mut out, b"IEND", &[]);
    out
}

/// Filter and compress RGB24 rows into one zlib stream.
fn compress_png_pixels(width: u32, height: u32, rgb: &[u8]) -> Vec<u8> {
    let row_bytes = (width as usize) * 3;
    let mut filtered = Vec::with_capacity((row_bytes + 1) * (height as usize));
    let mut sub_row = vec![0u8; row_bytes];
    let mut up_row = vec![0u8; row_bytes];

    for y in 0..(height as usize) {
        let row_start = y * row_bytes;
        let prev_start = y.saturating_sub(1) * row_bytes;

        let mut sub_score: u64 = 0;
        let mut up_score: u64 = 0;
        for i in 0..row_bytes {
            let cur = rgb.get(row_start + i).copied().unwrap_or(0);
            let left = if i >= 3 {
                rgb.get(row_start + i - 3).copied().unwrap_or(0)
            } else {
                0
            };
            let up = if y > 0 {
                rgb.get(prev_start + i).copied().unwrap_or(0)
            } else {
                0
            };
            let ds = cur.wrapping_sub(left);
            let du = cur.wrapping_sub(up);
            sub_row[i] = ds;
            up_row[i] = du;
            sub_score += u64::from(ds.min(ds.wrapping_neg()));
            up_score += u64::from(du.min(du.wrapping_neg()));
        }

        if y > 0 && up_score <= sub_score {
            filtered.push(2u8); // Filter type 2 (Up: collapses repeated waterfall rows to 0x00)
            filtered.extend_from_slice(&up_row);
        } else {
            filtered.push(1u8); // Filter type 1 (Sub: byte - left_pixel_same_channel)
            filtered.extend_from_slice(&sub_row);
        }
    }

    encode_zlib_fixed_huffman(&filtered)
}

/// PNG signature and `IHDR` for 8-bit RGB.
fn png_header(width: u32, height: u32) -> Vec<u8> {
    let mut out = vec![137, 80, 78, 71, 13, 10, 26, 10]; // PNG signature

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // 8-bit depth
    ihdr[9] = 2; // Color type 2 (Truecolor RGB)
    ihdr[10] = 0; // Compression 0 (DEFLATE)
    ihdr[11] = 0; // Filter 0
    ihdr[12] = 0; // Non-interlaced
    write_png_chunk(&mut out, b"IHDR", &ihdr);
    out
}

/// Bitstream writer (LSB-first per RFC 1951 §3.1.1).
struct BitWriter {
    bytes: Vec<u8>,
    bit_buf: u32,
    bit_len: u8,
}

impl BitWriter {
    fn new(cap: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(cap),
            bit_buf: 0,
            bit_len: 0,
        }
    }

    /// Write `count` LSB-first bits (used for headers & extra length/distance bits).
    fn write_bits_lsb(&mut self, val: u32, count: u8) {
        self.bit_buf |= val << self.bit_len;
        self.bit_len += count;
        while self.bit_len >= 8 {
            self.bytes.push((self.bit_buf & 0xff) as u8);
            self.bit_buf >>= 8;
            self.bit_len -= 8;
        }
    }

    /// Write `count` MSB-first Huffman code bits (bit-reversed into LSB-first stream per RFC 1951).
    fn write_huffman_msb(&mut self, code: u32, count: u8) {
        let mut rev = 0u32;
        for i in 0..count {
            if (code & (1 << (count - 1 - i))) != 0 {
                rev |= 1 << i;
            }
        }
        self.write_bits_lsb(rev, count);
    }

    fn write_fixed_litlen(&mut self, sym: u16) {
        match sym {
            0..=143 => self.write_huffman_msb(u32::from(sym) + 0x30, 8),
            144..=255 => self.write_huffman_msb(u32::from(sym - 144) + 0x190, 9),
            256..=279 => self.write_huffman_msb(u32::from(sym - 256), 7),
            280..=287 => self.write_huffman_msb(u32::from(sym - 280) + 0xc0, 8),
            _ => {}
        }
    }

    fn flush_to_byte(mut self) -> Vec<u8> {
        if self.bit_len > 0 {
            self.bytes.push((self.bit_buf & 0xff) as u8);
        }
        self.bytes
    }
}

/// Pure-Rust RFC 1950 + RFC 1951 fixed-Huffman LZ77 compressor (deterministic, zero deps).
fn encode_zlib_fixed_huffman(raw: &[u8]) -> Vec<u8> {
    const HASH_BITS: usize = 15;
    const HASH_SIZE: usize = 1 << HASH_BITS;
    const MAX_DIST: usize = 32_768;
    const MAX_MATCH: usize = 258;

    const LEN_BASES: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LEN_EXTRA: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASES: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];

    let mut bw = BitWriter::new(raw.len() / 4 + 64);
    // Zlib header (CMF=0x78, FLG=0x01)
    bw.bytes.push(0x78);
    bw.bytes.push(0x01);

    // Final block (BFINAL=1), Fixed Huffman (BTYPE=01 -> LSB bits 1,0 -> value 0b01 = 1 in 2 bits)
    bw.write_bits_lsb(1, 1);
    bw.write_bits_lsb(1, 2);

    let mut head = vec![u32::MAX; HASH_SIZE];
    let hash3 = |buf: &[u8], pos: usize| -> usize {
        let a = usize::from(buf[pos]);
        let b = usize::from(buf[pos + 1]);
        let c = usize::from(buf[pos + 2]);
        ((a << 10) ^ (b << 5) ^ c) & (HASH_SIZE - 1)
    };

    let n = raw.len();
    let mut i = 0usize;
    while i < n {
        let mut best_len = 0usize;
        let mut best_dist = 0usize;

        if i + 3 <= n {
            let h = hash3(raw, i);
            let prev = head[h];
            head[h] = i as u32;
            if prev != u32::MAX {
                let p = prev as usize;
                let dist = i - p;
                if dist > 0 && dist <= MAX_DIST {
                    let limit = MAX_MATCH.min(n - i);
                    let mut mlen = 0usize;
                    while mlen < limit && raw[p + mlen] == raw[i + mlen] {
                        mlen += 1;
                    }
                    if mlen >= 3 {
                        best_len = mlen;
                        best_dist = dist;
                    }
                }
            }
        }

        if best_len >= 3 {
            // Encode length symbol (257..=285)
            let len_u16 = best_len as u16;
            let mut lidx = 28usize;
            for k in 0..28 {
                if len_u16 < LEN_BASES[k + 1] {
                    lidx = k;
                    break;
                }
            }
            bw.write_fixed_litlen(257 + lidx as u16);
            if LEN_EXTRA[lidx] > 0 {
                bw.write_bits_lsb(u32::from(len_u16 - LEN_BASES[lidx]), LEN_EXTRA[lidx]);
            }

            // Encode distance symbol (5-bit fixed MSB-first code 0..=29)
            let dist_u16 = best_dist as u16;
            let mut didx = 29usize;
            for k in 0..29 {
                if dist_u16 < DIST_BASES[k + 1] {
                    didx = k;
                    break;
                }
            }
            bw.write_huffman_msb(didx as u32, 5);
            if DIST_EXTRA[didx] > 0 {
                bw.write_bits_lsb(u32::from(dist_u16 - DIST_BASES[didx]), DIST_EXTRA[didx]);
            }

            // Update hash slots along matched bytes for better compression on repetitive bands
            let step_end = (i + best_len).min(n.saturating_sub(2));
            for pos in (i + 1)..step_end {
                head[hash3(raw, pos)] = pos as u32;
            }
            i += best_len;
        } else {
            bw.write_fixed_litlen(u16::from(raw[i]));
            i += 1;
        }
    }

    // End-of-block symbol 256
    bw.write_fixed_litlen(256);
    let mut out = bw.flush_to_byte();
    let adler = adler32(raw);
    out.extend_from_slice(&adler.to_be_bytes());
    out
}

fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    // Largest n such that 255*n*(n+1)/2 + (n+1)*(MOD-1) <= u32::MAX (RFC 1950)
    const NMAX: usize = 5_552;
    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for chunk in data.chunks(NMAX) {
        for &b in chunk {
            s1 += u32::from(b);
            s2 += s1;
        }
        s1 %= MOD;
        s2 %= MOD;
    }
    (s2 << 16) | s1
}

fn write_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let mut crc: u32 = 0xffff_ffff;
    for &b in chunk_type.iter().chain(data.iter()) {
        crc ^= u32::from(b);
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xedb8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    out.extend_from_slice(&(!crc).to_be_bytes());
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::{
        FrameBuffer, RenderConfig, encode_apng, render_ascii_preview, render_instrument,
        render_trace_svg,
    };
    use crate::fixture::generate_canonical_v1;
    use crate::palette::PaletteKind;
    use crate::sha256::sha256_hex;

    #[test]
    fn cursor_uses_the_containing_bin_even_at_the_last_center()
    -> Result<(), crate::error::CoreError> {
        use crate::spectrum::{BinSample, SweepRow};
        use crate::units::{
            CalibrationState, FrequencyRange, Hz, MonotonicNs, TimestampPair, TimestampProvenance,
        };
        let low = 2_460_375_000;
        let width = 125_000;
        let row = SweepRow::try_new(
            TimestampPair {
                monotonic: MonotonicNs::from_ms(81_000),
                wall_utc: None,
                provenance: TimestampProvenance::SyntheticDeterministic,
            },
            FrequencyRange::try_new(Hz::from_hz(low), Hz::from_hz(low + 3 * width))?,
            Hz::from_hz(width),
            &CalibrationState::Uncalibrated,
            None,
            vec![
                BinSample::Value(-56.96),
                BinSample::Missing,
                BinSample::Value(-58.29),
            ],
        )?;
        assert_eq!(super::cursor_level(&row, low - 1), None);
        for offset in [0, width / 2, width - 1] {
            assert_eq!(super::cursor_level(&row, low + offset), Some(-56.96));
            assert_eq!(super::cursor_level(&row, low + width + offset), None);
            assert_eq!(
                super::cursor_level(&row, low + 2 * width + offset),
                Some(-58.29)
            );
        }
        assert_eq!(super::cursor_level(&row, low + 3 * width), None);
        Ok(())
    }

    #[test]
    fn axis_labels_gain_decimals_only_on_narrow_spans() {
        for (step, want) in [
            (1e7, 1),
            (1e5, 1),
            (99_999.0, 2),
            (62.5, 5),
            (1.0, 6),
            (0.1, 6),
        ] {
            assert_eq!(super::mhz_decimals(step, 1), want, "{step}");
        }
        assert_eq!(super::mhz_decimals(2e6, 0), 0);
    }

    #[test]
    fn apng_numbers_its_chunks_and_rejects_mixed_sizes() {
        let frame = |w| FrameBuffer::new(w, 2, crate::palette::tokens::CHASSIS);
        let png = encode_apng(&[(frame(4), 100), (frame(4), 100), (frame(4), 3_000)]).unwrap();
        let mut pos = 8;
        let (mut kinds, mut sequence) = (Vec::new(), Vec::new());
        while pos < png.len() {
            let word = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
            let kind = String::from_utf8(png[pos + 4..pos + 8].to_vec()).unwrap();
            if kind == "fcTL" || kind == "fdAT" {
                sequence.push(word(pos + 8));
            }
            pos += 12 + word(pos) as usize;
            kinds.push(kind);
        }
        assert_eq!(
            kinds.join(" "),
            "IHDR acTL fcTL IDAT fcTL fdAT fcTL fdAT IEND"
        );
        assert_eq!(sequence, [0, 1, 2, 3, 4]);
        assert!(encode_apng(&[(frame(4), 100), (frame(5), 100)]).is_err());
        assert!(encode_apng(&[]).is_err());
    }

    #[test]
    fn headless_png_and_svg_renders_are_valid_compressed_and_deterministic() {
        let (spec, tl) = generate_canonical_v1().unwrap();
        let cfg = RenderConfig {
            width: 800,
            height: 600,
            palette: PaletteKind::RadioLight,
            freeze_at_ms: Some(12_000),
            cursor_freq_hz: Some(spec.hop_to_hz),
            ..RenderConfig::default()
        };

        let fb1 = render_instrument(&tl, cfg).unwrap();
        let fb2 = render_instrument(&tl, cfg).unwrap();
        let png1 = fb1.to_png_bytes();
        let png2 = fb2.to_png_bytes();

        // Valid PNG signature, meaningful LZ77 compression (< 600 KB vs 1.44 MB raw), bit-exact determinism.
        assert_eq!(&png1[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        assert!(
            png1.len() < 600_000,
            "expected compressed PNG, got {} bytes",
            png1.len()
        );
        assert_eq!(sha256_hex(&png1), sha256_hex(&png2));

        // Monochrome mode produces distinct valid compressed PNG.
        let mono_cfg = RenderConfig {
            palette: PaletteKind::Mono,
            ..cfg
        };
        let mono_png = render_instrument(&tl, mono_cfg).unwrap().to_png_bytes();
        assert_eq!(&mono_png[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        assert_ne!(sha256_hex(&png1), sha256_hex(&mono_png));

        // SVG & ASCII preview checks.
        let svg = render_trace_svg(&tl, cfg).unwrap();
        assert!(svg.starts_with("<svg ") && svg.contains("SYNTHETIC"));
        let ascii = render_ascii_preview(&tl, 48, 16, cfg.scale);
        assert!(ascii.contains("GAP"));

        // Opt-in separate text-only Track 2 CSI status strip renders cleanly across all 3 verdicts.
        for verdict in [
            crate::csi::MotionVerdict::ChangeDetected {
                score: 4.5,
                baseline_id: "b1-espectre-mvs",
            },
            crate::csi::MotionVerdict::NoChangeDetected {
                score: 0.4,
                baseline_id: "b1-espectre-mvs",
            },
            crate::csi::MotionVerdict::Abstain(crate::csi::AbstainReason::InsufficientPacketRate),
        ] {
            let strip_cfg = RenderConfig {
                csi_strip: Some(super::CsiStripStatus {
                    source: crate::provenance::SourceKind::Synthetic,
                    qualified: false,
                    verdict,
                }),
                ..cfg
            };
            let strip_png = render_instrument(&tl, strip_cfg).unwrap().to_png_bytes();
            assert_eq!(&strip_png[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        }
    }

    #[test]
    fn small_viewport_320x240_and_auto_scale_do_not_panic() {
        let (_, tl) = generate_canonical_v1().unwrap();
        let cfg = RenderConfig {
            width: 320,
            height: 240,
            scale: super::ScaleBounds {
                min_db: -115.0,
                max_db: -38.0,
                locked: false,
            },
            show_help_overlay: true,
            ..RenderConfig::default()
        };
        let fb = render_instrument(&tl, cfg).unwrap();
        assert_eq!(fb.width, 320);
        assert_eq!(fb.height, 240);
        let png = fb.to_png_bytes();
        assert_eq!(&png[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
    }
}
