//! Mode 3: 3D RF Device & Emitter Localization (802.11mc FTM Multilateration + UCA MUSIC AoA).
//!
//! Renders actively transmitting Wi-Fi / BLE devices inside a 3D architectural two-room space:
//! - 4 corner FTM/RTT ranging anchors + 1 glowing 4-element phase-coherent UCA antenna ring
//! - Live MUSIC Angle-of-Arrival bearing rays sweeping from the UCA across the room
//! - Incandescent 3D emitter beacons + exact wireframe & volumetric 95% Fisher confidence ellipsoids
//! - Top-right polar MUSIC spatial pseudospectrum rose (`0..360 deg`).

use core::f32::consts::TAU;

use crate::error::CoreError;
use crate::localize::{EmitterLocalizationFrame, run_canonical_localization};
use crate::palette::{PaletteKind, PaletteLut, Rgb8, tokens};
use crate::render::FrameBuffer;
use crate::render3d::{Canvas3D, OrbitCamera, Vec3};

/// Configuration for rendering the 3D Emitter Localization & MUSIC AoA instrument view.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Localize3DConfig {
    /// Viewport width in physical pixels (minimum `320`).
    pub width: u32,
    /// Viewport height in physical pixels (minimum `240`).
    pub height: u32,
    /// Active colormap (`RadioLight` or CIE-Y-matched `Mono`).
    pub palette: PaletteKind,
    /// Interactive orbit camera pose.
    pub camera: OrbitCamera,
    /// Animation timestamp in seconds for synthetic emitter motion.
    pub time_sec: f32,
    /// Show top-right polar MUSIC AoA spatial pseudospectrum rose inset.
    pub show_music_rose: bool,
}

impl Default for Localize3DConfig {
    fn default() -> Self {
        Self {
            width: 1440,
            height: 860,
            palette: PaletteKind::RadioLight,
            camera: OrbitCamera {
                target: Vec3::new(0.08, 0.06, 0.92),
                distance: 10.6,
                yaw_deg: -31.0,
                pitch_deg: 28.0,
                fov_y_deg: 37.0,
            },
            time_sec: 0.0,
            show_music_rose: true,
        }
    }
}

/// Run the canonical 3-emitter synthetic localization scenario and render in 3D.
pub fn render_canonical_emitters_3d(
    config: Localize3DConfig,
) -> Result<(EmitterLocalizationFrame, FrameBuffer), CoreError> {
    let frame = run_canonical_localization(config.time_sec, 0.14)?;
    let fb = render_emitters_3d(&frame, config)?;
    Ok((frame, fb))
}

