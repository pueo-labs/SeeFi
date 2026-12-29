//! Zero-dependency pure-Rust 3D software rasterizer & volumetric compositing engine.
//!
//! Powers SeeFi's four physically grounded 3D visualization modes without GPU drivers,
//! shader toolchains, external 3D crates, or `unsafe` code:
//! - Perspective orbit camera (`yaw`, `pitch`, `distance`, `target`)
//! - Z-buffered Gouraud + studio Lambertian/rim-lit triangle rasterization
//! - Depth-tested semi-transparent architectural surfaces (drywall walls, Fresnel shells)
//! - Depth-tested anti-aliased 3D hairlines, perspective-scaled glowing node beacons,
//!   and additive volumetric Gaussian RF field splatting
//! - Shared anodized studio-metrology chrome, 3D-pinned callouts, and orientation triad.

use core::ops::{Add, Sub};
use std::sync::OnceLock;

use crate::font::measure_text;
use crate::palette::{PaletteKind, PaletteLut, Rgb8, nearest_u8, tokens};
use crate::provenance::SourceKind;
use crate::render::FrameBuffer;

/// 3D right-handed world vector (`X = width/freq`, `Y = depth/time`, `Z = up/power`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vec3 {
    /// Horizontal axis component.
    pub x: f32,
    /// Depth axis component.
    pub y: f32,
    /// Vertical elevation component (Z-up).
    pub z: f32,
}

impl Vec3 {
    /// Construct a new 3D vector.
    #[must_use]
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    /// Zero vector.
    pub const ZERO: Self = Self::new(0.0, 0.0, 0.0);

    /// Scalar multiplication.
    #[inline]
    #[must_use]
    pub fn scale(self, s: f32) -> Self {
        Self::new(self.x * s, self.y * s, self.z * s)
    }

    /// Dot product.
    #[inline]
    #[must_use]
    pub fn dot(self, o: Self) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }

    /// Cross product.
    #[inline]
    #[must_use]
    pub fn cross(self, o: Self) -> Self {
        Self::new(
            self.y * o.z - self.z * o.y,
            self.z * o.x - self.x * o.z,
            self.x * o.y - self.y * o.x,
        )
    }

    /// Squared Euclidean length.
    #[inline]
    #[must_use]
    pub fn len_sq(self) -> f32 {
        self.dot(self)
    }

    /// Euclidean length.
    #[inline]
    #[must_use]
    pub fn len(self) -> f32 {
        self.len_sq().sqrt()
    }

    /// Unit vector (or `ZERO` if degenerate).
    #[inline]
    #[must_use]
    pub fn normalize(self) -> Self {
        let l = self.len();
        if l > 1e-7 {
            self.scale(1.0 / l)
        } else {
            Self::ZERO
        }
    }

    /// Linear interpolation `self * (1 - t) + o * t`.
    #[inline]
    #[must_use]
    pub fn lerp(self, o: Self, t: f32) -> Self {
        Self::new(
            self.x + (o.x - self.x) * t,
            self.y + (o.y - self.y) * t,
            self.z + (o.z - self.z) * t,
        )
    }
}

impl Add for Vec3 {
    type Output = Self;

    #[inline]
    fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }
}

impl Sub for Vec3 {
    type Output = Self;

    #[inline]
    fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }
}

/// Interactive Z-up spherical orbit camera for 3D instrument scenes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OrbitCamera {
    /// World point the camera orbits around.
    pub target: Vec3,
    /// Orbit radius from `target`.
    pub distance: f32,
    /// Horizontal azimuth angle in degrees (`0°` looks from `-Y` toward `+Y`).
    pub yaw_deg: f32,
    /// Vertical elevation angle in degrees (`10°..85°`).
    pub pitch_deg: f32,
    /// Vertical field of view in degrees.
    pub fov_y_deg: f32,
}

impl Default for OrbitCamera {
    fn default() -> Self {
        Self {
            target: Vec3::ZERO,
            distance: 9.2,
            yaw_deg: -36.0,
            pitch_deg: 29.0,
            fov_y_deg: 38.0,
        }
    }
}

/// Precomputed camera orthonormal basis & focal length for fast inner-loop projection.
#[derive(Debug, Clone, Copy)]
pub struct CameraBasis {
    /// Camera eye position in world space.
    pub eye: Vec3,
    /// Camera right axis in world space.
    pub right: Vec3,
    /// Camera screen-up axis in world space.
    pub up: Vec3,
    /// Camera forward look axis in world space.
    pub forward: Vec3,
    /// Focal length in pixels.
    pub focal_px: f32,
    /// Viewport center X in pixels.
    pub cx: f32,
    /// Viewport center Y in pixels.
    pub cy: f32,
}

impl OrbitCamera {
    /// Compute the orthonormal camera basis for a given viewport rectangle.
    #[must_use]
    pub fn basis(self, vp_x: i32, vp_y: i32, vp_w: i32, vp_h: i32) -> CameraBasis {
        let yaw = self.yaw_deg.to_radians();
        let pitch = self.pitch_deg.clamp(-85.0, 88.0).to_radians();
        let cp = pitch.cos();
        let sp = pitch.sin();
        let sy = yaw.sin();
        let cy_ang = yaw.cos();

        // Eye sits at azimuth `yaw` around Z (yaw = 0 -> front at -Y looking +Y; yaw < 0 -> front-left)
        let offset = Vec3::new(
            self.distance * cp * sy,
            -self.distance * cp * cy_ang,
            self.distance * sp,
        );
        let eye = self.target.add(offset);
        let forward = self.target.sub(eye).normalize();
        let world_up = Vec3::new(0.0, 0.0, 1.0);
        let right = forward.cross(world_up).normalize();
        let up = right.cross(forward).normalize();
        let half_fov = (self.fov_y_deg.clamp(15.0, 90.0) * 0.5).to_radians();
        let focal_px = ((vp_h as f32) * 0.5) / half_fov.tan();

        CameraBasis {
            eye,
            right,
            up,
            forward,
            focal_px,
            cx: (vp_x as f32) + (vp_w as f32) * 0.5,
            cy: (vp_y as f32) + (vp_h as f32) * 0.5,
        }
    }
}

impl CameraBasis {
    /// Transform world point into camera space `(x_right, y_up, z_depth)`.
    #[inline]
    #[must_use]
    pub fn to_cam(&self, world: Vec3) -> (f32, f32, f32) {
        let d = world.sub(self.eye);
        (d.dot(self.right), d.dot(self.up), d.dot(self.forward))
    }

    /// Project a world point into screen coordinates `(sx, sy, z_depth)` if in front of near plane.
    #[inline]
    #[must_use]
    pub fn project(&self, world: Vec3) -> Option<(f32, f32, f32)> {
        let (rx, uy, depth) = self.to_cam(world);
        if !depth.is_finite() || depth <= 0.15 || !rx.is_finite() || !uy.is_finite() {
            return None;
        }
        let inv_z = self.focal_px / depth;
        Some((self.cx + rx * inv_z, self.cy - uy * inv_z, depth))
    }

    /// Perspective pixel radius corresponding to a world-space radius at `depth`.
    #[inline]
    #[must_use]
    pub fn screen_radius(&self, world_radius: f32, depth: f32) -> f32 {
        (world_radius * self.focal_px) / depth.max(0.2)
    }
}

/// Queued work below this many pixels is drawn on the calling thread.
const MIN_PARALLEL_COST: i64 = 60_000;
/// More bands than threads, so a busy part of the image is shared out.
const BANDS_PER_THREAD: usize = 4;

/// Threads used for 3D drawing: all cores, up to 8. More adds start-up cost and little speed.
fn raster_threads() -> usize {
    static THREADS: OnceLock<usize> = OnceLock::new();
    *THREADS.get_or_init(|| std::thread::available_parallelism().map_or(1, |n| n.get().min(8)))
}

struct Tri {
    s: [(f32, f32, f32); 3],
    c: [Rgb8; 3],
    inv_area: f32,
    min_x: i32,
    max_x: i32,
    alpha: f32,
    write_z: bool,
}

struct ScalarTri {
    s: [(f32, f32, f32); 3],
    v: [f32; 3],
    palette: PaletteKind,
    inv_area: f32,
    min_x: i32,
    max_x: i32,
    write_z: bool,
}

struct Line {
    x0: f32,
    y0: f32,
    dx: f32,
    dy: f32,
    iza: f32,
    diz: f32,
    steps: i32,
    color: Rgb8,
    alpha: f32,
}

struct Splat {
    sx: f32,
    sy: f32,
    r2_max: f32,
    rgb: [f32; 3],
    iz_test: f32,
}

struct Sphere {
    sx: f32,
    sy: f32,
    px_r: f32,
    x0: i32,
    x1: i32,
    color: Rgb8,
    iz: f32,
}

/// Radial vignette behind the scene.
struct Backdrop {
    cx: f32,
    cy: f32,
    inv_rx: f32,
    inv_ry: f32,
    inner: Rgb8,
    outer: Rgb8,
}

enum Shape {
    Backdrop(Backdrop),
    Tri(Tri),
    ScalarTri(ScalarTri),
    Line(Line),
    Splat(Splat),
    Sphere(Sphere),
}

/// A shape and the rows it may touch (inclusive, inside the viewport).
struct Queued {
    y0: i32,
    y1: i32,
    shape: Shape,
}

