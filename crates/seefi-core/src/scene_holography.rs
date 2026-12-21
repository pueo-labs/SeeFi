//! Mode 6: 3D Wi-Fi Holography & Synthetic Aperture Backprojection Visualization.
//!
//! Renders the exact two-antenna cross-correlation hologram and Band-Limited Angular Spectrum
//! (ASM) behind-wall reconstruction inside a 3D architectural two-room space:
//! - Front translucent `1.50 x 1.50 m` 2D synthetic scan plane displaying real measured complex
//!   interference fringes (`Re{H}` / `arg H` phase fringes modulated by `|H|`) + stationary `REF` beacon
//! - Interior translucent drywall partition (`DRYWALL · -3.2 dB · ITU-R P.2040-3`)
//! - Coherent backprojection NA cone rays converging through the wall onto the interactive focus plane
//! - Reconstructed `5.800 GHz` behind-wall metallic calibration cross (pre-projected Oklab slice +
//!   volumetric RF reflectivity cloud + explicit Rayleigh resolution reticle)
//! - Top-right dual orthographic inset showing both the head-on `X-Z` focus slice and the axial
//!   `X-Y` focusing cut (exposing true physical $\Delta y_{\text{DOF}} \gg \Delta x_{\text{Ray}}$).

use crate::error::CoreError;
use crate::holography::{
    AxialFocusSlice, HologramReconstruction, PlanarHologram, run_canonical_holography,
};
use crate::palette::{PaletteKind, PaletteLut, Rgb8, tokens};
use crate::render::FrameBuffer;
use crate::render3d::{Canvas3D, OrbitCamera, Vec3};
use crate::rti::RtiRoomGeometry;

/// Configuration for rendering the 3D Wi-Fi Holography & Backprojection scene (Mode 6).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Holography3DConfig {
    /// Viewport width in physical pixels (minimum `320`).
    pub width: u32,
    /// Viewport height in physical pixels (minimum `240`).
    pub height: u32,
    /// Active colormap (`RadioLight` or CIE-Y-matched `Mono`).
    pub palette: PaletteKind,
    /// Interactive orbit camera pose.
    pub camera: OrbitCamera,
    /// Propagation focus distance $R = y_{\text{focus}} - y_{\text{scan}}$ in meters (default `2.00 m`).
    pub focus_range_m: f32,
    /// Animation timestamp in seconds (drives live scanning probe cursor & wavefront phase pulse).
    pub time_sec: f32,
    /// Show top-right orthographic reconstruction + axial focusing inset.
    pub show_inset: bool,
}

impl Default for Holography3DConfig {
    fn default() -> Self {
        Self {
            width: 1440,
            height: 860,
            palette: PaletteKind::RadioLight,
            camera: OrbitCamera {
                target: Vec3::new(0.14, 0.12, 1.24),
                distance: 9.2,
                yaw_deg: -54.0,
                pitch_deg: 21.0,
                fov_y_deg: 37.0,
            },
            focus_range_m: 2.00,
            time_sec: 0.0,
            show_inset: true,
        }
    }
}

/// Run the canonical `5.800 GHz` through-wall Wi-Fi holography scenario and render in 3D.
pub fn render_canonical_holography_3d(
    config: Holography3DConfig,
) -> Result<(HologramReconstruction, FrameBuffer), CoreError> {
    let (holo, recon, axial) = run_canonical_holography(config.focus_range_m)?;
    let fb = render_holography_3d(&holo, &recon, &axial, config)?;
    Ok((recon, fb))
}