/// Render a localized 3D emitter frame (`FTM` + `UCA MUSIC`) into a studio-lit 3D scene.
pub fn render_emitters_3d(
    frame: &EmitterLocalizationFrame,
    config: Localize3DConfig,
) -> Result<FrameBuffer, CoreError> {
    if config.width < 320 || config.height < 240 {
        return Err(CoreError::Render(
            "3D emitter viewport must be at least 320x240 pixels".to_owned(),
        ));
    }

    let lut = PaletteLut::cached(config.palette);
    let room = frame.room;
    let mut canvas = Canvas3D::new(config.width, config.height, config.palette, config.camera);

    let (accent, anchor_col, ray_col, wall_tint, wall_edge, uca_col) = match config.palette {
        PaletteKind::RadioLight => (
            tokens::AMBER_ACCENT,
            Rgb8::new(0x52, 0xBE, 0xD6),
            Rgb8::new(0xE8, 0xB0, 0x4B),
            Rgb8::new(0x3B, 0x56, 0x76),
            Rgb8::new(0x6E, 0x92, 0xB8),
            Rgb8::new(0x6A, 0xE2, 0xF0),
        ),
        PaletteKind::Mono => (
            tokens::TEXT_PRIMARY,
            Rgb8::new(0xC8, 0xC8, 0xC8),
            Rgb8::new(0xE0, 0xE0, 0xE0),
            Rgb8::new(0x44, 0x44, 0x44),
            Rgb8::new(0x90, 0x90, 0x90),
            Rgb8::new(0xE8, 0xE8, 0xE8),
        ),
    };

    // -------------------------------------------------------------------------
    // 1. ARCHITECTURAL 3D ROOM SHELL
    // -------------------------------------------------------------------------
    canvas.draw_room_shell(room.width_m, room.depth_m, room.height_m, config.palette);

    // -------------------------------------------------------------------------
    // 2. UCA-5 COHERENT KRAKENSDR ARRAY RING & MUSIC AoA BEARING RAYS
    // -------------------------------------------------------------------------
    let uca_pos = frame.music.array_pos;
    // Draw 5-element KrakenSDR UCA circular pentagon ring (magnified gently for visibility)
    let m_el = frame.music.num_elements.max(4);
    let vis_r = 0.24_f32;
    for m in 0..m_el {
        let ang = TAU * (m as f32) / (m_el as f32);
        let next_ang = TAU * (((m + 1) % m_el) as f32) / (m_el as f32);
        let p0 = Vec3::new(
            uca_pos.x + vis_r * ang.cos(),
            uca_pos.y + vis_r * ang.sin(),
            uca_pos.z,
        );
        let p1 = Vec3::new(
            uca_pos.x + vis_r * next_ang.cos(),
            uca_pos.y + vis_r * next_ang.sin(),
            uca_pos.z,
        );
        canvas.draw_line_3d_thick(p0, p1, uca_col, 0.85, 0.02);
        canvas.draw_sphere_3d(p0, 0.052, uca_col, 0.35);
    }
    canvas.draw_line_3d(
        Vec3::new(uca_pos.x, uca_pos.y, 0.0),
        uca_pos,
        uca_col,
        0.55,
        0.015,
    );

    // Cast glowing MUSIC AoA bearing rays along every detected pseudospectrum peak
    // (exact ray-AABB intersection preserves exact azimuth without clamping bend!)
    let hx_lim = room.width_m * 0.49;
    let hy_lim = room.depth_m * 0.49;
    let ray_to_room = |origin: Vec3, dir: Vec3, max_t: f32| -> Vec3 {
        let mut t = max_t;
        if dir.x.abs() > 1e-6 {
            let tx = if dir.x > 0.0 {
                (hx_lim - origin.x) / dir.x
            } else {
                (-hx_lim - origin.x) / dir.x
            };
            if tx > 0.0 {
                t = t.min(tx);
            }
        }
        if dir.y.abs() > 1e-6 {
            let ty = if dir.y > 0.0 {
                (hy_lim - origin.y) / dir.y
            } else {
                (-hy_lim - origin.y) / dir.y
            };
            if ty > 0.0 {
                t = t.min(ty);
            }
        }
        origin + dir.scale(t.max(0.0))
    };

    for &deg in &frame.music.peak_bearings_deg {
        let rad = deg.to_radians();
        let dir = Vec3::new(rad.cos(), rad.sin(), 0.0);
        let end_clamped = ray_to_room(uca_pos, dir, 6.2);
        canvas.draw_line_3d_thick(uca_pos, end_clamped, ray_col, 0.72, 0.02);
        // Subtle angular cone edges (+/- 2.8 deg MUSIC beamwidth indicator)
        for delta in [-2.8_f32, 2.8_f32] {
            let dr = (deg + delta).to_radians();
            let c_clamped = ray_to_room(uca_pos, Vec3::new(dr.cos(), dr.sin(), 0.0), 5.5);
            canvas.draw_line_3d(uca_pos, c_clamped, ray_col, 0.22, 0.015);
        }
    }

    // -------------------------------------------------------------------------
    // 3. LOCALIZED EMITTERS: FTM RANGING LINES, 95% FISHER ELLIPSOIDS & BEACONS
    // -------------------------------------------------------------------------
    for em in &frame.emitters {
        let p = em.est_pos;
        // Map TX power (-75..-35 dBm) onto verified Oklab sequential luminance ramp
        let v_pwr = ((em.tx_dbm + 78.0) / 44.0).clamp(0.25, 1.0);
        let col = lut.sample(v_pwr);

        // Subtle FTM ranging rays from corner anchors to emitter
        for a in &frame.anchors {
            if !a.is_uca_array {
                canvas.draw_line_3d(a.pos, p, anchor_col, 0.16, 0.01);
            }
        }

        // Exact 3D 95% Fisher confidence ellipsoid wireframe (3 orthogonal great-circle rings + floor shadow)
        let [u, v, w_ax] = em.ellipsoid_axes;
        let [ru, rv, rw] = em.ellipsoid_radii_m;
        let steps = 36usize;
        let ring_pairs = [(u, ru, v, rv), (u, ru, w_ax, rw), (v, rv, w_ax, rw)];
        for (a1, r1, a2, r2) in ring_pairs {
            for k in 0..steps {
                let t0 = (k as f32 / steps as f32) * TAU;
                let t1 = ((k + 1) as f32 / steps as f32) * TAU;
                let q0 = p + a1.scale(r1 * t0.cos()) + a2.scale(r2 * t0.sin());
                let q1 = p + a1.scale(r1 * t1.cos()) + a2.scale(r2 * t1.sin());
                canvas.draw_line_3d(q0, q1, col, 0.56, 0.02);
            }
        }

        // Ground projection ring + plumb line down to Z = 0
        let r_xy = ru.max(rv);
        for k in 0..32 {
            let t0 = (k as f32 / 32.0) * TAU;
            let t1 = ((k + 1) as f32 / 32.0) * TAU;
            canvas.draw_line_3d(
                Vec3::new(p.x + r_xy * t0.cos(), p.y + r_xy * t0.sin(), 0.02),
                Vec3::new(p.x + r_xy * t1.cos(), p.y + r_xy * t1.sin(), 0.02),
                col,
                0.52,
                0.018,
            );
        }
        canvas.draw_line_3d(Vec3::new(p.x, p.y, 0.02), p, col, 0.55, 0.018);

        // Volumetric RF emission glow + glowing core beacon
        canvas.draw_volumetric_splat(p, r_xy * 1.45, col, 0.42);
        canvas.draw_sphere_3d(p, 0.105, col, 0.45);
    }

    // -------------------------------------------------------------------------
    // 4. INTERIOR DRYWALL PARTITION + 4 CORNER FTM ANCHORS
    // -------------------------------------------------------------------------
    let wy = room.partition_y_m;
    let (wx0, wx1) = room.partition_x_span;
    let w0 = Vec3::new(wx0, wy, 0.0);
    let w1 = Vec3::new(wx1, wy, 0.0);
    let w2 = Vec3::new(wx1, wy, room.height_m);
    let w3 = Vec3::new(wx0, wy, room.height_m);
    canvas.draw_quad_alpha(w0, w1, w2, w3, wall_tint, 0.20);
    for (a, b) in [(w0, w1), (w1, w2), (w2, w3), (w3, w0)] {
        canvas.draw_line_3d_thick(a, b, wall_edge, 0.80, 0.02);
    }

    for a in &frame.anchors {
        if !a.is_uca_array {
            canvas.draw_line_3d(
                Vec3::new(a.pos.x, a.pos.y, 0.0),
                a.pos,
                anchor_col,
                0.35,
                0.015,
            );
            canvas.draw_sphere_3d(a.pos, 0.08, anchor_col, 0.30);
        }
    }

    // -------------------------------------------------------------------------
    // 5. 3D SCIENTIFIC CALLOUTS FOR UCA ARRAY & LOCALIZED EMITTERS
    // -------------------------------------------------------------------------
    canvas.draw_3d_callout(
        uca_pos,
        (-168.0, 26.0),
        &format!("{}-ANTENNA KRAKENSDR UCA", frame.music.num_elements),
        Some("MUSIC AoA · 360 DEG (ODD M)"),
        uca_col,
    );

    let offsets = [(-175.0, -76.0), (42.0, 28.0), (34.0, -74.0)];
    for (idx, em) in frame.emitters.iter().enumerate() {
        let max_r = em.ellipsoid_radii_m.iter().copied().fold(0.0_f32, f32::max);
        let title = format!("{} ({:.0} MHz)", em.label, em.freq_mhz);
        let sub = format!(
            "({:.1}, {:.1}, {:.1}) m · 95% +/-{:.2} m",
            em.est_pos.x, em.est_pos.y, em.est_pos.z, max_r
        );
        let off = offsets.get(idx).copied().unwrap_or((36.0, -64.0));
        canvas.draw_3d_callout(em.est_pos, off, &title, Some(&sub), accent);
    }

    // -------------------------------------------------------------------------
    // 6. TOP-RIGHT POLAR MUSIC AoA SPATIAL PSEUDOSPECTRUM ROSE INSET
    // -------------------------------------------------------------------------
    if config.show_music_rose && config.width >= 900 {
        let rose_size = 176;
        let rx = (config.width as i32) - rose_size - 96;
        let ry = 74;
        let cx = (rx + rose_size / 2) as f32;
        let cy = (ry + rose_size / 2) as f32;
        let r_max = (rose_size as f32) * 0.42;

        canvas.fb().fill_rounded_rect_aa(
            rx - 10,
            ry - 24,
            rose_size + 20,
            rose_size + 36,
            6.0,
            Rgb8::new(0x0C, 0x11, 0x19),
            0.88,
            Some((Rgb8::new(0x2F, 0x3C, 0x4E), 0.88)),
        );
        canvas.fb().draw_text_aa(
            rx as f32,
            (ry - 16) as f32,
            "MUSIC AoA SPECTRUM (dB)",
            8.6,
            1.1,
            tokens::TEXT_PRIMARY,
            0.92,
        );

        // Concentric polar rings & crosshair axes
        for frac in [0.33_f32, 0.66, 1.0] {
            canvas.fb().draw_circle_ring_aa(
                cx,
                cy,
                r_max * frac,
                1.0,
                Rgb8::new(0x28, 0x38, 0x4E),
                0.85,
            );
        }
        canvas.fb().hline_alpha(
            (cx - r_max) as i32,
            (cx + r_max) as i32,
            cy as i32,
            Rgb8::new(0x28, 0x38, 0x4E),
            0.65,
        );
        canvas.fb().vline_alpha(
            cx as i32,
            (cy - r_max) as i32,
            (cy + r_max) as i32,
            Rgb8::new(0x28, 0x38, 0x4E),
            0.65,
        );

        // Plot exact 360-degree MUSIC pseudospectrum curve
        let spec = &frame.music.spectrum_db;
        for deg in 0..360 {
            let next = (deg + 1) % 360;
            let v0 = (spec[deg] / 24.0).clamp(0.05, 1.0);
            let v1 = (spec[next] / 24.0).clamp(0.05, 1.0);
            let a0 = (deg as f32).to_radians();
            let a1 = (next as f32).to_radians();
            let x0 = cx + r_max * v0 * a0.cos();
            let y0 = cy - r_max * v0 * a0.sin();
            let x1 = cx + r_max * v1 * a1.cos();
            let y1 = cy - r_max * v1 * a1.sin();
            let col = lut.sample(0.28 + 0.72 * v0.max(v1));
            canvas.fb().draw_line_aa(x0, y0, x1, y1, 1.6, col, 0.95);
        }
        // Highlight detected MUSIC peak bearings
        for &b_deg in &frame.music.peak_bearings_deg {
            let rad = b_deg.to_radians();
            canvas.fb().draw_line_aa(
                cx,
                cy,
                cx + r_max * rad.cos(),
                cy - r_max * rad.sin(),
                1.1,
                accent,
                0.78,
            );
            canvas.fb().fill_circle_aa(
                cx + r_max * rad.cos(),
                cy - r_max * rad.sin(),
                2.8,
                accent,
                0.96,
            );
        }
        canvas.fb().draw_text_aa(
            cx + r_max + 4.0,
            cy - 4.0,
            "0",
            8.0,
            1.0,
            tokens::TEXT_MUTED,
            0.82,
        );
        canvas.fb().draw_text_aa(
            cx - 6.0,
            cy - r_max - 11.0,
            "90",
            8.0,
            1.0,
            tokens::TEXT_MUTED,
            0.82,
        );
    }

    // -------------------------------------------------------------------------
    // 7. STUDIO 3D CHROME, CALIBRATED COLORBAR & AXIS GIZMO
    // -------------------------------------------------------------------------
    let telemetry = format!(
        "4 FTM ANCHORS + {}-EL KRAKENSDR UCA  ·  {} EMITTERS  ·  {} MUSIC PEAKS  ·  95% FISHER ELLIPSOIDS",
        frame.music.num_elements,
        frame.emitters.len(),
        frame.music.peak_bearings_deg.len(),
    );
    let footer_left = format!(
        "ROOM {:.1}x{:.1}x{:.1} m · 802.11mc RTT + COMPLEX HERMITIAN MUSIC · CAM AZ {:.0} DEG · EL {:.0} DEG",
        room.width_m, room.depth_m, room.height_m, config.camera.yaw_deg, config.camera.pitch_deg
    );
    let footer_right = "ACTIVE TRANSMITTERS ONLY · EXPLICIT 95% FISHER COVARIANCE";

    canvas.draw_axis_gizmo(("X (m)", "Y (m)", "Z (m)"), config.palette);
    canvas.draw_studio_chrome(
        frame.source,
        "3D EMITTER LOC",
        &telemetry,
        &footer_left,
        footer_right,
        config.palette,
        "dBm",
        &["-35", "-46", "-57", "-68", "-78"],
    );

    Ok(canvas.into_framebuffer())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::{Localize3DConfig, render_canonical_emitters_3d};
    use crate::sha256::sha256_hex;

    #[test]
    fn canonical_emitters_3d_render_is_valid_and_deterministic() {
        let cfg = Localize3DConfig {
            width: 800,
            height: 600,
            ..Localize3DConfig::default()
        };
        let (f1, fb1) = render_canonical_emitters_3d(cfg).unwrap();
        let (f2, fb2) = render_canonical_emitters_3d(cfg).unwrap();
        assert_eq!(f1, f2);
        let p1 = fb1.to_png_bytes();
        let p2 = fb2.to_png_bytes();
        assert_eq!(&p1[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        assert_eq!(sha256_hex(&p1), sha256_hex(&p2));
    }
}