fn draw_bands(bands: Vec<Band<'_>>, shapes: &[Queued]) {
    for mut band in bands {
        for q in shapes {
            let (y0, y1) = (q.y0.max(band.y0), q.y1.min(band.y1));
            if y0 > y1 {
                continue;
            }
            match &q.shape {
                Shape::Backdrop(b) => band.backdrop(b, y0, y1),
                Shape::Tri(t) => band.tri(t, q.y0, y0, y1),
                Shape::ScalarTri(t) => band.scalar_tri(t, q.y0, y0, y1),
                Shape::Line(l) => band.line(l),
                Shape::Splat(s) => band.splat(s, y0, y1),
                Shape::Sphere(s) => band.sphere(s, y0, y1),
            }
        }
    }
}

/// Full-width rows `y0..=y1` of the image and depth buffer.
struct Band<'a> {
    y0: i32,
    y1: i32,
    w: usize,
    vp_x0: i32,
    vp_x1: i32,
    rgb: &'a mut [u8],
    zbuf: &'a mut [f32],
}

impl Band<'_> {
    #[inline]
    fn row(&self, y: i32) -> usize {
        ((y - self.y0) as usize) * self.w
    }

    /// Same arithmetic as `FrameBuffer::blend_px`.
    #[inline]
    fn blend(&mut self, pix: usize, c: Rgb8, alpha: f32) {
        if alpha <= 0.003 {
            return;
        }
        let a = alpha.min(1.0);
        let inv = 1.0 - a;
        if let Some(px) = self.rgb.get_mut(pix * 3..pix * 3 + 3) {
            for (d, s) in px.iter_mut().zip([c.r, c.g, c.b]) {
                *d = nearest_u8(f32::from(*d) * inv + f32::from(s) * a);
            }
        }
    }

    fn backdrop(&mut self, b: &Backdrop, y0: i32, y1: i32) {
        let dr = f32::from(b.outer.r) - f32::from(b.inner.r);
        let dg = f32::from(b.outer.g) - f32::from(b.inner.g);
        let db = f32::from(b.outer.b) - f32::from(b.inner.b);
        let r0 = f32::from(b.inner.r) + 0.5;
        let g0 = f32::from(b.inner.g) + 0.5;
        let b0 = f32::from(b.inner.b) + 0.5;
        for py in y0..=y1 {
            let dy = ((py as f32) - b.cy) * b.inv_ry;
            let dy2 = dy * dy;
            let mut dx = ((self.vp_x0 as f32) - b.cx) * b.inv_rx;
            let row = self.row(py);
            for px in self.vp_x0..=self.vp_x1 {
                let t = (dx * dx + dy2).min(1.0);
                let o = (row + px as usize) * 3;
                self.rgb[o] = (r0 + dr * t) as u8;
                self.rgb[o + 1] = (g0 + dg * t) as u8;
                self.rgb[o + 2] = (b0 + db * t) as u8;
                dx += b.inv_rx;
            }
        }
    }

    /// Edge weights are stepped from the triangle's own first row, `top`, not the band's, so
    /// rounding does not depend on where bands start.
    fn tri(&mut self, t: &Tri, top: i32, y0: i32, y1: i32) {
        let [s0, s1, s2] = t.s;
        let [c0, c1, c2] = t.c;
        let (inv_area, min_x, max_x, alpha) = (t.inv_area, t.min_x, t.max_x, t.alpha);
        // Incremental affine edge derivatives (2 adds per pixel instead of full cross products)
        let dw0_dx = (s2.1 - s1.1) * inv_area;
        let dw0_dy = (s1.0 - s2.0) * inv_area;
        let dw1_dx = (s0.1 - s2.1) * inv_area;
        let dw1_dy = (s2.0 - s0.0) * inv_area;

        let start_x = (min_x as f32) + 0.5;
        let start_y = (top as f32) + 0.5;
        let mut w0_row = edge_fn(s1.0, s1.1, s2.0, s2.1, start_x, start_y) * inv_area;
        let mut w1_row = edge_fn(s2.0, s2.1, s0.0, s0.1, start_x, start_y) * inv_area;

        let r0 = f32::from(c0.r);
        let g0 = f32::from(c0.g);
        let b0 = f32::from(c0.b);
        let dr1 = f32::from(c1.r) - r0;
        let dg1 = f32::from(c1.g) - g0;
        let db1 = f32::from(c1.b) - b0;
        let dr2 = f32::from(c2.r) - r0;
        let dg2 = f32::from(c2.g) - g0;
        let db2 = f32::from(c2.b) - b0;
        let iz0 = 1.0 / s0.2.max(0.05);
        let diz1 = 1.0 / s1.2.max(0.05) - iz0;
        let diz2 = 1.0 / s2.2.max(0.05) - iz0;
        for _ in top..y0 {
            w0_row += dw0_dy;
            w1_row += dw1_dy;
        }
        let opaque = alpha >= 0.995;

        if opaque {
            for py in y0..=y1 {
                let row_pix = self.row(py);
                let mut w0 = w0_row;
                let mut w1 = w1_row;
                for px in min_x..=max_x {
                    let w2 = 1.0 - w0 - w1;
                    if w0 >= -1e-4 && w1 >= -1e-4 && w2 >= -1e-4 {
                        let inv_z = iz0 + w1 * diz1 + w2 * diz2;
                        let pix_idx = row_pix + (px as usize);
                        if inv_z > self.zbuf[pix_idx] {
                            if t.write_z {
                                self.zbuf[pix_idx] = inv_z;
                            }
                            let o = pix_idx * 3;
                            self.rgb[o] = (r0 + w1 * dr1 + w2 * dr2 + 0.5).clamp(0.0, 255.0) as u8;
                            self.rgb[o + 1] =
                                (g0 + w1 * dg1 + w2 * dg2 + 0.5).clamp(0.0, 255.0) as u8;
                            self.rgb[o + 2] =
                                (b0 + w1 * db1 + w2 * db2 + 0.5).clamp(0.0, 255.0) as u8;
                        }
                    }
                    w0 += dw0_dx;
                    w1 += dw1_dx;
                }
                w0_row += dw0_dy;
                w1_row += dw1_dy;
            }
        } else {
            let inv_a = 1.0 - alpha;
            for py in y0..=y1 {
                let row_pix = self.row(py);
                let mut w0 = w0_row;
                let mut w1 = w1_row;
                for px in min_x..=max_x {
                    let w2 = 1.0 - w0 - w1;
                    if w0 >= -1e-4 && w1 >= -1e-4 && w2 >= -1e-4 {
                        let inv_z = iz0 + w1 * diz1 + w2 * diz2;
                        let pix_idx = row_pix + (px as usize);
                        if inv_z > self.zbuf[pix_idx] {
                            if t.write_z {
                                self.zbuf[pix_idx] = inv_z;
                            }
                            let r = (r0 + w1 * dr1 + w2 * dr2).clamp(0.0, 255.0);
                            let g = (g0 + w1 * dg1 + w2 * dg2).clamp(0.0, 255.0);
                            let b = (b0 + w1 * db1 + w2 * db2).clamp(0.0, 255.0);
                            let o = pix_idx * 3;
                            self.rgb[o] = (f32::from(self.rgb[o]) * inv_a + r * alpha + 0.5) as u8;
                            self.rgb[o + 1] =
                                (f32::from(self.rgb[o + 1]) * inv_a + g * alpha + 0.5) as u8;
                            self.rgb[o + 2] =
                                (f32::from(self.rgb[o + 2]) * inv_a + b * alpha + 0.5) as u8;
                        }
                    }
                    w0 += dw0_dx;
                    w1 += dw1_dx;
                }
                w0_row += dw0_dy;
                w1_row += dw1_dy;
            }
        }
    }

    /// Rasterize an unlit scalar triangle by perspective-correct interpolation of `v in [0, 1]`
    /// followed by direct LUT evaluation per pixel. Edge weights step from `top` for thread parity.
    fn scalar_tri(&mut self, t: &ScalarTri, top: i32, y0: i32, y1: i32) {
        let [s0, s1, s2] = t.s;
        let [v0, v1, v2] = t.v;
        let (inv_area, min_x, max_x) = (t.inv_area, t.min_x, t.max_x);
        let lut = PaletteLut::cached(t.palette);

        let dw0_dx = (s2.1 - s1.1) * inv_area;
        let dw0_dy = (s1.0 - s2.0) * inv_area;
        let dw1_dx = (s0.1 - s2.1) * inv_area;
        let dw1_dy = (s2.0 - s0.0) * inv_area;

        let start_x = (min_x as f32) + 0.5;
        let start_y = (top as f32) + 0.5;
        let mut w0_row = edge_fn(s1.0, s1.1, s2.0, s2.1, start_x, start_y) * inv_area;
        let mut w1_row = edge_fn(s2.0, s2.1, s0.0, s0.1, start_x, start_y) * inv_area;

        let iz0 = 1.0 / s0.2.max(0.05);
        let iz1 = 1.0 / s1.2.max(0.05);
        let iz2 = 1.0 / s2.2.max(0.05);
        let diz1 = iz1 - iz0;
        let diz2 = iz2 - iz0;

        for _ in top..y0 {
            w0_row += dw0_dy;
            w1_row += dw1_dy;
        }

        let constant = (v0 - v1).abs() <= 1e-6 && (v0 - v2).abs() <= 1e-6;
        if constant {
            let c = lut.sample(v0);
            for py in y0..=y1 {
                let row_pix = self.row(py);
                let mut w0 = w0_row;
                let mut w1 = w1_row;
                for px in min_x..=max_x {
                    let w2 = 1.0 - w0 - w1;
                    if w0 >= -1e-4 && w1 >= -1e-4 && w2 >= -1e-4 {
                        let inv_z = iz0 + w1 * diz1 + w2 * diz2;
                        let pix_idx = row_pix + (px as usize);
                        if inv_z > self.zbuf[pix_idx] {
                            if t.write_z {
                                self.zbuf[pix_idx] = inv_z;
                            }
                            let o = pix_idx * 3;
                            self.rgb[o] = c.r;
                            self.rgb[o + 1] = c.g;
                            self.rgb[o + 2] = c.b;
                        }
                    }
                    w0 += dw0_dx;
                    w1 += dw1_dx;
                }
                w0_row += dw0_dy;
                w1_row += dw1_dy;
            }
        } else {
            let vz0 = v0 * iz0;
            let dvz1 = v1 * iz1 - vz0;
            let dvz2 = v2 * iz2 - vz0;
            for py in y0..=y1 {
                let row_pix = self.row(py);
                let mut w0 = w0_row;
                let mut w1 = w1_row;
                for px in min_x..=max_x {
                    let w2 = 1.0 - w0 - w1;
                    if w0 >= -1e-4 && w1 >= -1e-4 && w2 >= -1e-4 {
                        let inv_z = iz0 + w1 * diz1 + w2 * diz2;
                        let pix_idx = row_pix + (px as usize);
                        if inv_z > self.zbuf[pix_idx] {
                            if t.write_z {
                                self.zbuf[pix_idx] = inv_z;
                            }
                            let v = (vz0 + w1 * dvz1 + w2 * dvz2) / inv_z.max(1e-7);
                            let c = lut.sample(v);
                            let o = pix_idx * 3;
                            self.rgb[o] = c.r;
                            self.rgb[o + 1] = c.g;
                            self.rgb[o + 2] = c.b;
                        }
                    }
                    w0 += dw0_dx;
                    w1 += dw1_dx;
                }
                w0_row += dw0_dy;
                w1_row += dw1_dy;
            }
        }
    }

    fn line(&mut self, l: &Line) {
        let inv_steps = 1.0 / (l.steps as f32);
        for i in 0..=l.steps {
            let t = (i as f32) * inv_steps;
            let fy = l.y0 + l.dy * t;
            let iy = fy.floor() as i32;
            if iy > self.y1 || iy + 1 < self.y0 {
                continue;
            }
            let fx = l.x0 + l.dx * t;
            let inv_z = l.iza + l.diz * t;
            let ix = fx.floor() as i32;
            let frac_x = fx - (ix as f32);
            let frac_y = fy - (iy as f32);
            let samples = [
                (ix, iy, (1.0 - frac_x) * (1.0 - frac_y)),
                (ix + 1, iy, frac_x * (1.0 - frac_y)),
                (ix, iy + 1, (1.0 - frac_x) * frac_y),
                (ix + 1, iy + 1, frac_x * frac_y),
            ];
            for (px, py, cov) in samples {
                if px < self.vp_x0 || px > self.vp_x1 || py < self.y0 || py > self.y1 {
                    continue;
                }
                let pix = self.row(py) + (px as usize);
                if inv_z > self.zbuf[pix] {
                    self.blend(pix, l.color, l.alpha * cov);
                }
            }
        }
    }

    fn splat(&mut self, s: &Splat, y0: i32, y1: i32) {
        let gauss_lut = gaussian_splat_lut();
        let inv_r2_max_255 = 255.0 / s.r2_max.max(1e-4);
        let [cr, cg, cb] = s.rgb;
        for py in y0..=y1 {
            let dy = (py as f32) + 0.5 - s.sy;
            let dy2 = dy * dy;
            if dy2 >= s.r2_max {
                continue;
            }
            let half_x = (s.r2_max - dy2).sqrt();
            let x0 = ((s.sx - half_x).floor() as i32).max(self.vp_x0);
            let x1 = ((s.sx + half_x).ceil() as i32).min(self.vp_x1);
            let row = self.row(py);
            let mut dx = (x0 as f32) + 0.5 - s.sx;
            for px in x0..=x1 {
                let r2 = dx * dx + dy2;
                if r2 < s.r2_max {
                    let pix = row + (px as usize);
                    if s.iz_test > self.zbuf[pix] {
                        let g = gauss_lut[((r2 * inv_r2_max_255) as usize).min(255)];
                        let o = pix * 3;
                        self.rgb[o] = self.rgb[o].saturating_add((cr * g) as u8);
                        self.rgb[o + 1] = self.rgb[o + 1].saturating_add((cg * g) as u8);
                        self.rgb[o + 2] = self.rgb[o + 2].saturating_add((cb * g) as u8);
                    }
                }
                dx += 1.0;
            }
        }
    }

    fn sphere(&mut self, s: &Sphere, y0: i32, y1: i32) {
        for py in y0..=y1 {
            let dy = (py as f32) + 0.5 - s.sy;
            let row = self.row(py);
            for px in s.x0..=s.x1 {
                let dx = (px as f32) + 0.5 - s.sx;
                let cov = (s.px_r + 0.7 - dx.hypot(dy)).clamp(0.0, 1.0);
                if cov <= 0.004 {
                    continue;
                }
                let pix = row + (px as usize);
                if s.iz <= self.zbuf[pix] {
                    continue;
                }
                if cov > 0.5 {
                    self.zbuf[pix] = s.iz;
                }
                // Simple fake-sphere hemisphere lighting in screen space (light upper-left)
                let nx = (dx / s.px_r).clamp(-1.0, 1.0);
                let ny = -(dy / s.px_r).clamp(-1.0, 1.0);
                let nz = (1.0 - nx * nx - ny * ny).max(0.0).sqrt();
                let diff = (nx * -0.45 + ny * 0.55 + nz * 0.70).max(0.0);
                let spec = diff.powi(8) * 0.45;
                let shade = 0.45 + 0.65 * diff;
                let lit = |c: u8| (f32::from(c) * shade + 255.0 * spec).clamp(0.0, 255.0) as u8;
                let c = Rgb8::new(lit(s.color.r), lit(s.color.g), lit(s.color.b));
                self.blend(pix, c, cov);
            }
        }
    }
}

