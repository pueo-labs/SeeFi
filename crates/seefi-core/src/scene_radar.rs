//! Mode 7: 3D Passive Bistatic Wi-Fi Radar & Mechanical Micro-Doppler Visualization.
//!
//! Renders the complete pure-Rust passive bistatic radar scene inside SeeFi's zero-dependency
//! CPU 3D studio stage (`Canvas3D` + `OrbitCamera`), pairing:
//! - Architectural `6.0 x 5.0 x 2.8 m` two-room stage with translucent interior drywall partition
//! - Dual-channel shared-LO passive receiver geometry (`TX AP`, `REF RX`, `SURV RX`) + `DSI` path
//! - Exact 3D bistatic iso-range ellipsoid contours (`||r - p_TX|| + ||r - p_SURV|| = const`)
//!   passing through the behind-wall non-human mechanical calibration fixture (`TwinBladeRotor`,
//!   `CarriagePendulum`, or `DualTargetContrast`)
//! - Synchronized right-hand dual scientific insets:
//!   1. **Top-Right:** Range–Doppler Cross-Ambiguity Function (`PRE-ECA` / `POST-ECA` / `POST-CLEAN`)
//!   2. **Bottom-Right:** Oversampled Hann STFT Micro-Doppler Spectrogram (`Time [s]` vs `Doppler [Hz]`).

use core::f32::consts::TAU;

use crate::error::CoreError;
use crate::palette::{PaletteKind, PaletteLut, Rgb8, tokens};
use crate::radar::{
    CafDisplayStage, PassiveRadarFrame, RadarFixtureKind, run_canonical_passive_radar,
};
use crate::render::FrameBuffer;
use crate::render3d::{Canvas3D, OrbitCamera, Vec3};
use crate::rti::RtiRoomGeometry;

/// Configuration for rendering Mode 7 (3D Passive Bistatic Wi-Fi Radar & Micro-Doppler).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Radar3DConfig {
    /// Viewport width in physical pixels (minimum `320`).
    pub width: u32,
    /// Viewport height in physical pixels (minimum `240`).
    pub height: u32,
    /// Active colormap (`RadioLight` or CIE-Y-matched `Mono`).
    pub palette: PaletteKind,
    /// Interactive orbit camera pose.
    pub camera: OrbitCamera,
    /// Non-human mechanical calibration fixture simulated in the room.
    pub fixture: RadarFixtureKind,
    /// CAF processing stage shown in the top-right Range–Doppler inset.
    pub caf_stage: CafDisplayStage,
    /// Animation timestamp in seconds (drives mechanical rotor angle & bistatic wavefront pulses).
    pub time_sec: f32,
    /// Show synchronized right-hand Range–Doppler CAF + Micro-Doppler STFT insets.
    pub show_insets: bool,
}

impl Default for Radar3DConfig {
    fn default() -> Self {
        Self {
            width: 1440,
            height: 860,
            palette: PaletteKind::RadioLight,
            camera: OrbitCamera {
                target: Vec3::new(0.45, 0.05, 0.92),
                distance: 10.6,
                yaw_deg: -38.0,
                pitch_deg: 27.0,
                fov_y_deg: 37.0,
            },
            fixture: RadarFixtureKind::TwinBladeRotor,
            caf_stage: CafDisplayStage::PostClean,
            time_sec: 0.0,
            show_insets: true,
        }
    }
}

/// Run the canonical Mode 7 synthetic passive bistatic radar scenario and render in 3D.
pub fn render_canonical_radar_3d(
    config: Radar3DConfig,
) -> Result<(PassiveRadarFrame, FrameBuffer), CoreError> {
    let frame = run_canonical_passive_radar(config.fixture, config.time_sec)?;
    let fb = render_radar_3d(&frame, config)?;
    Ok((frame, fb))
}