/// Render an already-computed hologram, ASM/TDBP reconstruction, and axial cut in 3D.
pub fn render_holography_3d(
    holo: &PlanarHologram,
    recon: &HologramReconstruction,
    axial: &AxialFocusSlice,
    config: Holography3DConfig,
) -> Result<FrameBuffer, CoreError> {
    if config.width < 320 || config.height < 240 {
        return Err(CoreError::Render(
            "3D holography viewport must be at least 320x240 pixels".to_owned(),
        ));
    }

    let lut = PaletteLut::cached(config.palette);
    let room = RtiRoomGeometry::default();
    let cfg = holo.config;
    let mut canvas = Canvas3D::new(config.width, config.height, config.palette, config.camera);

    let (accent, cyan_col, ray_col, wall_tint, wall_edge, ref_col) = match config.palette {
        PaletteKind::RadioLight => (
            tokens::AMBER_ACCENT,
            Rgb8::new(0x46, 0xC8, 0xE2),
            Rgb8::new(0x52, 0x9C, 0xC0),
            Rgb8::new(0x3B, 0x56, 0x76),
            Rgb8::new(0x6E, 0x92, 0xB8),
            Rgb8::new(0x5A, 0xDC, 0xD2),
        ),
        PaletteKind::Mono => (
            tokens::TEXT_PRIMARY,
            Rgb8::new(0xB8, 0xB8, 0xB8),
            Rgb8::new(0x78, 0x78, 0x78),
            Rgb8::new(0x44, 0x44, 0x44),
            Rgb8::new(0x90, 0x90, 0x90),
            Rgb8::new(0xD0, 0xD0, 0xD0),
        ),
    };

    // -------------------------------------------------------------------------
    // 1. ARCHITECTURAL 3D ROOM SHELL (6.0 x 5.0 x 2.8 m)
    // -------------------------------------------------------------------------
    canvas.draw_room_shell(room.width_m, room.depth_m, room.height_m, config.palette);

    // -------------------------------------------------------------------------
    // 2. FAR-ROOM 5.8 GHz TX ROUTER ILLUMINATOR BEACON + INCIDENT WAVEFRONT ARCS
    // -------------------------------------------------------------------------
    let tx = cfg.tx_pos;
    canvas.draw_line_3d(Vec3::new(tx.x, tx.y, 0.0), tx, accent, 0.48, 0.015);
    canvas.draw_sphere_3d(tx, 0.095, accent, 0.42);
    // Subtle concentric forward illumination arcs radiating from TX router toward target
    let phase_shift = (config.time_sec * 0.65).fract();
    for k in 0..3 {
        let r_arc = 0.42 + ((k as f32) + phase_shift) * 0.36;
        let arc_alpha = (0.34 - (k as f32) * 0.08).max(0.08);
        let segs = 22usize;
        for s in 0..segs {
            let a0 = -0.58 + (s as f32 / segs as f32) * 1.16;
            let a1 = -0.58 + ((s + 1) as f32 / segs as f32) * 1.16;
            let p0 = Vec3::new(tx.x + r_arc * a0.sin(), tx.y - r_arc * a0.cos(), tx.z);
            let p1 = Vec3::new(tx.x + r_arc * a1.sin(), tx.y - r_arc * a1.cos(), tx.z);
            canvas.draw_line_3d(p0, p1, accent, arc_alpha, 0.018);
        }
    }

    // -------------------------------------------------------------------------
    // 3. RECONSTRUCTED BEHIND-WALL FOCAL PLANE (`Y = target_y_m`)
    // -------------------------------------------------------------------------
    let ty = recon.target_y_m;
    let hx = 0.5 * cfg.aperture_width_m;
    let hz = 0.5 * cfg.aperture_height_m;
    let z_lo = cfg.center_z_m - hz;
    let z_hi = cfg.center_z_m + hz;

    // Subtle dark backing glass on focal plane so the glowing cross pops cleanly
    let fp0 = Vec3::new(-hx, ty, z_lo);
    let fp1 = Vec3::new(hx, ty, z_lo);
    let fp2 = Vec3::new(hx, ty, z_hi);
    let fp3 = Vec3::new(-hx, ty, z_hi);
    canvas.draw_quad_alpha(fp0, fp1, fp2, fp3, Rgb8::new(0x09, 0x10, 0x1C), 0.30);

    // Pre-project subsampled 33x33 reconstruction grid for crisp silky-smooth Gouraud rendering
    let stride_x = (recon.nx / 32).max(1);
    let stride_z = (recon.nz / 32).max(1);
    let g_xs: Vec<usize> = (0..recon.nx)
        .step_by(stride_x)
        .chain(core::iter::once(recon.nx - 1))
        .collect();
    let g_zs: Vec<usize> = (0..recon.nz)
        .step_by(stride_z)
        .chain(core::iter::once(recon.nz - 1))
        .collect();
    let gnx = g_xs.len();
    let gnz = g_zs.len();

    let mut proj_fp = vec![None; gnx * gnz];
    let mut col_fp = vec![Rgb8::new(0, 0, 0); gnx * gnz];
    let mut val_fp = vec![0.0_f32; gnx * gnz];

    for (gz, &iz) in g_zs.iter().enumerate() {
        let z = recon.zs[iz];
        for (gx, &ix) in g_xs.iter().enumerate() {
            let x = recon.xs[ix];
            let db = recon.db_rel_peak[iz * recon.nx + ix];
            // Map [-24 dB .. 0 dB] -> [0.0 .. 1.0] for crisp dynamic contrast
            let v = ((db + 24.0) / 24.0).clamp(0.0, 1.0);
            let idx = gz * gnx + gx;
            proj_fp[idx] = canvas.project(Vec3::new(x, ty, z));
            col_fp[idx] = lut.sample(v);
            val_fp[idx] = v;
        }
    }

    for gz in 0..(gnz - 1) {
        let r0 = gz * gnx;
        let r1 = (gz + 1) * gnx;
        for gx in 0..(gnx - 1) {
            let i00 = r0 + gx;
            let i10 = r0 + gx + 1;
            let i11 = r1 + gx + 1;
            let i01 = r1 + gx;
            let vmax = val_fp[i00]
                .max(val_fp[i10])
                .max(val_fp[i11])
                .max(val_fp[i01]);
            if vmax < 0.22 {
                continue;
            }
            if let (Some(s00), Some(s10), Some(s11), Some(s01)) =
                (proj_fp[i00], proj_fp[i10], proj_fp[i11], proj_fp[i01])
            {
                let alpha = ((vmax - 0.18) * 1.10).clamp(0.14, 0.90);
                canvas.draw_quad_alpha_gouraud(
                    s00,
                    col_fp[i00],
                    s10,
                    col_fp[i10],
                    s11,
                    col_fp[i11],
                    s01,
                    col_fp[i01],
                    alpha,
                );
            }
        }
    }

    // 3D Volumetric Oklab RF Reflectivity Cloud on high-reflectivity target ridges (`> -11 dB`)
    for iz in (0..recon.nz).step_by(2) {
        let z = recon.zs[iz];
        for ix in (0..recon.nx).step_by(2) {
            let db = recon.db_rel_peak[iz * recon.nx + ix];
            if db < -11.0 {
                continue;
            }
            let v = ((db + 11.0) / 11.0).clamp(0.0, 1.0);
            let x = recon.xs[ix];
            let c = lut.sample((0.52 + 0.48 * v).min(1.0));
            let inten = v.powf(1.35) * 0.26;
            canvas.draw_volumetric_splat(Vec3::new(x, ty, z), 0.085 + 0.04 * v, c, inten);
        }
    }

    // Crisp focal-plane architectural border + explicit Rayleigh resolution scale bar
    for (a, b) in [(fp0, fp1), (fp1, fp2), (fp2, fp3), (fp3, fp0)] {
        canvas.draw_line_3d_thick(a, b, accent, 0.80, 0.022);
    }
    // Floor projection drop shadow lines beneath focal plane
    canvas.draw_line_3d(fp0, Vec3::new(-hx, ty, 0.01), accent, 0.28, 0.015);
    canvas.draw_line_3d(fp1, Vec3::new(hx, ty, 0.01), accent, 0.28, 0.015);
    canvas.draw_line_3d(
        Vec3::new(-hx, ty, 0.015),
        Vec3::new(hx, ty, 0.015),
        accent,
        0.55,
        0.018,
    );

    // -------------------------------------------------------------------------
    // 4. INTERIOR TRANSLUCENT DRYWALL PARTITION WALL (`Y = 0.0 m`)
    // -------------------------------------------------------------------------
    let wy = cfg.slab.map_or(room.partition_y_m, |s| s.center_y_m);
    let (wx0, wx1) = room.partition_x_span;
    let w0 = Vec3::new(wx0, wy, 0.0);
    let w1 = Vec3::new(wx1, wy, 0.0);
    let w2 = Vec3::new(wx1, wy, room.height_m);
    let w3 = Vec3::new(wx0, wy, room.height_m);
    canvas.draw_quad_alpha(w0, w1, w2, w3, wall_tint, 0.22);
    for (a, b) in [(w0, w1), (w1, w2), (w2, w3), (w3, w0)] {
        canvas.draw_line_3d_thick(a, b, wall_edge, 0.82, 0.02);
    }
    let mut sx_stud = wx0 + 0.85;
    while sx_stud < wx1 - 0.2 {
        canvas.draw_line_3d(
            Vec3::new(sx_stud, wy, 0.0),
            Vec3::new(sx_stud, wy, room.height_m),
            wall_edge,
            0.22,
            0.015,
        );
        sx_stud += 0.85;
    }

    // -------------------------------------------------------------------------
    // 5. COHERENT BACKPROJECTION NA CONE RAYS (APERTURE CORNERS -> RECON PEAK)
    // -------------------------------------------------------------------------
    let sy_ap = cfg.scan_y_m;
    let ap0 = Vec3::new(-hx, sy_ap, z_lo);
    let ap1 = Vec3::new(hx, sy_ap, z_lo);
    let ap2 = Vec3::new(hx, sy_ap, z_hi);
    let ap3 = Vec3::new(-hx, sy_ap, z_hi);
    let focus_center = Vec3::new(0.0, ty, cfg.center_z_m);

    for corner in [ap0, ap1, ap2, ap3] {
        canvas.draw_line_3d(corner, focus_center, ray_col, 0.44, 0.018);
    }
    // Outer aperture-to-focal-plane frustum guide edges
    for (a, b) in [(ap0, fp0), (ap1, fp1), (ap2, fp2), (ap3, fp3)] {
        canvas.draw_line_3d(a, b, ray_col, 0.20, 0.014);
    }

    // -------------------------------------------------------------------------
    // 6. FRONT 2D COMPLEX APERTURE HOLOGRAM SCAN WINDOW (`Y = -1.25 m`)
    // -------------------------------------------------------------------------
    // Normalize hologram magnitude for clear fringe contrast visualization
    let max_h_mag = holo
        .samples
        .iter()
        .map(|s| s.norm())
        .fold(0.0_f32, f32::max)
        .max(1e-12);

    let mut proj_ap = vec![None; gnx * gnz];
    let mut col_ap = vec![Rgb8::new(0, 0, 0); gnx * gnz];

    for (gz, &iz) in g_zs.iter().enumerate() {
        let z = holo.zs[iz];
        for (gx, &ix) in g_xs.iter().enumerate() {
            let x = holo.xs[ix];
            let s = holo.samples[iz * holo.config.nx + ix];
            let mag = (s.norm() / max_h_mag).clamp(0.0, 1.0);
            // Interference fringe intensity: 0.5 * (1 + cos(phase)) modulated by envelope |H|
            let fringe = 0.5 + 0.5 * (s.arg() + config.time_sec * 1.2).cos();
            let lum = (0.14 + 0.86 * fringe) * (0.28 + 0.72 * mag.sqrt());
            let c = match config.palette {
                PaletteKind::RadioLight => Rgb8::new(
                    (14.0 + 78.0 * lum).clamp(0.0, 255.0) as u8,
                    (46.0 + 178.0 * lum).clamp(0.0, 255.0) as u8,
                    (78.0 + 162.0 * lum).clamp(0.0, 255.0) as u8,
                ),
                PaletteKind::Mono => {
                    let g = (38.0 + 180.0 * lum).clamp(0.0, 255.0) as u8;
                    Rgb8::new(g, g, g)
                }
            };
            let idx = gz * gnx + gx;
            proj_ap[idx] = canvas.project(Vec3::new(x, sy_ap, z));
            col_ap[idx] = c;
        }
    }

    for gz in 0..(gnz - 1) {
        let r0 = gz * gnx;
        let r1 = (gz + 1) * gnx;
        for gx in 0..(gnx - 1) {
            let i00 = r0 + gx;
            let i10 = r0 + gx + 1;
            let i11 = r1 + gx + 1;
            let i01 = r1 + gx;
            if let (Some(s00), Some(s10), Some(s11), Some(s01)) =
                (proj_ap[i00], proj_ap[i10], proj_ap[i11], proj_ap[i01])
            {
                canvas.draw_quad_alpha_gouraud(
                    s00,
                    col_ap[i00],
                    s10,
                    col_ap[i10],
                    s11,
                    col_ap[i11],
                    s01,
                    col_ap[i01],
                    0.46,
                );
            }
        }
    }

    // Metallic scan-frame rails, floor supports & animated scanning probe carriage
    for (a, b) in [(ap0, ap1), (ap1, ap2), (ap2, ap3), (ap3, ap0)] {
        canvas.draw_line_3d_thick(a, b, cyan_col, 0.92, 0.024);
    }
    canvas.draw_line_3d(ap0, Vec3::new(-hx, sy_ap, 0.0), cyan_col, 0.45, 0.018);
    canvas.draw_line_3d(ap1, Vec3::new(hx, sy_ap, 0.0), cyan_col, 0.45, 0.018);

    // Live scanning probe position on the 2D synthetic aperture gantry
    let scan_u = (config.time_sec * 0.45 + 0.35).sin() * 0.5 + 0.5;
    let scan_v = (config.time_sec * 0.13 + 0.62).cos() * 0.5 + 0.5;
    let probe_x = -hx + scan_u * cfg.aperture_width_m;
    let probe_z = z_lo + scan_v * cfg.aperture_height_m;
    let probe_pos = Vec3::new(probe_x, sy_ap, probe_z);
    canvas.draw_line_3d(
        Vec3::new(-hx, sy_ap, probe_z),
        Vec3::new(hx, sy_ap, probe_z),
        cyan_col,
        0.48,
        0.026,
    );
    canvas.draw_line_3d(
        Vec3::new(probe_x, sy_ap, z_lo),
        Vec3::new(probe_x, sy_ap, z_hi),
        cyan_col,
        0.48,
        0.026,
    );
    canvas.draw_sphere_3d(probe_pos, 0.055, tokens::CLIPPED_PEAK, 0.40);

    // Stationary phase-reference antenna beacon on scan side
    let ref_p = cfg.ref_pos;
    canvas.draw_line_3d(
        Vec3::new(ref_p.x, ref_p.y, 0.0),
        ref_p,
        ref_col,
        0.50,
        0.018,
    );
    canvas.draw_sphere_3d(ref_p, 0.075, ref_col, 0.38);

    // -------------------------------------------------------------------------
    // 7. 3D SCIENTIFIC CALLOUTS (NON-OVERLAPPING MUSEUM COMPOSITION)
    // -------------------------------------------------------------------------
    canvas.draw_3d_callout(
        ap0,
        (-160.0, 56.0),
        "2D APERTURE HOLOGRAM",
        Some(&format!(
            "{}x{} · {:.2}x{:.2} m · dp={:.1} cm",
            cfg.nx,
            cfg.nz,
            cfg.aperture_width_m,
            cfg.aperture_height_m,
            recon.diagnostics.pitch_m * 100.0
        )),
        cyan_col,
    );
    canvas.draw_3d_callout(
        ref_p,
        (36.0, 28.0),
        "REF ANTENNA",
        Some("PHASE-LOCKED CROSS-CORR"),
        ref_col,
    );
    canvas.draw_3d_callout(
        Vec3::new(-2.45, wy, 0.90),
        (-182.0, 24.0),
        "INTERIOR DRYWALL",
        Some(&format!(
            "ITU-R P.2040-3 · -{:.1} dB",
            cfg.slab.map_or(0.0, |s| s.normal_loss_db())
        )),
        wall_edge,
    );
    canvas.draw_3d_callout(
        Vec3::new(0.0, ty, z_hi),
        (58.0, -86.0),
        "RECONSTRUCTED METALLIC CROSS",
        Some(&format!(
            "R={:.2} m · dx={:.1} cm · SNR {:.1} dB",
            recon.focus_range_m,
            recon.diagnostics.rayleigh_dx_m * 100.0,
            recon.peak_to_mean_db
        )),
        accent,
    );
    canvas.draw_3d_callout(
        tx,
        (-176.0, -78.0),
        &format!("{:.2} GHz TX ROUTER", cfg.freq_hz / 1e9),
        Some(&format!(
            "ILLUMINATOR (LAMBDA={:.2} cm)",
            recon.diagnostics.wavelength_m * 100.0
        )),
        accent,
    );

    // -------------------------------------------------------------------------
    // 8. TOP-RIGHT DUAL ORTHOGRAPHIC INSET (X-Z RECONSTRUCTION + X-Y AXIAL CUT)
    // -------------------------------------------------------------------------
    if config.show_inset && config.width >= 960 {
        let map_w = 182;
        let top_h = 152;
        let bot_h = 92;
        let gap_h = 26;
        let map_x = (config.width as i32) - map_w - 96;
        let map_y = 70;
        let total_h = top_h + gap_h + bot_h;

        canvas.fb().fill_rounded_rect_aa(
            map_x - 10,
            map_y - 24,
            map_w + 20,
            total_h + 36,
            6.0,
            Rgb8::new(0x0C, 0x11, 0x19),
            0.88,
            Some((Rgb8::new(0x2F, 0x3C, 0x4E), 0.88)),
        );

        // Upper inset: Reconstructed X-Z focus slice
        canvas.fb().draw_text_aa(
            map_x as f32,
            (map_y - 16) as f32,
            &format!(
                "ASM FOCUS SLICE (X-Z · {:.1}x{:.1} m)",
                cfg.aperture_width_m, cfg.aperture_height_m
            ),
            8.3,
            1.08,
            tokens::TEXT_PRIMARY,
            0.94,
        );
        for py in 0..top_h {
            let iz = (((top_h - 1 - py) as usize) * recon.nz) / (top_h as usize);
            let iz = iz.min(recon.nz - 1);
            for px in 0..map_w {
                let ix = ((px as usize) * recon.nx) / (map_w as usize);
                let ix = ix.min(recon.nx - 1);
                let db = recon.db_rel_peak[iz * recon.nx + ix];
                let v = ((db + 26.0) / 26.0).clamp(0.0, 1.0);
                canvas.fb().set_px(map_x + px, map_y + py, lut.sample(v));
            }
        }
        canvas
            .fb()
            .stroke_rect(map_x - 1, map_y - 1, map_w + 2, top_h + 2, wall_edge);

        // Rayleigh resolution scale bar in bottom-left of upper inset
        let bar_px = ((recon.diagnostics.rayleigh_dx_m / cfg.aperture_width_m) * (map_w as f32))
            .round()
            .max(6.0) as i32;
        let bx = map_x + 8;
        let by = map_y + top_h - 10;
        canvas.fb().hline(bx, bx + bar_px, by, tokens::TEXT_PRIMARY);
        canvas
            .fb()
            .hline(bx, bx + bar_px, by + 1, tokens::TEXT_PRIMARY);
        canvas.fb().draw_text_aa(
            (bx + bar_px + 5) as f32,
            (by - 4) as f32,
            &format!("dx={:.1} cm", recon.diagnostics.rayleigh_dx_m * 100.0),
            7.8,
            1.0,
            tokens::TEXT_PRIMARY,
            0.92,
        );

        // Lower inset: Axial X-Y depth-of-focus cut
        let ax_y = map_y + top_h + gap_h;
        canvas.fb().draw_text_aa(
            map_x as f32,
            (ax_y - 14) as f32,
            &format!(
                "AXIAL CUT (X-Y · DOF {:.1} cm)",
                recon.diagnostics.rayleigh_dof_dy_m * 100.0
            ),
            8.3,
            1.08,
            tokens::TEXT_PRIMARY,
            0.94,
        );
        let ax_max = axial.max_intensity.max(1e-12);
        let n_depths = axial.ranges_m.len();
        let n_x = axial.xs.len();
        for py in 0..bot_h {
            let iy = (((bot_h - 1 - py) as usize) * n_depths) / (bot_h as usize);
            let iy = iy.min(n_depths - 1);
            for px in 0..map_w {
                let ix = ((px as usize) * n_x) / (map_w as usize);
                let ix = ix.min(n_x - 1);
                let rel = (axial.intensity[iy * n_x + ix] / ax_max).max(1e-4);
                let db = (10.0 * rel.log10()).clamp(-26.0, 0.0);
                let v = ((db + 26.0) / 26.0).clamp(0.0, 1.0);
                canvas.fb().set_px(map_x + px, ax_y + py, lut.sample(v));
            }
        }
        // Horizontal cyan focus-plane marker line on axial cut
        let r_min = axial.ranges_m.first().copied().unwrap_or(1.35);
        let r_max = axial.ranges_m.last().copied().unwrap_or(2.65);
        let r_frac = ((recon.focus_range_m - r_min) / (r_max - r_min).max(1e-4)).clamp(0.0, 1.0);
        let focus_py = ax_y + ((1.0 - r_frac) * ((bot_h - 1) as f32)).round() as i32;
        for px in (map_x..(map_x + map_w)).step_by(6) {
            canvas
                .fb()
                .hline(px, (px + 3).min(map_x + map_w - 1), focus_py, cyan_col);
        }
        canvas
            .fb()
            .stroke_rect(map_x - 1, ax_y - 1, map_w + 2, bot_h + 2, wall_edge);
    }

    // -------------------------------------------------------------------------
    // 9. STUDIO 3D CHROME, CALIBRATED COLORBAR & AXIS GIZMO
    // -------------------------------------------------------------------------
    let diag = recon.diagnostics;
    let grating_str = if diag.grating_lobe_warning {
        "ALIAS WARN"
    } else {
        "NYQUIST OK"
    };
    let telemetry = format!(
        "{:.3} GHz · NA {:.2} · dx {:.1} cm · DOF {:.1} cm · {} · {}",
        cfg.freq_hz / 1e9,
        diag.numerical_aperture,
        diag.rayleigh_dx_m * 100.0,
        diag.rayleigh_dof_dy_m * 100.0,
        recon.solver_name,
        grating_str,
    );
    let footer_left = format!(
        "R={:.2} m · STREHL {:.2} · dp/(LAMBDA/2)={:.2} · CAM AZ {:.0} DEG · EL {:.0} DEG",
        recon.focus_range_m,
        diag.estimated_strehl,
        diag.sampling_ratio,
        config.camera.yaw_deg,
        config.camera.pitch_deg,
    );
    let footer_right = "COHERENT RF BACKPROJECTION · RELATIVE dB · NO NEURAL HALLUCINATION";

    canvas.draw_axis_gizmo(("X (m)", "Y (m)", "Z (m)"), config.palette);
    canvas.draw_studio_chrome(
        recon.source,
        "3D WI-FI HOLOGRAPHY",
        &telemetry,
        &footer_left,
        footer_right,
        config.palette,
        "dB REL",
        &["0.0", "-6.0", "-12.0", "-18.0", "-24.0"],
    );

    Ok(canvas.into_framebuffer())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn canonical_holography_3d_renders_deterministically_and_matches_dimensions() {
        let cfg = Holography3DConfig {
            width: 800,
            height: 480,
            ..Holography3DConfig::default()
        };
        let (r1, fb1) = render_canonical_holography_3d(cfg).unwrap();
        let (_, fb2) = render_canonical_holography_3d(cfg).unwrap();
        assert_eq!(fb1.width, 800);
        assert_eq!(fb1.height, 480);
        assert!(r1.target_detected);
        assert_eq!(fb1.rgb, fb2.rgb);
    }
}