/// Depth-buffered 3D scientific canvas wrapping `FrameBuffer`.
pub struct Canvas3D {
    /// Underlying RGB24 framebuffer. Reach it through [`Canvas3D::fb`], which draws queued shapes.
    fb: FrameBuffer,
    /// Per-pixel screen-space affine reciprocal depth buffer (`1 / z_cam`, `0.0` = far/empty).
    ///
    /// Storing `1 / z` instead of linear `z` makes depth interpolation mathematically exact
    /// across arbitrarily large perspective-projected triangles (zero floor-slab depth warp).
    zbuf: Vec<f32>,
    /// Shapes waiting to be drawn, in draw order.
    queued: Vec<Queued>,
    /// Rough number of pixels the queued shapes touch.
    queued_cost: i64,
    /// Most threads [`Canvas3D::flush`] may use.
    threads: usize,
    /// Active 3D viewport X origin.
    pub vp_x: i32,
    /// Active 3D viewport Y origin.
    pub vp_y: i32,
    /// Active 3D viewport width.
    pub vp_w: i32,
    /// Active 3D viewport height.
    pub vp_h: i32,
    /// Precomputed perspective camera basis.
    pub cam: CameraBasis,
    /// Primary key directional light (normalized).
    pub light_dir: Vec3,
    /// Secondary cool fill directional light (normalized).
    pub fill_dir: Vec3,
}

impl Canvas3D {
    /// Create a new studio-lit 3D canvas with atmospheric dark vignette background.
    #[must_use]
    pub fn new(width: u32, height: u32, palette: PaletteKind, camera: OrbitCamera) -> Self {
        let fb = FrameBuffer::new(width, height, tokens::CHASSIS);
        let status_h = 38;
        let footer_h = 28;
        let vp_x = 0;
        let vp_y = status_h;
        let vp_w = width as i32;
        let vp_h =
            ((height as i32) - status_h - footer_h).clamp(32, (height as i32 - status_h).max(32));

        // Deep atmospheric radial studio vignette inside the 3D cavity
        let cx = (vp_x as f32) + (vp_w as f32) * 0.5;
        let cy = (vp_y as f32) + (vp_h as f32) * 0.48;
        let inv_rx = 1.0 / ((vp_w as f32) * 0.62).max(1.0);
        let inv_ry = 1.0 / ((vp_h as f32) * 0.62).max(1.0);
        let (c_inner, c_outer) = match palette {
            PaletteKind::RadioLight => (Rgb8::new(0x0B, 0x13, 0x20), Rgb8::new(0x04, 0x07, 0x0D)),
            PaletteKind::Mono => (Rgb8::new(0x13, 0x13, 0x13), Rgb8::new(0x07, 0x07, 0x07)),
        };

        let cam = camera.basis(vp_x, vp_y, vp_w, vp_h);
        let zbuf = vec![0.0_f32; (width as usize).saturating_mul(height as usize)];

        let mut canvas = Self {
            fb,
            zbuf,
            queued: Vec::new(),
            queued_cost: 0,
            threads: raster_threads(),
            vp_x,
            vp_y,
            vp_w,
            vp_h,
            cam,
            light_dir: Vec3::new(-0.48, -0.45, 0.75).normalize(),
            fill_dir: Vec3::new(0.65, 0.40, 0.35).normalize(),
        };
        canvas.queue(
            vp_y,
            vp_y + vp_h - 1,
            i64::from(vp_w) * i64::from(vp_h),
            Shape::Backdrop(Backdrop {
                cx,
                cy,
                inv_rx,
                inv_ry,
                inner: c_inner,
                outer: c_outer,
            }),
        );
        canvas
    }