/// Render an already-computed `PassiveRadarFrame` inside SeeFi's 3D studio stage.
pub fn render_radar_3d(
    frame: &PassiveRadarFrame,
    config: Radar3DConfig,
) -> Result<FrameBuffer, CoreError> {
    if config.width < 320 || config.height < 240 {
        return Err(CoreError::Render(
            "3D passive radar viewport must be at least 320x240 pixels".to_owned(),
        ));
    }

    let lut = PaletteLut::cached(config.palette);
    let room = RtiRoomGeometry::default();
    let mut canvas = Canvas3D::new(config.width, config.height, config.palette, config.camera);

    let (accent, cyan_col, emerald_col, wall_tint, wall_edge, ellip_secondary) =
        match config.palette {
            PaletteKind::RadioLight => (
                tokens::AMBER_ACCENT,
                Rgb8::new(0x46, 0xC8, 0xE2),
                Rgb8::new(0x52, 0xDC, 0xB8),
                Rgb8::new(0x3B, 0x56, 0x76),
                Rgb8::new(0x6E, 0x92, 0xB8),
                Rgb8::new(0x6C, 0xA8, 0xE8),
            ),
            PaletteKind::Mono => (
                tokens::TEXT_PRIMARY,
                Rgb8::new(0xC0, 0xC0, 0xC0),
                Rgb8::new(0xD8, 0xD8, 0xD8),
                Rgb8::new(0x44, 0x44, 0x44),
                Rgb8::new(0x90, 0x90, 0x90),
                Rgb8::new(0xA4, 0xA4, 0xA4),
            ),
        };

    // -------------------------------------------------------------------------
    // 1. ARCHITECTURAL 3D ROOM SHELL (6.0 x 5.0 x 2.8 m)
    // -------------------------------------------------------------------------
    canvas.draw_room_shell(room.width_m, room.depth_m, room.height_m, config.palette);

    // Physical bistatic geometry in near room (`Y < 0`) viewing through drywall (`Y = 0`)
    let tx_pos = Vec3::new(-1.95, -1.65, 1.35);
    let ref_pos = Vec3::new(-1.35, -1.65, 1.18);
    let surv_pos = Vec3::new(1.75, -1.65, 1.35);

    let primary_pos = match config.fixture {
        RadarFixtureKind::TwinBladeRotor => Vec3::new(-0.20, 1.05, 1.25),
        RadarFixtureKind::CarriagePendulum => {
            let x_shift = 0.45 * (config.time_sec * 0.7).sin();
            Vec3::new(-0.25 + x_shift, 1.05, 1.18)
        }
        RadarFixtureKind::DualTargetContrast => Vec3::new(-0.55, 0.95, 1.20),
        RadarFixtureKind::NullSceneH0 => Vec3::new(0.0, 1.10, 1.15),
    };
    let secondary_pos = Vec3::new(1.15, 1.55, 0.92);

    // -------------------------------------------------------------------------
    // 2. BISTATIC ISO-RANGE ELLIPSOID CONTOURS ON FLOOR & TARGET PLANE
    // -------------------------------------------------------------------------
    let hw = room.width_m * 0.5 - 0.08;
    let hd = room.depth_m * 0.5 - 0.08;

    let draw_bistatic_ellipse =
        |c: &mut Canvas3D, target: Vec3, z_plane: f32, color: Rgb8, alpha: f32, thick: bool| {
            let f1 = (tx_pos.x, tx_pos.y);
            let f2 = (surv_pos.x, surv_pos.y);
            let d1 = ((target.x - f1.0).powi(2) + (target.y - f1.1).powi(2)).sqrt();
            let d2 = ((target.x - f2.0).powi(2) + (target.y - f2.1).powi(2)).sqrt();
            let a = 0.5 * (d1 + d2);
            let cx = 0.5 * (f1.0 + f2.0);
            let cy = 0.5 * (f1.1 + f2.1);
            let focal_c = 0.5 * ((f2.0 - f1.0).powi(2) + (f2.1 - f1.1).powi(2)).sqrt();
            if a <= focal_c + 0.05 {
                return;
            }
            let b = (a * a - focal_c * focal_c).sqrt();
            let segs = 96usize;
            for s in 0..segs {
                let t0 = TAU * (s as f32) / (segs as f32);
                let t1 = TAU * ((s + 1) as f32) / (segs as f32);
                let x0 = cx + a * t0.cos();
                let y0 = cy + b * t0.sin();
                let x1 = cx + a * t1.cos();
                let y1 = cy + b * t1.sin();
                // Keep contour inside the architectural room footprint
                if x0.abs() > hw || y0.abs() > hd || x1.abs() > hw || y1.abs() > hd {
                    continue;
                }
                let p0 = Vec3::new(x0, y0, z_plane);
                let p1 = Vec3::new(x1, y1, z_plane);
                if thick {
                    c.draw_line_3d_thick(p0, p1, color, alpha, 0.022);
                } else {
                    c.draw_line_3d(p0, p1, color, alpha, 0.016);
                }
            }
        };

    if config.fixture != RadarFixtureKind::NullSceneH0 {
        // Primary bistatic iso-range contour (floor shadow + elevated target slice)
        draw_bistatic_ellipse(&mut canvas, primary_pos, 0.025, accent, 0.72, true);
        draw_bistatic_ellipse(&mut canvas, primary_pos, primary_pos.z, accent, 0.42, false);
        // Secondary CLEAN-unmasked contour
        draw_bistatic_ellipse(
            &mut canvas,
            secondary_pos,
            0.025,
            ellip_secondary,
            0.52,
            false,
        );
        draw_bistatic_ellipse(
            &mut canvas,
            secondary_pos,
            secondary_pos.z,
            ellip_secondary,
            0.30,
            false,
        );
    }

    // -------------------------------------------------------------------------
    // 3. BEHIND-WALL NON-HUMAN MECHANICAL CALIBRATION FIXTURES
    // -------------------------------------------------------------------------
    if config.fixture != RadarFixtureKind::NullSceneH0 {
        // Bistatic scattering bounce rays: TX -> Primary Target -> SURV RX
        canvas.draw_line_3d(tx_pos, primary_pos, accent, 0.56, 0.018);
        canvas.draw_line_3d(primary_pos, surv_pos, emerald_col, 0.56, 0.018);
        // Vertical floor drop stem
        canvas.draw_line_3d(
            Vec3::new(primary_pos.x, primary_pos.y, 0.0),
            primary_pos,
            accent,
            0.46,
            0.015,
        );

        // Volumetric Oklab RF scattering halo around primary mechanical fixture
        canvas.draw_volumetric_splat(primary_pos, 0.42, lut.sample(0.88), 0.28);
        canvas.draw_volumetric_splat(primary_pos, 0.22, lut.sample(0.98), 0.34);

        match config.fixture {
            RadarFixtureKind::TwinBladeRotor => {
                // Animated spinning 0.25 m twin-blade aluminum calibration rotor (non-human!)
                let theta = TAU * 2.0 * config.time_sec + 0.55;
                let blade_r = 0.42_f32; // visually legible 0.42 m representation of 0.25 m blade
                let dx = blade_r * theta.cos();
                let dy = blade_r * theta.sin();
                let tip_a = Vec3::new(primary_pos.x + dx, primary_pos.y + dy, primary_pos.z);
                let tip_b = Vec3::new(primary_pos.x - dx, primary_pos.y - dy, primary_pos.z);
                // Rotor disc swept circle
                let ring_segs = 32usize;
                for s in 0..ring_segs {
                    let a0 = TAU * (s as f32) / (ring_segs as f32);
                    let a1 = TAU * ((s + 1) as f32) / (ring_segs as f32);
                    canvas.draw_line_3d(
                        Vec3::new(
                            primary_pos.x + blade_r * a0.cos(),
                            primary_pos.y + blade_r * a0.sin(),
                            primary_pos.z,
                        ),
                        Vec3::new(
                            primary_pos.x + blade_r * a1.cos(),
                            primary_pos.y + blade_r * a1.sin(),
                            primary_pos.z,
                        ),
                        cyan_col,
                        0.42,
                        0.020,
                    );
                }
                // Metallic twin blades + glowing Doppler tips + hub
                canvas.draw_line_3d_thick(tip_a, tip_b, tokens::TEXT_PRIMARY, 0.96, 0.026);
                canvas.draw_sphere_3d(primary_pos, 0.075, accent, 0.40);
                canvas.draw_sphere_3d(tip_a, 0.055, tokens::CLIPPED_PEAK, 0.45);
                canvas.draw_sphere_3d(tip_b, 0.055, cyan_col, 0.45);
                // Tangential tip velocity vectors
                let vx = -0.26 * theta.sin();
                let vy = 0.26 * theta.cos();
                canvas.draw_line_3d_thick(
                    tip_a,
                    Vec3::new(tip_a.x + vx, tip_a.y + vy, tip_a.z),
                    tokens::CLIPPED_PEAK,
                    0.85,
                    0.024,
                );
                canvas.draw_line_3d_thick(
                    tip_b,
                    Vec3::new(tip_b.x - vx, tip_b.y - vy, tip_b.z),
                    cyan_col,
                    0.85,
                    0.024,
                );
            }
            RadarFixtureKind::CarriagePendulum => {
                // Linear belt rail + translating carriage + swinging aluminum pendulum arm
                canvas.draw_line_3d_thick(
                    Vec3::new(-1.10, primary_pos.y, primary_pos.z),
                    Vec3::new(0.60, primary_pos.y, primary_pos.z),
                    wall_edge,
                    0.75,
                    0.018,
                );
                let swing = 0.61 * (TAU * 1.5 * config.time_sec).sin();
                let pend_tip = Vec3::new(
                    primary_pos.x + 0.45 * swing.sin(),
                    primary_pos.y,
                    primary_pos.z - 0.45 * swing.cos(),
                );
                canvas.draw_line_3d_thick(primary_pos, pend_tip, tokens::TEXT_PRIMARY, 0.95, 0.024);
                canvas.draw_sphere_3d(primary_pos, 0.09, accent, 0.42);
                canvas.draw_sphere_3d(pend_tip, 0.065, cyan_col, 0.45);
            }
            RadarFixtureKind::DualTargetContrast => {
                canvas.draw_sphere_3d(primary_pos, 0.11, accent, 0.44);
                canvas.draw_line_3d_thick(
                    primary_pos,
                    Vec3::new(primary_pos.x + 0.35, primary_pos.y - 0.18, primary_pos.z),
                    accent,
                    0.88,
                    0.022,
                );
            }
            RadarFixtureKind::NullSceneH0 => {}
        }

        // Secondary CLEAN-unmasked weak mechanical shuttle target
        canvas.draw_line_3d(tx_pos, secondary_pos, ellip_secondary, 0.30, 0.014);
        canvas.draw_line_3d(secondary_pos, surv_pos, ellip_secondary, 0.30, 0.014);
        canvas.draw_line_3d(
            Vec3::new(secondary_pos.x, secondary_pos.y, 0.0),
            secondary_pos,
            ellip_secondary,
            0.38,
            0.014,
        );
        canvas.draw_volumetric_splat(secondary_pos, 0.24, lut.sample(0.58), 0.24);
        canvas.draw_sphere_3d(secondary_pos, 0.075, ellip_secondary, 0.40);
    }

    // -------------------------------------------------------------------------
    // 4. INTERIOR TRANSLUCENT DRYWALL PARTITION (`Y = 0.0 m`)
    // -------------------------------------------------------------------------
    let wy = room.partition_y_m;
    let (wx0, wx1) = room.partition_x_span;
    let w0 = Vec3::new(wx0, wy, 0.0);
    let w1 = Vec3::new(wx1, wy, 0.0);
    let w2 = Vec3::new(wx1, wy, room.height_m);
    let w3 = Vec3::new(wx0, wy, room.height_m);
    canvas.draw_quad_alpha(w0, w1, w2, w3, wall_tint, 0.20);
    for (a, b) in [(w0, w1), (w1, w2), (w2, w3), (w3, w0)] {
        canvas.draw_line_3d_thick(a, b, wall_edge, 0.80, 0.020);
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
    // 5. DUAL-CHANNEL PASSIVE RADAR FRONT-END NODES (TX AP, REF RX, SURV RX)
    // -------------------------------------------------------------------------
    // TX AP beacon + animated illumination arcs
    canvas.draw_line_3d(
        Vec3::new(tx_pos.x, tx_pos.y, 0.0),
        tx_pos,
        accent,
        0.52,
        0.016,
    );
    canvas.draw_sphere_3d(tx_pos, 0.095, accent, 0.42);
    let phase_shift = (config.time_sec * 0.70).fract();
    for k in 0..3 {
        let r_arc = 0.36 + ((k as f32) + phase_shift) * 0.34;
        let arc_alpha = (0.38 - (k as f32) * 0.09).max(0.08);
        let segs = 20usize;
        for s in 0..segs {
            let a0 = -0.55 + (s as f32 / segs as f32) * 1.10;
            let a1 = -0.55 + ((s + 1) as f32 / segs as f32) * 1.10;
            let p0 = Vec3::new(
                tx_pos.x + r_arc * a0.sin(),
                tx_pos.y + r_arc * a0.cos(),
                tx_pos.z,
            );
            let p1 = Vec3::new(
                tx_pos.x + r_arc * a1.sin(),
                tx_pos.y + r_arc * a1.cos(),
                tx_pos.z,
            );
            canvas.draw_line_3d(p0, p1, accent, arc_alpha, 0.018);
        }
    }

    // Direct Signal Interference (DSI) leakage path TX -> SURV RX & shared-LO coax REF <-> SURV
    canvas.draw_line_3d_thick(tx_pos, ref_pos, cyan_col, 0.72, 0.020);
    canvas.draw_line_3d(tx_pos, surv_pos, tokens::CLIPPED_PEAK, 0.42, 0.016);

    // REF RX & SURV RX beacons
    canvas.draw_line_3d(
        Vec3::new(ref_pos.x, ref_pos.y, 0.0),
        ref_pos,
        cyan_col,
        0.48,
        0.016,
    );
    canvas.draw_sphere_3d(ref_pos, 0.075, cyan_col, 0.40);

    canvas.draw_line_3d(
        Vec3::new(surv_pos.x, surv_pos.y, 0.0),
        surv_pos,
        emerald_col,
        0.52,
        0.016,
    );
    canvas.draw_sphere_3d(surv_pos, 0.090, emerald_col, 0.42);

    // -------------------------------------------------------------------------
    // 6. 3D SCIENTIFIC CALLOUTS (CLEAN NON-OVERLAPPING MUSEUM COMPOSITION)
    // -------------------------------------------------------------------------
    canvas.draw_3d_callout(
        tx_pos,
        (-136.0, 56.0),
        "5.80 GHz TX AP",
        Some("ILLUMINATOR OF OPPORTUNITY"),
        accent,
    );
    canvas.draw_3d_callout(
        ref_pos,
        (-12.0, 68.0),
        "REF RX + ECA",
        Some(&format!("DSI SUPP -{:.1} dB", frame.eca.suppression_db)),
        cyan_col,
    );
    canvas.draw_3d_callout(
        surv_pos,
        (26.0, 44.0),
        "SURV RX (SHARED LO)",
        Some("PASSIVE BISTATIC CH2"),
        emerald_col,
    );
    if config.fixture != RadarFixtureKind::NullSceneH0 {
        let primary_title = match config.fixture {
            RadarFixtureKind::TwinBladeRotor => "TWIN-BLADE AL ROTOR",
            RadarFixtureKind::CarriagePendulum => "CARRIAGE + PENDULUM",
            RadarFixtureKind::DualTargetContrast => "PRIMARY TARGET (0 dB)",
            RadarFixtureKind::NullSceneH0 => "",
        };
        let primary_sub = if let Some(d0) = frame.detections.first() {
            format!("fD {:+.1} Hz · SNR {:.1} dB", d0.doppler_hz, d0.snr_db)
        } else {
            "NON-HUMAN LAB FIXTURE".to_owned()
        };
        canvas.draw_3d_callout(
            primary_pos,
            (-168.0, -78.0),
            primary_title,
            Some(&primary_sub),
            accent,
        );

        let primary_bin = frame.detections.first().map(|d| d.range_bin);
        let sec_det = frame
            .detections
            .iter()
            .find(|d| primary_bin.is_none_or(|pb| d.range_bin.abs_diff(pb) >= 2));
        let sec_sub = if let Some(d1) = sec_det {
            format!("fD {:+.1} Hz · SNR {:.1} dB", d1.doppler_hz, d1.snr_db)
        } else {
            "WEAK SECONDARY REFLECTOR".to_owned()
        };
        canvas.draw_3d_callout(
            secondary_pos,
            (-16.0, -74.0),
            "CLEAN UNMASKED TARGET",
            Some(&sec_sub),
            ellip_secondary,
        );
    }

    // -------------------------------------------------------------------------
    // 7. SYNCHRONIZED RIGHT-HAND DUAL SCIENTIFIC INSETS (CAF + MICRO-DOPPLER STFT)
    // -------------------------------------------------------------------------
    if config.show_insets && config.width >= 960 {
        let map_w = 248;
        let top_h = 148;
        let bot_h = 148;
        let gap_h = 38;
        let map_x = (config.width as i32) - map_w - 98;
        let map_y = 66;
        let total_h = top_h + gap_h + bot_h;

        canvas.fb().fill_rounded_rect_aa(
            map_x - 12,
            map_y - 26,
            map_w + 24,
            total_h + 44,
            6.0,
            Rgb8::new(0x0C, 0x11, 0x19),
            0.90,
            Some((Rgb8::new(0x2F, 0x3C, 0x4E), 0.88)),
        );

        // --- TOP INSET: RANGE-DOPPLER CAF MAP ---
        let active_caf = match config.caf_stage {
            CafDisplayStage::PreEca => &frame.caf_pre_eca,
            CafDisplayStage::PostEca => &frame.caf_post_eca,
            CafDisplayStage::PostClean => &frame.caf_post_clean,
        };
        canvas.fb().draw_text_aa(
            map_x as f32,
            (map_y - 17) as f32,
            &format!("CAF RANGE-DOPPLER · {}", config.caf_stage.badge()),
            8.1,
            1.08,
            tokens::TEXT_PRIMARY,
            0.95,
        );

        let nr = active_caf.num_range_bins.max(1);
        let nd = active_caf.num_doppler_bins.max(1);
        let display_nr = nr.min(28); // zoom into the indoor excess-range band [0..28 bins]
        for py in 0..top_h {
            // Top of inset = larger range, bottom = 0 excess range (standard radar convention)
            let r_f = (1.0 - (py as f32) / ((top_h - 1).max(1) as f32)) * ((display_nr - 1) as f32);
            let r0 = (r_f.floor() as usize).min(nr - 1);
            let r1 = (r0 + 1).min(nr - 1);
            let wr = r_f - (r0 as f32);
            for px in 0..map_w {
                let d_f = ((px as f32) / ((map_w - 1).max(1) as f32)) * ((nd - 1) as f32);
                let d0 = (d_f.floor() as usize).min(nd - 1);
                let d1 = (d0 + 1).min(nd - 1);
                let wd = d_f - (d0 as f32);
                let p00 = active_caf.power_db[r0 * nd + d0];
                let p10 = active_caf.power_db[r0 * nd + d1];
                let p01 = active_caf.power_db[r1 * nd + d0];
                let p11 = active_caf.power_db[r1 * nd + d1];
                let db =
                    (p00 * (1.0 - wd) + p10 * wd) * (1.0 - wr) + (p01 * (1.0 - wd) + p11 * wd) * wr;
                let v = ((db + 42.0) / 42.0).clamp(0.0, 1.0);
                canvas.fb().set_px(map_x + px, map_y + py, lut.sample(v));
            }
        }
        // Subtle dashed 0 Hz ECA clutter-notch centerline
        let zero_px = map_x + map_w / 2;
        for py in (map_y..(map_y + top_h)).step_by(6) {
            canvas
                .fb()
                .vline(zero_px, py, (py + 2).min(map_y + top_h - 1), wall_edge);
        }
        // Pin CLEAN detections with crisp reticles
        if config.caf_stage != CafDisplayStage::PreEca {
            let half_prf = active_caf.prf_hz * 0.5;
            for (idx, det) in frame.detections.iter().take(4).enumerate() {
                if det.range_bin >= display_nr {
                    continue;
                }
                let u = ((det.doppler_hz + half_prf) / active_caf.prf_hz.max(1.0)).clamp(0.0, 1.0);
                let v = ((det.range_bin as f32) / ((display_nr - 1).max(1) as f32)).clamp(0.0, 1.0);
                let cx = map_x + (u * ((map_w - 1) as f32)).round() as i32;
                let cy = map_y + ((1.0 - v) * ((top_h - 1) as f32)).round() as i32;
                let rc = if idx == 0 { accent } else { cyan_col };
                canvas.fb().stroke_rect(cx - 5, cy - 5, 11, 11, rc);
            }
        }
        canvas
            .fb()
            .stroke_rect(map_x - 1, map_y - 1, map_w + 2, top_h + 2, wall_edge);
        canvas.fb().draw_text_aa(
            (map_x + 2) as f32,
            (map_y + top_h + 4) as f32,
            &format!(
                "-{:.0} Hz        0 Hz (ECA)        +{:.0} Hz",
                active_caf.prf_hz * 0.5,
                active_caf.prf_hz * 0.5
            ),
            7.6,
            1.02,
            tokens::TEXT_MUTED,
            0.90,
        );

        // --- BOTTOM INSET: MICRO-DOPPLER STFT SPECTROGRAM ---
        let stft_y = map_y + top_h + gap_h;
        let md = &frame.micro_doppler;
        let flash_str = md
            .estimated_flash_period_sec
            .map_or_else(|| "CONTINUOUS".to_owned(), |p| format!("T={p:.2}s"));
        canvas.fb().draw_text_aa(
            map_x as f32,
            (stft_y - 15) as f32,
            &format!(
                "MICRO-DOPPLER STFT · TIP {:.0} Hz · {flash_str}",
                md.measured_peak_doppler_hz
            ),
            8.1,
            1.08,
            tokens::TEXT_PRIMARY,
            0.95,
        );
        let nt = md.num_time_frames.max(1);
        let nf = md.num_doppler_bins.max(1);
        for py in 0..bot_h {
            // Top = +prf/2, bottom = -prf/2 (smooth bilinear sampling)
            let f_f = (1.0 - (py as f32) / ((bot_h - 1).max(1) as f32)) * ((nf - 1) as f32);
            let f0 = (f_f.floor() as usize).min(nf - 1);
            let f1 = (f0 + 1).min(nf - 1);
            let wf = f_f - (f0 as f32);
            for px in 0..map_w {
                let t_f = ((px as f32) / ((map_w - 1).max(1) as f32)) * ((nt - 1) as f32);
                let t0 = (t_f.floor() as usize).min(nt - 1);
                let t1 = (t0 + 1).min(nt - 1);
                let wt = t_f - (t0 as f32);
                let p00 = md.power_db[f0 * nt + t0];
                let p10 = md.power_db[f0 * nt + t1];
                let p01 = md.power_db[f1 * nt + t0];
                let p11 = md.power_db[f1 * nt + t1];
                let db =
                    (p00 * (1.0 - wt) + p10 * wt) * (1.0 - wf) + (p01 * (1.0 - wt) + p11 * wt) * wf;
                let v = ((db + 28.0) / 28.0).clamp(0.0, 1.0);
                canvas.fb().set_px(map_x + px, stft_y + py, lut.sample(v));
            }
        }
        // Subtle dashed 0 Hz horizontal centerline
        let zero_py = stft_y + bot_h / 2;
        for px in (map_x..(map_x + map_w)).step_by(6) {
            canvas
                .fb()
                .hline(px, (px + 2).min(map_x + map_w - 1), zero_py, wall_edge);
        }
        canvas
            .fb()
            .stroke_rect(map_x - 1, stft_y - 1, map_w + 2, bot_h + 2, wall_edge);
        let span_s = (md.num_time_frames as f32) * md.hop_sec;
        canvas.fb().draw_text_aa(
            (map_x + 2) as f32,
            (stft_y + bot_h + 4) as f32,
            &format!("TIME 0.0 s -> {span_s:.2} s  (HANN 8x STFT)"),
            7.6,
            1.02,
            tokens::TEXT_MUTED,
            0.90,
        );
    }

    // -------------------------------------------------------------------------
    // 8. STUDIO 3D CHROME, CALIBRATED COLORBAR & AXIS GIZMO
    // -------------------------------------------------------------------------
    let telemetry = format!(
        "{:.2} GHz · ECA -{:.1} dB · CLEAN {} DETS · TIP {:.0} Hz · {}",
        frame.config.carrier_hz / 1e9,
        frame.eca.suppression_db,
        frame.detections.len(),
        frame.micro_doppler.measured_peak_doppler_hz,
        frame.fixture.label(),
    );
    let footer_left = format!(
        "STAGE: {} · PRF {:.0} Hz · BW {:.0} MHz · CAM AZ {:.0} DEG · EL {:.0} DEG",
        config.caf_stage.badge(),
        frame.config.prf_hz,
        frame.config.bandwidth_hz / 1e6,
        config.camera.yaw_deg,
        config.camera.pitch_deg,
    );
    let footer_right = "PASSIVE BISTATIC RADAR · DUAL-RX REQUIRED LIVE · NON-HUMAN FIXTURES ONLY";

    canvas.draw_axis_gizmo(("X (m)", "Y (m)", "Z (m)"), config.palette);
    canvas.draw_studio_chrome(
        frame.source,
        "3D PASSIVE BISTATIC RADAR",
        &telemetry,
        &footer_left,
        footer_right,
        config.palette,
        "dB REL",
        &["0.0", "-9.0", "-18.0", "-27.0", "-36.0"],
    );

    Ok(canvas.into_framebuffer())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn canonical_passive_radar_3d_renders_deterministically_across_palettes() {
        let cfg = Radar3DConfig {
            width: 960,
            height: 540,
            ..Radar3DConfig::default()
        };
        let (f1, fb1) = render_canonical_radar_3d(cfg).unwrap();
        let (_, fb2) = render_canonical_radar_3d(cfg).unwrap();
        assert_eq!(fb1.width, 960);
        assert_eq!(fb1.height, 540);
        assert!(!f1.detections.is_empty());
        assert_eq!(fb1.rgb, fb2.rgb);

        let (_, fb_mono) = render_canonical_radar_3d(Radar3DConfig {
            palette: PaletteKind::Mono,
            ..cfg
        })
        .unwrap();
        assert_ne!(fb1.rgb, fb_mono.rgb);
    }
}