    /// Consume the canvas and return the rendered `FrameBuffer`.
    #[must_use]
    pub fn into_framebuffer(mut self) -> FrameBuffer {
        self.flush();
        self.fb
    }

    /// Draw everything queued so far and return the framebuffer for 2D drawing on top.
    pub fn fb(&mut self) -> &mut FrameBuffer {
        self.flush();
        &mut self.fb
    }

    fn queue(&mut self, y0: i32, y1: i32, cost: i64, shape: Shape) {
        if y0 <= y1 {
            self.queued_cost = self.queued_cost.saturating_add(cost);
            self.queued.push(Queued { y0, y1, shape });
        }
    }

    /// Draw all queued shapes.
    ///
    /// The viewport is cut into horizontal bands. Each band replays every shape that touches it
    /// in the original order, so a pixel sees the same operations whatever the thread count and
    /// the image is bit-identical.
    fn flush(&mut self) {
        if self.queued.is_empty() {
            return;
        }
        let shapes = std::mem::take(&mut self.queued);
        let cost = std::mem::take(&mut self.queued_cost);
        let w = self.fb.width as usize;
        let h = self.vp_h.max(1) as usize;
        let (vp_x0, vp_x1) = (self.vp_x, self.vp_x + self.vp_w - 1);
        let threads = if cost < MIN_PARALLEL_COST {
            1
        } else {
            self.threads.clamp(1, h)
        };
        let band_h = if threads == 1 {
            h
        } else {
            h.div_ceil(threads * BANDS_PER_THREAD)
        };
        let first = self.vp_y as usize * w;
        let mut work: Vec<Vec<Band<'_>>> = (0..threads).map(|_| Vec::new()).collect();
        let rgb = self.fb.rgb[first * 3..(first + h * w) * 3].chunks_mut(band_h * w * 3);
        let depth = self.zbuf[first..first + h * w].chunks_mut(band_h * w);
        for (i, (rgb, zbuf)) in rgb.zip(depth).enumerate() {
            let y0 = self.vp_y + (i * band_h) as i32;
            let rows = (zbuf.len() / w) as i32;
            work[i % threads].push(Band {
                y0,
                y1: y0 + rows - 1,
                w,
                vp_x0,
                vp_x1,
                rgb,
                zbuf,
            });
        }
        let shapes = &shapes;
        std::thread::scope(|scope| {
            let mut work = work.into_iter();
            let own = work.next();
            for bands in work {
                scope.spawn(move || draw_bands(bands, shapes));
            }
            if let Some(bands) = own {
                draw_bands(bands, shapes);
            }
        });
    }

    /// Project a world point onto screen space `(sx, sy, depth)`.
    #[inline]
    #[must_use]
    pub fn project(&self, p: Vec3) -> Option<(f32, f32, f32)> {
        self.cam.project(p)
    }

    /// Rasterize an opaque Z-buffered Gouraud-shaded triangle using pre-projected screen coords.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_tri_projected_lit(
        &mut self,
        p0: Vec3,
        s0: (f32, f32, f32),
        c0: Rgb8,
        p1: Vec3,
        s1: (f32, f32, f32),
        c1: Rgb8,
        p2: Vec3,
        s2: (f32, f32, f32),
        c2: Rgb8,
        ambient: f32,
        diffuse_strength: f32,
    ) {
        let n = (p1 - p0).cross(p2 - p0).normalize();
        let ndl_key = n.dot(self.light_dir).abs();
        let ndl_fill = n.dot(self.fill_dir).abs();
        let shade =
            (ambient + diffuse_strength * (0.76 * ndl_key + 0.24 * ndl_fill)).clamp(0.28, 1.24);

        let sc0 = scale_rgb(c0, shade);
        let sc1 = scale_rgb(c1, shade);
        let sc2 = scale_rgb(c2, shade);

        self.raster_tri_z(s0, sc0, s1, sc1, s2, sc2, 1.0, true);
    }

    /// Rasterize an opaque Z-buffered unlit scalar-mapped triangle using pre-projected screen coords.
    ///
    /// Interpolates the normalized scalar `v in [0, 1]` perspective-correctly across the triangle
    /// and evaluates `PaletteLut` directly per pixel without studio lighting or specular shading.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_tri_projected_scalar(
        &mut self,
        s0: (f32, f32, f32),
        v0: f32,
        s1: (f32, f32, f32),
        v1: f32,
        s2: (f32, f32, f32),
        v2: f32,
        palette: PaletteKind,
    ) {
        let area = edge_fn(s0.0, s0.1, s1.0, s1.1, s2.0, s2.1);
        if !area.is_finite() || area.abs() < 0.05 {
            return;
        }
        let min_x = (s0.0.min(s1.0).min(s2.0).floor() as i32).max(self.vp_x);
        let max_x = (s0.0.max(s1.0).max(s2.0).ceil() as i32).min(self.vp_x + self.vp_w - 1);
        let min_y = (s0.1.min(s1.1).min(s2.1).floor() as i32).max(self.vp_y);
        let max_y = (s0.1.max(s1.1).max(s2.1).ceil() as i32).min(self.vp_y + self.vp_h - 1);
        if min_x > max_x || min_y > max_y {
            return;
        }
        let cost = i64::from(max_x - min_x + 1) * i64::from(max_y - min_y + 1);
        self.queue(
            min_y,
            max_y,
            cost,
            Shape::ScalarTri(ScalarTri {
                s: [s0, s1, s2],
                v: [v0.clamp(0.0, 1.0), v1.clamp(0.0, 1.0), v2.clamp(0.0, 1.0)],
                palette,
                inv_area: 1.0 / area,
                min_x,
                max_x,
                write_z: true,
            }),
        );
    }

    /// Rasterize an opaque Z-buffered Gouraud-shaded triangle with studio Lambertian lighting.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_tri_lit(
        &mut self,
        p0: Vec3,
        c0: Rgb8,
        p1: Vec3,
        c1: Rgb8,
        p2: Vec3,
        c2: Rgb8,
        ambient: f32,
        diffuse_strength: f32,
    ) {
        let (Some(s0), Some(s1), Some(s2)) = (
            self.cam.project(p0),
            self.cam.project(p1),
            self.cam.project(p2),
        ) else {
            return;
        };
        self.draw_tri_projected_lit(
            p0,
            s0,
            c0,
            p1,
            s1,
            c1,
            p2,
            s2,
            c2,
            ambient,
            diffuse_strength,
        );
    }

    /// Rasterize an opaque Z-buffered quad projecting its 4 corners once.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_quad_lit(
        &mut self,
        p0: Vec3,
        c0: Rgb8,
        p1: Vec3,
        c1: Rgb8,
        p2: Vec3,
        c2: Rgb8,
        p3: Vec3,
        c3: Rgb8,
        ambient: f32,
        diffuse_strength: f32,
    ) {
        let (Some(s0), Some(s1), Some(s2), Some(s3)) = (
            self.cam.project(p0),
            self.cam.project(p1),
            self.cam.project(p2),
            self.cam.project(p3),
        ) else {
            return;
        };
        self.draw_tri_projected_lit(
            p0,
            s0,
            c0,
            p1,
            s1,
            c1,
            p2,
            s2,
            c2,
            ambient,
            diffuse_strength,
        );
        self.draw_tri_projected_lit(
            p0,
            s0,
            c0,
            p2,
            s2,
            c2,
            p3,
            s3,
            c3,
            ambient,
            diffuse_strength,
        );
    }

    /// Rasterize a depth-tested semi-transparent Gouraud-colored quad (does NOT write Z-buffer).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_quad_alpha_gouraud(
        &mut self,
        s0: (f32, f32, f32),
        c0: Rgb8,
        s1: (f32, f32, f32),
        c1: Rgb8,
        s2: (f32, f32, f32),
        c2: Rgb8,
        s3: (f32, f32, f32),
        c3: Rgb8,
        alpha: f32,
    ) {
        self.raster_tri_z(s0, c0, s1, c1, s2, c2, alpha, false);
        self.raster_tri_z(s0, c0, s2, c2, s3, c3, alpha, false);
    }

    /// Rasterize a depth-tested semi-transparent quad (does NOT write Z-buffer).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_quad_alpha(
        &mut self,
        p0: Vec3,
        p1: Vec3,
        p2: Vec3,
        p3: Vec3,
        color: Rgb8,
        alpha: f32,
    ) {
        if let (Some(s0), Some(s1), Some(s2), Some(s3)) = (
            self.cam.project(p0),
            self.cam.project(p1),
            self.cam.project(p2),
            self.cam.project(p3),
        ) {
            self.raster_tri_z(s0, color, s1, color, s2, color, alpha, false);
            self.raster_tri_z(s0, color, s2, color, s3, color, alpha, false);
        }
    }

    /// Queue a Z-buffered triangle (opaque or alpha blended).
    #[allow(clippy::too_many_arguments)]
    fn raster_tri_z(
        &mut self,
        s0: (f32, f32, f32),
        c0: Rgb8,
        s1: (f32, f32, f32),
        c1: Rgb8,
        s2: (f32, f32, f32),
        c2: Rgb8,
        alpha: f32,
        write_z: bool,
    ) {
        let area = edge_fn(s0.0, s0.1, s1.0, s1.1, s2.0, s2.1);
        if !area.is_finite() || area.abs() < 0.05 {
            return;
        }
        let min_x = (s0.0.min(s1.0).min(s2.0).floor() as i32).max(self.vp_x);
        let max_x = (s0.0.max(s1.0).max(s2.0).ceil() as i32).min(self.vp_x + self.vp_w - 1);
        let min_y = (s0.1.min(s1.1).min(s2.1).floor() as i32).max(self.vp_y);
        let max_y = (s0.1.max(s1.1).max(s2.1).ceil() as i32).min(self.vp_y + self.vp_h - 1);
        if min_x > max_x || min_y > max_y {
            return;
        }
        let cost = i64::from(max_x - min_x + 1) * i64::from(max_y - min_y + 1);
        self.queue(
            min_y,
            max_y,
            cost,
            Shape::Tri(Tri {
                s: [s0, s1, s2],
                c: [c0, c1, c2],
                inv_area: 1.0 / area,
                min_x,
                max_x,
                alpha,
                write_z,
            }),
        );
    }

    /// Draw a depth-tested anti-aliased 3D line segment with configurable Z bias.
    pub fn draw_line_3d(&mut self, a: Vec3, b: Vec3, color: Rgb8, alpha: f32, z_bias: f32) {
        let (Some(sa), Some(sb)) = (self.cam.project(a), self.cam.project(b)) else {
            return;
        };
        let iza_full = 1.0 / (sa.2 - z_bias).max(0.05);
        let izb_full = 1.0 / (sb.2 - z_bias).max(0.05);

        let Some((t0, t1)) = clip_line_2d(
            (sa.0, sa.1),
            (sb.0, sb.1),
            (
                (self.vp_x - 2) as f32,
                (self.vp_y - 2) as f32,
                (self.vp_x + self.vp_w + 1) as f32,
                (self.vp_y + self.vp_h + 1) as f32,
            ),
        ) else {
            return;
        };
        let x0 = sa.0 + (sb.0 - sa.0) * t0;
        let y0 = sa.1 + (sb.1 - sa.1) * t0;
        let x1 = sa.0 + (sb.0 - sa.0) * t1;
        let y1 = sa.1 + (sb.1 - sa.1) * t1;
        let iza = iza_full + (izb_full - iza_full) * t0;
        let izb = iza_full + (izb_full - iza_full) * t1;

        let dx = x1 - x0;
        let dy = y1 - y0;
        let steps = (dx.abs().max(dy.abs()).ceil().clamp(1.0, 4096.0)) as i32;
        let y_min = (y0.min(y1).floor() as i32).max(self.vp_y);
        let y_max = (y0.max(y1).floor() as i32 + 1).min(self.vp_y + self.vp_h - 1);
        self.queue(
            y_min,
            y_max,
            i64::from(steps) * 4,
            Shape::Line(Line {
                x0,
                y0,
                dx,
                dy,
                iza,
                diz: izb - iza,
                steps,
                color,
                alpha,
            }),
        );
    }

    /// Draw a slightly thicker (2 px) glowing depth-tested 3D line for key trajectories & rays.
    pub fn draw_line_3d_thick(&mut self, a: Vec3, b: Vec3, color: Rgb8, alpha: f32, z_bias: f32) {
        self.draw_line_3d(a, b, color, alpha, z_bias);
        // Subtle parallel offset for 1.6px perceived stroke weight
        let perp = Vec3::new(0.0, 0.0, 0.008);
        self.draw_line_3d(a.add(perp), b.add(perp), color, alpha * 0.55, z_bias);
    }

    /// Draw a depth-tested additive Gaussian volumetric splat using a 256-entry precomputed LUT.
    pub fn draw_volumetric_splat(
        &mut self,
        center: Vec3,
        world_radius: f32,
        color: Rgb8,
        intensity: f32,
    ) {
        if intensity <= 0.004 {
            return;
        }
        let Some((sx, sy, depth)) = self.cam.project(center) else {
            return;
        };
        let px_r = self.cam.screen_radius(world_radius, depth).clamp(1.5, 84.0);
        let r_i = px_r.ceil() as i32;
        let y0 = (sy.floor() as i32 - r_i).max(self.vp_y);
        let y1 = (sy.ceil() as i32 + r_i).min(self.vp_y + self.vp_h - 1);
        if y0 > y1 {
            return;
        }

        self.queue(
            y0,
            y1,
            i64::from(y1 - y0 + 1).pow(2),
            Shape::Splat(Splat {
                sx,
                sy,
                r2_max: px_r * px_r,
                rgb: [
                    f32::from(color.r) * intensity,
                    f32::from(color.g) * intensity,
                    f32::from(color.b) * intensity,
                ],
                iz_test: 1.0 / (depth - 0.12).max(0.05),
            }),
        );
    }

    /// Draw a perspective-scaled depth-tested 3D sphere beacon with specular studio shading & halo.
    pub fn draw_sphere_3d(
        &mut self,
        center: Vec3,
        world_radius: f32,
        color: Rgb8,
        halo_intensity: f32,
    ) {
        if halo_intensity > 0.01 {
            self.draw_volumetric_splat(center, world_radius * 3.8, color, halo_intensity);
        }
        let Some((sx, sy, depth)) = self.cam.project(center) else {
            return;
        };
        let px_r = self.cam.screen_radius(world_radius, depth).clamp(2.2, 26.0);
        let r_i = (px_r + 1.5).ceil() as i32;
        let x0 = (sx.floor() as i32 - r_i).max(self.vp_x);
        let x1 = (sx.ceil() as i32 + r_i).min(self.vp_x + self.vp_w - 1);
        let y0 = (sy.floor() as i32 - r_i).max(self.vp_y);
        let y1 = (sy.ceil() as i32 + r_i).min(self.vp_y + self.vp_h - 1);
        self.queue(
            y0,
            y1,
            i64::from(y1 - y0 + 1).pow(2) * 4,
            Shape::Sphere(Sphere {
                sx,
                sy,
                px_r,
                x0,
                x1,
                color,
                iz: 1.0 / (depth - 0.04).max(0.05),
            }),
        );
    }

    /// Draw a clean architectural 3D room shell (`[0..rx] x [0..ry] x [0..rz]`) centered at origin.
    pub fn draw_room_shell(&mut self, room_w: f32, room_d: f32, room_h: f32, palette: PaletteKind) {
        let hx = room_w * 0.5;
        let hy = room_d * 0.5;
        let (grid_c, border_c, floor_c, wall_c) = match palette {
            PaletteKind::RadioLight => (
                Rgb8::new(0x28, 0x3A, 0x52),
                Rgb8::new(0x45, 0x5C, 0x78),
                Rgb8::new(0x0B, 0x12, 0x1D),
                Rgb8::new(0x24, 0x35, 0x4A),
            ),
            PaletteKind::Mono => (
                Rgb8::new(0x32, 0x32, 0x32),
                Rgb8::new(0x58, 0x58, 0x58),
                Rgb8::new(0x10, 0x10, 0x10),
                Rgb8::new(0x38, 0x38, 0x38),
            ),
        };

        // Subtle recessed floor slab
        let f0 = Vec3::new(-hx, -hy, 0.0);
        let f1 = Vec3::new(hx, -hy, 0.0);
        let f2 = Vec3::new(hx, hy, 0.0);
        let f3 = Vec3::new(-hx, hy, 0.0);
        self.draw_quad_lit(
            f0, floor_c, f1, floor_c, f2, floor_c, f3, floor_c, 0.92, 0.08,
        );

        // 1-meter architectural floor grid (exact borders even for fractional room sizes)
        let mut x = -hx + 1.0;
        while x < hx - 0.05 {
            self.draw_line_3d(
                Vec3::new(x, -hy, 0.002),
                Vec3::new(x, hy, 0.002),
                grid_c,
                0.42,
                0.015,
            );
            x += 1.0;
        }
        let mut y = -hy + 1.0;
        while y < hy - 0.05 {
            self.draw_line_3d(
                Vec3::new(-hx, y, 0.002),
                Vec3::new(hx, y, 0.002),
                grid_c,
                0.42,
                0.015,
            );
            y += 1.0;
        }
        for (a, b) in [(f0, f1), (f1, f2), (f2, f3), (f3, f0)] {
            self.draw_line_3d(
                Vec3::new(a.x, a.y, 0.002),
                Vec3::new(b.x, b.y, 0.002),
                border_c,
                0.80,
                0.015,
            );
        }

        // Translucent back architectural walls (Y = +hy and X = -hx or +hx based on camera side)
        let c0 = Vec3::new(-hx, -hy, room_h);
        let c1 = Vec3::new(hx, -hy, room_h);
        let c2 = Vec3::new(hx, hy, room_h);
        let c3 = Vec3::new(-hx, hy, room_h);

        self.draw_quad_alpha(f3, f2, c2, c3, wall_c, 0.14);
        if self.cam.eye.x < 0.0 {
            self.draw_quad_alpha(f1, f2, c2, c1, wall_c, 0.10);
        } else {
            self.draw_quad_alpha(f0, f3, c3, c0, wall_c, 0.10);
        }

        // Crisp vertical corners & upper ceiling perimeter wireframe
        for (bot, top) in [(f0, c0), (f1, c1), (f2, c2), (f3, c3)] {
            self.draw_line_3d(bot, top, border_c, 0.50, 0.015);
        }
        for (a, b) in [(c0, c1), (c1, c2), (c2, c3), (c3, c0)] {
            self.draw_line_3d(a, b, border_c, 0.36, 0.015);
        }
    }

    /// Draw a crisp 3D-pinned floating callout tag with leader line & glass-dark rounded badge.
    pub fn draw_3d_callout(
        &mut self,
        world_anchor: Vec3,
        offset_px: (f32, f32),
        title: &str,
        subtitle: Option<&str>,
        accent: Rgb8,
    ) {
        let Some((ax, ay, _)) = self.cam.project(world_anchor) else {
            return;
        };
        if ax < (self.vp_x as f32) + 8.0
            || ax > ((self.vp_x + self.vp_w) as f32) - 8.0
            || ay < (self.vp_y as f32) + 8.0
            || ay > ((self.vp_y + self.vp_h) as f32) - 8.0
        {
            return;
        }

        let w1 = measure_text(title, 9.8);
        let w2 = subtitle.map_or(0.0, |s| measure_text(s, 8.6));
        let card_w = (w1.max(w2) + 20.0).round() as i32;
        let card_h = if subtitle.is_some() { 32 } else { 20 };

        let lo_x = (self.vp_x + 8) as f32;
        let hi_x = ((self.vp_x + self.vp_w - card_w - 86) as f32).max(lo_x);
        let lo_y = (self.vp_y + 8) as f32;
        let hi_y = ((self.vp_y + self.vp_h - card_h - 8) as f32).max(lo_y);
        let lx = (ax + offset_px.0).clamp(lo_x, hi_x);
        let ly = (ay + offset_px.1).clamp(lo_y, hi_y);
        let card_x = lx.round() as i32;
        let card_y = ly.round() as i32;

        // Leader line from world anchor to nearest card edge
        let attach_x = if (card_x as f32) > ax {
            card_x as f32
        } else if ((card_x + card_w) as f32) < ax {
            (card_x + card_w) as f32
        } else {
            ax
        };
        let attach_y = (card_y as f32) + (card_h as f32) * 0.5;
        self.fb()
            .draw_line_aa(ax, ay, attach_x, attach_y, 1.1, accent, 0.72);
        self.fb().fill_circle_aa(ax, ay, 3.0, accent, 0.95);
        self.fb()
            .fill_circle_aa(ax, ay, 1.3, tokens::CLIPPED_PEAK, 0.95);

        self.fb().fill_rounded_rect_aa(
            card_x,
            card_y,
            card_w,
            card_h,
            4.0,
            Rgb8::new(0x0E, 0x13, 0x1B),
            0.88,
            Some((Rgb8::new(0x36, 0x45, 0x59), 0.88)),
        );
        self.fb()
            .fill_rect(card_x + 1, card_y + 3, 2, card_h - 6, accent);
        self.fb().draw_text_aa(
            (card_x + 9) as f32,
            (card_y + 5) as f32,
            title,
            9.8,
            1.2,
            tokens::TEXT_PRIMARY,
            0.97,
        );
        if let Some(sub) = subtitle {
            self.fb().draw_text_aa(
                (card_x + 9) as f32,
                (card_y + 18) as f32,
                sub,
                8.6,
                1.05,
                tokens::TEXT_MUTED,
                0.92,
            );
        }
    }

    /// Draw the unified SeeFi anodized 3D header bar, footer telemetry strip, and calibrated colorbar.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_studio_chrome(
        &mut self,
        source: SourceKind,
        mode_badge: &str,
        telemetry: &str,
        footer_left: &str,
        footer_right: &str,
        palette: PaletteKind,
        colorbar_title: &str,
        colorbar_ticks: &[&str; 5],
    ) {
        let w = self.fb.width as i32;
        let h = self.fb.height as i32;
        let status_h = 38;
        let footer_h = 28;
        let footer_y = h - footer_h;

        let (bezel, accent, prov_fill, prov_border, mode_fill) = match palette {
            PaletteKind::RadioLight => (
                Rgb8::new(0x28, 0x31, 0x3E),
                tokens::AMBER_ACCENT,
                Rgb8::new(0x18, 0x28, 0x36),
                Rgb8::new(0x36, 0x57, 0x70),
                Rgb8::new(0x2D, 0x23, 0x13),
            ),
            PaletteKind::Mono => (
                Rgb8::new(0x32, 0x32, 0x32),
                tokens::TEXT_PRIMARY,
                Rgb8::new(0x24, 0x24, 0x24),
                Rgb8::new(0x50, 0x50, 0x50),
                Rgb8::new(0x2C, 0x2C, 0x2C),
            ),
        };

        // Top anodized bar
        for y in 0..status_h {
            let t = (y as f32) / ((status_h - 1).max(1) as f32);
            let r = (28.0 - 7.0 * t).round() as u8;
            let g = (33.0 - 8.0 * t).round() as u8;
            let b = (40.0 - 9.0 * t).round() as u8;
            self.fb().hline(0, w - 1, y, Rgb8::new(r, g, b));
        }
        self.fb().hline(0, w - 1, 0, Rgb8::new(0x2A, 0x32, 0x3F));
        self.fb().hline(0, w - 1, status_h - 1, bezel);

        let mut cur_x = 14.0_f32;
        if w >= 920 {
            self.fb().draw_text_aa(
                cur_x,
                13.0,
                "SEEFI 3D",
                11.2,
                1.45,
                tokens::TEXT_PRIMARY,
                0.96,
            );
            cur_x += measure_text("SEEFI 3D", 11.2) + 10.0;
            self.fb()
                .vline_alpha(cur_x as i32, 11, 27, tokens::TEXT_MUTED, 0.30);
            cur_x += 11.0;
        }

        // Provenance pill
        let prov = source.badge();
        let prov_w = (measure_text(prov, 10.0) + 16.0).round() as i32;
        self.fb().fill_rounded_rect_aa(
            cur_x as i32,
            8,
            prov_w,
            22,
            4.5,
            prov_fill,
            0.95,
            Some((prov_border, 0.90)),
        );
        self.fb().draw_text_aa(
            cur_x + 8.0,
            14.0,
            prov,
            10.0,
            1.25,
            tokens::TEXT_PRIMARY,
            0.98,
        );
        cur_x += (prov_w as f32) + 8.0;

        // Mode pill
        let mode_w = (measure_text(mode_badge, 10.0) + 16.0).round() as i32;
        self.fb().fill_rounded_rect_aa(
            cur_x as i32,
            8,
            mode_w,
            22,
            4.5,
            mode_fill,
            0.95,
            Some((accent, 0.90)),
        );
        self.fb()
            .draw_text_aa(cur_x + 8.0, 14.0, mode_badge, 10.0, 1.25, accent, 0.98);
        cur_x += (mode_w as f32) + 12.0;

        // Right controls pill
        let ctrl_lbl = "[1-7] MODES  ·  DRAG ORBIT";
        let ctrl_w = (measure_text(ctrl_lbl, 9.2) + 16.0).round() as i32;
        let ctrl_x = w - 12 - ctrl_w;
        if (cur_x + measure_text(telemetry, 10.0) + 16.0) < (ctrl_x as f32) {
            self.fb()
                .draw_text_aa(cur_x, 14.0, telemetry, 10.0, 1.15, tokens::TEXT_MUTED, 0.95);
        }
        if ctrl_x > (cur_x as i32) + 8 {
            self.fb().fill_rounded_rect_aa(
                ctrl_x,
                8,
                ctrl_w,
                22,
                4.5,
                Rgb8::new(0x1D, 0x23, 0x2D),
                0.95,
                Some((bezel, 0.90)),
            );
            self.fb().draw_text_aa(
                (ctrl_x as f32) + 8.0,
                14.4,
                ctrl_lbl,
                9.2,
                1.10,
                tokens::TEXT_MUTED,
                0.94,
            );
        }

        // Right-margin calibrated vertical Oklab colorbar
        let cbar_w = 13;
        let max_cbar_h = (self.vp_h - 48).max(48) as f32;
        let cbar_h = ((self.vp_h as f32) * 0.56)
            .round()
            .clamp(48.0, max_cbar_h.min(420.0)) as i32;
        let cbar_x = w - 72;
        let cbar_y = self.vp_y + (self.vp_h - cbar_h) / 2;
        let lut = PaletteLut::cached(palette);

        self.fb().fill_rounded_rect_aa(
            cbar_x - 10,
            cbar_y - 24,
            72,
            cbar_h + 36,
            6.0,
            Rgb8::new(0x0D, 0x12, 0x1A),
            0.76,
            Some((bezel, 0.72)),
        );
        self.fb().draw_text_aa(
            (cbar_x - 2) as f32,
            (cbar_y - 16) as f32,
            colorbar_title,
            8.5,
            1.05,
            tokens::TEXT_MUTED,
            0.88,
        );
        for dy in 0..cbar_h {
            let v = 1.0 - (dy as f32) / ((cbar_h - 1).max(1) as f32);
            let c = lut.sample(v);
            self.fb().hline(cbar_x, cbar_x + cbar_w - 1, cbar_y + dy, c);
        }
        self.fb()
            .stroke_rect(cbar_x - 1, cbar_y - 1, cbar_w + 2, cbar_h + 2, bezel);
        for (idx, lbl) in colorbar_ticks.iter().enumerate() {
            let frac = (idx as f32) / 4.0;
            let ty = cbar_y + (frac * ((cbar_h - 1) as f32)).round() as i32;
            self.fb().hline(
                cbar_x + cbar_w + 1,
                cbar_x + cbar_w + 4,
                ty,
                tokens::TEXT_MUTED,
            );
            self.fb().draw_text_aa(
                (cbar_x + cbar_w + 7) as f32,
                (ty as f32 - 4.5).clamp(cbar_y as f32, (cbar_y + cbar_h - 9) as f32),
                lbl,
                9.0,
                1.08,
                tokens::TEXT_MUTED,
                0.92,
            );
        }

        // Bottom anodized footer bar (hide right tagline on narrow viewports so text never collides)
        self.fb()
            .fill_rect(0, footer_y, w, footer_h, tokens::BAR_BG);
        self.fb().hline(0, w - 1, footer_y, bezel);
        self.fb().draw_text_aa(
            14.0,
            (footer_y + 9) as f32,
            footer_left,
            9.5,
            1.12,
            tokens::TEXT_MUTED,
            0.94,
        );
        let left_w = measure_text(footer_left, 9.5);
        let right_w = measure_text(footer_right, 9.5);
        if 14.0 + left_w + 18.0 + right_w < (w - 14) as f32 {
            self.fb().draw_text_right_aa(
                (w - 14) as f32,
                (footer_y + 9) as f32,
                footer_right,
                9.5,
                1.12,
                tokens::TEXT_MUTED,
                0.82,
            );
        }
    }

    /// Draw a compact bottom-left 3D orientation triad gizmo (`X / Y / Z`).
    pub fn draw_axis_gizmo(&mut self, labels: (&str, &str, &str), palette: PaletteKind) {
        let box_x = 14;
        let box_y = self.vp_y + self.vp_h - 86;
        let box_w = 112;
        let box_h = 74;
        self.fb().fill_rounded_rect_aa(
            box_x,
            box_y,
            box_w,
            box_h,
            6.0,
            Rgb8::new(0x0C, 0x11, 0x19),
            0.78,
            Some((Rgb8::new(0x28, 0x31, 0x3E), 0.72)),
        );

        let origin_x = (box_x + 42) as f32;
        let origin_y = (box_y + 44) as f32;
        let arm = 22.0_f32;

        let axes = [
            (
                Vec3::new(1.0, 0.0, 0.0),
                labels.0,
                if palette == PaletteKind::Mono {
                    Rgb8::new(0xD0, 0xD0, 0xD0)
                } else {
                    tokens::AMBER_ACCENT
                },
                (5.0_f32, -3.0_f32),
            ),
            (
                Vec3::new(0.0, 1.0, 0.0),
                labels.1,
                if palette == PaletteKind::Mono {
                    Rgb8::new(0xA8, 0xA8, 0xA8)
                } else {
                    Rgb8::new(0x52, 0xB8, 0xC8)
                },
                (-28.0_f32, -5.0_f32),
            ),
            (
                Vec3::new(0.0, 0.0, 1.0),
                labels.2,
                tokens::TEXT_PRIMARY,
                (5.0_f32, -8.0_f32),
            ),
        ];

        for (dir, lbl, col, (ox, oy)) in axes {
            let sx = dir.dot(self.cam.right) * arm;
            let sy = -dir.dot(self.cam.up) * arm;
            self.fb().draw_line_aa(
                origin_x,
                origin_y,
                origin_x + sx,
                origin_y + sy,
                1.5,
                col,
                0.92,
            );
            self.fb().draw_text_aa(
                origin_x + sx + ox,
                origin_y + sy + oy,
                lbl,
                8.2,
                1.08,
                col,
                0.94,
            );
        }
        self.fb()
            .fill_circle_aa(origin_x, origin_y, 2.3, tokens::TEXT_PRIMARY, 0.92);
    }
}

/// Precomputed 256-entry Gaussian kernel `exp(-u / (2 * 0.42^2))` for `u = r^2 / r_max^2 in [0, 1]`.
fn gaussian_splat_lut() -> &'static [f32; 256] {
    static LUT: OnceLock<[f32; 256]> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut table = [0.0_f32; 256];
        let inv_2s2 = 1.0 / (2.0 * 0.42_f32 * 0.42_f32);
        for (i, slot) in table.iter_mut().enumerate() {
            let u = (i as f32) / 255.0;
            *slot = (-u * inv_2s2).exp();
        }
        table
    })
}

#[inline]
fn edge_fn(ax: f32, ay: f32, bx: f32, by: f32, px: f32, py: f32) -> f32 {
    (px - ax) * (by - ay) - (py - ay) * (bx - ax)
}

/// Draw the floating anodized 6-mode interactive bottom dock for `seefi-ui` and return
/// the exact `(x, y, w, h)` click hit-boxes for modes `1..=6`.
/// Draw a floating translucent HUD toast notification pill (top-center) for tactile UX feedback.
pub fn draw_hud_toast(fb: &mut FrameBuffer, message: &str, alpha: f32, palette: PaletteKind) {
    let a = alpha.clamp(0.0, 1.0);
    if a <= 0.02 || message.is_empty() {
        return;
    }
    let w = fb.width as i32;
    let font_sz = 10.2;
    let pad_x = 14.0;
    let pill_w = ((measure_text(message, font_sz) + pad_x * 2.0).round() as i32).min(w - 24);
    let pill_h = 26;
    let x = ((w - pill_w) / 2).max(12);
    let y = 46;
    let accent = match palette {
        PaletteKind::RadioLight => tokens::AMBER_ACCENT,
        PaletteKind::Mono => tokens::TEXT_PRIMARY,
    };
    fb.fill_rounded_rect_aa(
        x,
        y,
        pill_w,
        pill_h,
        6.0,
        Rgb8::new(0x0D, 0x13, 0x1D),
        0.90 * a,
        Some((accent, 0.90 * a)),
    );
    fb.draw_text_aa(
        (x as f32) + pad_x,
        (y as f32) + 8.0,
        message,
        font_sz,
        1.22,
        tokens::TEXT_PRIMARY,
        0.98 * a,
    );
}

/// Draw the interactive clickable 7-mode bottom navigation dock across all 2D & 3D modes.
pub fn draw_mode_dock(
    fb: &mut FrameBuffer,
    active_index: usize,
    palette: PaletteKind,
) -> [(i32, i32, i32, i32); 7] {
    const LABELS_FULL: [&str; 7] = [
        "[1] 2D SPEC",
        "[2] 3D TERRAIN",
        "[3] 3D RTI",
        "[4] 3D EMITTERS",
        "[5] 3D FRESNEL",
        "[6] 3D HOLO",
        "[7] 3D RADAR",
    ];
    const LABELS_COMPACT: [&str; 7] = [
        "1 SPEC", "2 TRN", "3 RTI", "4 LOC", "5 FRN", "6 HOLO", "7 RDR",
    ];

    let w = fb.width as i32;
    let h = fb.height as i32;
    let compact = w < 1060;
    let labels = if compact {
        &LABELS_COMPACT
    } else {
        &LABELS_FULL
    };
    let font_sz = if compact { 8.3 } else { 9.2 };
    let pad_x = if compact { 6.5 } else { 10.0 };
    let gap = if compact { 4 } else { 5 };
    let pill_h = 22;
    let mut widths = [0i32; 7];
    let mut total_w = 0i32;
    for (i, &lbl) in labels.iter().enumerate() {
        let pw = (measure_text(lbl, font_sz) + pad_x * 2.0).round() as i32;
        widths[i] = pw;
        total_w += pw;
    }
    total_w += gap * 6;

    let dock_pad = 6;
    let dock_w = total_w + dock_pad * 2;
    let dock_h = pill_h + dock_pad * 2;
    let min_x = if w >= 560 { 134 } else { 8 };
    let max_x = (w - dock_w - 8).max(8);
    let dock_x = ((w - dock_w) / 2).clamp(min_x.min(max_x), max_x);
    let dock_y = (h - 28 - dock_h - 8).max(46);

    let (accent, active_fill, idle_fill, border_col) = match palette {
        PaletteKind::RadioLight => (
            tokens::AMBER_ACCENT,
            Rgb8::new(0x2D, 0x23, 0x13),
            Rgb8::new(0x13, 0x1A, 0x24),
            Rgb8::new(0x2E, 0x3B, 0x4E),
        ),
        PaletteKind::Mono => (
            tokens::TEXT_PRIMARY,
            Rgb8::new(0x30, 0x30, 0x30),
            Rgb8::new(0x16, 0x16, 0x16),
            Rgb8::new(0x52, 0x52, 0x52),
        ),
    };

    // Frosted outer dock capsule
    fb.fill_rounded_rect_aa(
        dock_x,
        dock_y,
        dock_w,
        dock_h,
        7.0,
        Rgb8::new(0x0B, 0x10, 0x17),
        0.86,
        Some((border_col, 0.85)),
    );

    let mut rects = [(0i32, 0i32, 0i32, 0i32); 7];
    let mut cx = dock_x + dock_pad;
    let py = dock_y + dock_pad;
    for (i, &lbl) in labels.iter().enumerate() {
        let pw = widths[i];
        let active = i == active_index;
        fb.fill_rounded_rect_aa(
            cx,
            py,
            pw,
            pill_h,
            4.5,
            if active { active_fill } else { idle_fill },
            0.94,
            Some((if active { accent } else { border_col }, 0.88)),
        );
        fb.draw_text_aa(
            (cx as f32) + pad_x,
            (py as f32) + 6.5,
            lbl,
            font_sz,
            if active { 1.25 } else { 1.08 },
            if active { accent } else { tokens::TEXT_MUTED },
            if active { 0.98 } else { 0.92 },
        );
        rects[i] = (cx, py, pw, pill_h);
        cx += pw + gap;
    }
    rects
}

/// Draw the universal keyboard & mouse control overlay across all seven 2D and 3D workstation modes.
pub fn draw_universal_help_overlay(fb: &mut FrameBuffer, mode_index: usize, palette: PaletteKind) {
    let w = fb.width as i32;
    let h = fb.height as i32;
    let card_w = 580.min(w - 40);
    let card_h = 342.min(h - 90);
    let x = (w - card_w) / 2;
    let y = (h - card_h) / 2;

    let (accent, border_col) = match palette {
        PaletteKind::RadioLight => (tokens::AMBER_ACCENT, Rgb8::new(0x38, 0x4A, 0x62)),
        PaletteKind::Mono => (tokens::TEXT_PRIMARY, Rgb8::new(0x64, 0x64, 0x64)),
    };

    fb.fill_rounded_rect_aa(
        x,
        y,
        card_w,
        card_h,
        8.0,
        Rgb8::new(0x0B, 0x11, 0x1A),
        0.93,
        Some((border_col, 0.92)),
    );
    fb.fill_rect(x + 1, y + 6, 3, card_h - 12, accent);
    fb.draw_text_aa(
        (x + 18) as f32,
        (y + 16) as f32,
        "SEEFI 2D + 3D WORKSTATION CONTROLS (7 MODES)",
        12.0,
        1.40,
        accent,
        0.98,
    );
    fb.hline(x + 16, x + card_w - 16, y + 36, border_col);

    let mode_note = match mode_index {
        1 => "Mode 2: [V] Studio/Calibrated · CLICK inspect exact bin",
        2 => "Mode 3: [V] 2D · [L] beams · [X] speed · [R] restart demo",
        5 => "Sweep 3D Wi-Fi Holography ASM focus depth R (1.10 - 2.90 m)",
        6 => "Mode 7: [C] cycle CAF (PRE-ECA/ECA/CLEAN) · [F] cycle fixture",
        _ => "Live Wi-Fi: [B] band · [A] advisor HUD · +/- 5 dB bounds",
    };

    let rows: [(&str, &str); 12] = [
        (
            "1 - 7 / CLICK",
            "Switch modes: 2D Spec, Terrain, RTI, Emitters, Fresnel, Holo, Radar",
        ),
        (
            "LEFT DRAG / T",
            "Orbit 3D camera 360 deg  /  Toggle turntable auto-orbit",
        ),
        (
            "SCROLL / + -",
            "Zoom 3D camera distance or 2D frequency span",
        ),
        (
            "ARROWS",
            "Pan 2D spectrum / scrub frozen sweeps · rotate 3D camera",
        ),
        ("SPACE", "Freeze / resume live replay & 3D animation"),
        ("M", "Toggle Radio-Light Oklab vs. CIE-Y Monochrome palette"),
        (
            "D  /  L",
            "Toggle Peak vs. Linear-RMS  /  Toggle Locked vs. Auto scale",
        ),
        ("V  /  X", "Mode 3: 2D floorplan  /  replay speed (1x-10x)"),
        ("B  /  A", "Live Wi-Fi: cycle band  /  channel advisor HUD"),
        ("[ / ]", mode_note),
        (
            "S  /  R",
            "Save bit-exact PNG still  /  Reset camera, zoom & scale",
        ),
        (
            "? / H / ESC",
            "Toggle help. ESC quits only after help closes. Q always quits",
        ),
    ];

    let mut cy = (y + 48) as f32;
    for (k, desc) in rows {
        fb.draw_text_aa(
            (x + 20) as f32,
            cy,
            k,
            9.4,
            1.25,
            tokens::TEXT_PRIMARY,
            0.96,
        );
        fb.draw_text_aa(
            (x + 132) as f32,
            cy,
            desc,
            9.2,
            1.08,
            tokens::TEXT_MUTED,
            0.94,
        );
        cy += 22.0;
    }
    fb.draw_text_aa(
        (x + 20) as f32,
        (y + card_h - 22) as f32,
        "PURE RUST · ZERO GPU CRATES · HONEST PHYSICS · NO CAMERA HALLUCINATION",
        8.6,
        1.08,
        accent,
        0.88,
    );
}

#[inline]
fn clip_line_2d(
    p0: (f32, f32),
    p1: (f32, f32),
    bounds: (f32, f32, f32, f32),
) -> Option<(f32, f32)> {
    let (x0, y0) = p0;
    let (x1, y1) = p1;
    let (xmin, ymin, xmax, ymax) = bounds;
    let dx = x1 - x0;
    let dy = y1 - y0;
    let mut t0 = 0.0_f32;
    let mut t1 = 1.0_f32;
    let checks = [
        (-dx, x0 - xmin),
        (dx, xmax - x0),
        (-dy, y0 - ymin),
        (dy, ymax - y0),
    ];
    for (p, q) in checks {
        if p.abs() < 1e-8 {
            if q < 0.0 {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                if r > t1 {
                    return None;
                }
                if r > t0 {
                    t0 = r;
                }
            } else {
                if r < t0 {
                    return None;
                }
                if r < t1 {
                    t1 = r;
                }
            }
        }
    }
    Some((t0, t1))
}

#[inline]
pub(crate) fn scale_rgb(c: Rgb8, factor: f32) -> Rgb8 {
    Rgb8::new(
        nearest_u8((f32::from(c.r) * factor).clamp(0.0, 255.0)),
        nearest_u8((f32::from(c.g) * factor).clamp(0.0, 255.0)),
        nearest_u8((f32::from(c.b) * factor).clamp(0.0, 255.0)),
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::{Canvas3D, OrbitCamera, Vec3, draw_mode_dock, draw_universal_help_overlay};
    use crate::palette::{PaletteKind, Rgb8};
    use crate::scene_rti::{Rti3DConfig, render_canonical_rti_3d};

    #[test]
    fn image_does_not_depend_on_thread_count() {
        let draw = |threads: usize| {
            let mut c = Canvas3D::new(400, 301, PaletteKind::RadioLight, OrbitCamera::default());
            c.threads = threads;
            let mut seed = 7_u32;
            let mut next = || {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / 16_777_216.0
            };
            for i in 0..600 {
                let mut p = || Vec3::new(next() * 8.0 - 4.0, next() * 8.0 - 4.0, next() * 3.0);
                let (a, b, d, e) = (p(), p(), p(), p());
                let col = |v: Vec3| Rgb8::new((v.x * 60.0) as u8, (v.z * 80.0) as u8, 160);
                match i % 6 {
                    0 => c.draw_tri_lit(a, col(a), b, col(b), d, col(d), 0.7, 0.4),
                    1 => c.draw_line_3d_thick(a, b, col(d), 0.8, 0.02),
                    2 => c.draw_quad_alpha(a, b, d, e, col(a), 0.35),
                    3 => c.draw_volumetric_splat(a, 1.2, col(b), 0.4),
                    4 => c.draw_sphere_3d(a, 0.3, col(b), 0.5),
                    _ => {
                        if let (Some(sa), Some(sb), Some(sd)) =
                            (c.project(a), c.project(b), c.project(d))
                        {
                            c.draw_tri_projected_scalar(
                                sa,
                                (a.z / 3.0).clamp(0.0, 1.0),
                                sb,
                                (b.z / 3.0).clamp(0.0, 1.0),
                                sd,
                                (d.z / 3.0).clamp(0.0, 1.0),
                                PaletteKind::RadioLight,
                            );
                        }
                    }
                }
                if i == 300 {
                    c.fb().fill_rect(20, 60, 90, 40, Rgb8::new(9, 9, 9));
                }
            }
            assert!(threads == 1 || c.queued_cost > super::MIN_PARALLEL_COST);
            c.into_framebuffer()
        };
        let one = draw(1);
        for threads in [2, 3, 8, 64, 1000] {
            assert!(draw(threads) == one, "{threads} threads changed the image");
        }
    }

    #[test]
    fn small_viewport_320x240_and_nan_inputs_do_not_panic() {
        let cam = OrbitCamera::default();
        let mut canvas = Canvas3D::new(320, 240, PaletteKind::RadioLight, cam);
        assert!(canvas.project(Vec3::new(f32::NAN, 0.0, 0.0)).is_none());
        canvas.draw_line_3d(
            Vec3::new(f32::NAN, 0.0, 0.0),
            Vec3::new(1.0, 1.0, 1.0),
            Rgb8::new(255, 255, 255),
            1.0,
            0.0,
        );
        canvas.draw_3d_callout(
            Vec3::new(0.0, 0.0, 0.5),
            (16.0, -16.0),
            "VERY LONG CALLOUT LABEL FOR 320PX VIEWPORT",
            Some("SUBTITLE"),
            Rgb8::new(0x38, 0xD6, 0xFF),
        );
        let _ = draw_mode_dock(canvas.fb(), 2, PaletteKind::RadioLight);
        draw_universal_help_overlay(canvas.fb(), 2, PaletteKind::RadioLight);

        let (_, fb) = render_canonical_rti_3d(Rti3DConfig {
            width: 320,
            height: 240,
            ..Rti3DConfig::default()
        })
        .unwrap();
        assert_eq!(fb.width, 320);
        assert_eq!(fb.height, 240);
    }
}
