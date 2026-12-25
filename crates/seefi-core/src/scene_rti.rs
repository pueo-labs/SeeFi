//! Mode 2: 3D Through-Wall Radio Tomographic Imaging (RTI) Room Heatmap Visualization.
//!
//! Renders the exact output of `rti::RtiSolver` inside a 3D architectural two-room space:
//! - Translucent interior drywall partition (`DRYWALL · -3.2 dB`) with open doorway
//! - 12 glowing perimeter ESP32-class RF node beacons & 66 criss-crossing Fresnel mesh links
//!   (perturbed links illuminate warm amber proportional to measured `|delta_y|`)
//! - 3D volumetric Oklab attenuation perturbation cloud reconstructed purely from the
//!   Tikhonov-MAP inverse solver + floor iso-attenuation heatmap & uncertainty rings
//! - Top-right 2D orthographic tomographic floorplan inset for exact top-down reading.

use crate::error::CoreError;
use crate::font::measure_text;
use crate::palette::{PaletteKind, PaletteLut, Rgb8, tokens};
use crate::provenance::SourceKind;
use crate::render::FrameBuffer;
use crate::render3d::{Canvas3D, OrbitCamera, Vec3};
use crate::rti::{RtiReconstruction, RtiRoomGeometry, RtiSolver, canonical_rti_scatterers};

/// Configuration for rendering the 3D Through-Wall RTI Room Heatmap.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rti3DConfig {
    /// Viewport width in physical pixels (minimum `320`).
    pub width: u32,
    /// Viewport height in physical pixels (minimum `240`).
    pub height: u32,
    /// Active colormap (`RadioLight` or CIE-Y-matched `Mono`).
    pub palette: PaletteKind,
    /// Interactive orbit camera pose.
    pub camera: OrbitCamera,
    /// Animation / replay timestamp in seconds (drives synthetic walker scenario when offline).
    pub time_sec: f32,
    /// Show top-right 2D orthographic tomographic floorplan inset.
    pub show_minimap: bool,
}

impl Default for Rti3DConfig {
    fn default() -> Self {
        Self {
            width: 1440,
            height: 860,
            palette: PaletteKind::RadioLight,
            camera: OrbitCamera {
                target: Vec3::new(0.05, 0.08, 0.78),
                distance: 10.6,
                yaw_deg: -34.0,
                pitch_deg: 30.0,
                fov_y_deg: 37.0,
            },
            time_sec: 0.0,
            show_minimap: true,
        }
    }
}

/// Run the canonical synthetic through-wall RTI scenario at `config.time_sec` and render in 3D.
pub fn render_canonical_rti_3d(
    config: Rti3DConfig,
) -> Result<(RtiReconstruction, FrameBuffer), CoreError> {
    let solver = RtiSolver::build_default(RtiRoomGeometry::default())?;
    let targets = canonical_rti_scatterers(config.time_sec);
    let seed = 0x5EEF_1010_u64.wrapping_add(((config.time_sec * 10.0).round() as i64) as u64);
    let deltas = solver.simulate_link_deltas(&targets, 0.16, seed);
    let recon = solver.reconstruct(SourceKind::Synthetic, &deltas)?;
    let fb = render_rti_3d(&solver, &recon, config)?;
    Ok((recon, fb))
}

/// Render an already-computed `RtiReconstruction` inside the 3D architectural room.
pub fn render_rti_3d(
    solver: &RtiSolver,
    recon: &RtiReconstruction,
    config: Rti3DConfig,
) -> Result<FrameBuffer, CoreError> {
    if config.width < 320 || config.height < 240 {
        return Err(CoreError::Render(
            "3D RTI viewport must be at least 320x240 pixels".to_owned(),
        ));
    }

    let lut = PaletteLut::cached(config.palette);
    let room = solver.room;
    let mut canvas = Canvas3D::new(config.width, config.height, config.palette, config.camera);

    let (accent, node_col, calm_link_col, wall_tint, wall_edge) = match config.palette {
        PaletteKind::RadioLight => (
            tokens::AMBER_ACCENT,
            Rgb8::new(0x5A, 0xC8, 0xE0),
            Rgb8::new(0x28, 0x4E, 0x6A),
            Rgb8::new(0x3B, 0x56, 0x76),
            Rgb8::new(0x6E, 0x92, 0xB8),
        ),
        PaletteKind::Mono => (
            tokens::TEXT_PRIMARY,
            Rgb8::new(0xD8, 0xD8, 0xD8),
            Rgb8::new(0x46, 0x46, 0x46),
            Rgb8::new(0x44, 0x44, 0x44),
            Rgb8::new(0x90, 0x90, 0x90),
        ),
    };

    // -------------------------------------------------------------------------
    // 1. ARCHITECTURAL 3D ROOM SHELL + FLOOR TOMOGRAPHIC ATTENUATION HEATMAP
    // -------------------------------------------------------------------------
    canvas.draw_room_shell(room.width_m, room.depth_m, room.height_m, config.palette);

    // Subtle glowing floor-level tomographic intensity projection (`Z = 0.015 m`)
    let norm_max = recon.max_value.max(1.25);
    let dx = room.width_m / (solver.nx as f32);
    let dy = room.depth_m / (solver.ny as f32);
    for iy in 0..solver.ny {
        let cy = solver.ys[iy];
        for ix in 0..solver.nx {
            let v = (recon.field[iy * solver.nx + ix] / norm_max).clamp(0.0, 1.0);
            if v < 0.10 {
                continue;
            }
            let cx = solver.xs[ix];
            let c = lut.sample(v);
            let p0 = Vec3::new(cx - dx * 0.5, cy - dy * 0.5, 0.014);
            let p1 = Vec3::new(cx + dx * 0.5, cy - dy * 0.5, 0.014);
            let p2 = Vec3::new(cx + dx * 0.5, cy + dy * 0.5, 0.014);
            let p3 = Vec3::new(cx - dx * 0.5, cy + dy * 0.5, 0.014);
            canvas.draw_quad_alpha(p0, p1, p2, p3, c, (v * 0.72).min(0.75));
        }
    }

    // -------------------------------------------------------------------------
    // 2. 66 CRISS-CROSSING RF MESH LINKS (PERTURBED LINKS GLOW WARM AMBER)
    // -------------------------------------------------------------------------
    let z_ring = room.sensor_z_m;
    for (li, link) in solver.links.iter().enumerate() {
        let na = solver.nodes[link.a];
        let nb = solver.nodes[link.b];
        let pa = Vec3::new(na.x_m, na.y_m, z_ring);
        let pb = Vec3::new(nb.x_m, nb.y_m, z_ring);
        let delta = recon.link_deltas_db.get(li).copied().unwrap_or(0.0);

        if delta > 0.75 {
            let v = ((delta - 0.5) / 3.8).clamp(0.25, 1.0);
            let c = lut.sample(0.45 + 0.55 * v);
            let alpha = (0.28 + 0.58 * v).min(0.88);
            canvas.draw_line_3d_thick(pa, pb, c, alpha, 0.018);
        } else {
            // Subtle calm Fresnel mesh background lines
            canvas.draw_line_3d(pa, pb, calm_link_col, 0.14, 0.01);
        }
    }

    // -------------------------------------------------------------------------
    // 3. 3D VOLUMETRIC OKLAB RF ATTENUATION CLOUD (RECONSTRUCTED FROM `field`)
    // -------------------------------------------------------------------------
    // Layered vertical Fresnel torso-height volumetric splats (strictly from inverse field `x_hat`)
    let z_layers: [(f32, f32, f32); 5] = [
        (0.32, 0.24, 0.45),
        (0.68, 0.30, 0.85),
        (1.05, 0.33, 1.00),
        (1.42, 0.28, 0.82),
        (1.74, 0.22, 0.42),
    ];
    for iy in 0..solver.ny {
        let cy = solver.ys[iy];
        for ix in 0..solver.nx {
            let v = (recon.field[iy * solver.nx + ix] / norm_max).clamp(0.0, 1.0);
            if v < 0.16 {
                continue;
            }
            let cx = solver.xs[ix];
            let c = lut.sample((0.18 + 0.82 * v).min(1.0));
            let base_i = (v - 0.14).powf(1.22) * 0.30;
            for &(zl, rad, z_weight) in &z_layers {
                canvas.draw_volumetric_splat(
                    Vec3::new(cx, cy, zl),
                    rad * (0.85 + 0.35 * v),
                    c,
                    base_i * z_weight,
                );
            }
        }
    }

    // -------------------------------------------------------------------------
    // 4. NOMINAL UNCERTAINTY RINGS & VERTICAL PIN DROPS ON HOTSPOTS
    // -------------------------------------------------------------------------
    for hs in &recon.hotspots {
        let ring_steps = 40usize;
        let r = hs.uncertainty_radius_m;
        for k in 0..ring_steps {
            let a0 = (k as f32 / ring_steps as f32) * core::f32::consts::TAU;
            let a1 = ((k + 1) as f32 / ring_steps as f32) * core::f32::consts::TAU;
            let p0 = Vec3::new(hs.x_m + r * a0.cos(), hs.y_m + r * a0.sin(), 0.03);
            let p1 = Vec3::new(hs.x_m + r * a1.cos(), hs.y_m + r * a1.sin(), 0.03);
            canvas.draw_line_3d_thick(p0, p1, accent, 0.82, 0.025);
        }
        // Subtle vertical metrology stem from floor center to cloud peak
        canvas.draw_line_3d(
            Vec3::new(hs.x_m, hs.y_m, 0.03),
            Vec3::new(hs.x_m, hs.y_m, 1.85),
            accent,
            0.55,
            0.025,
        );
        canvas.draw_sphere_3d(
            Vec3::new(hs.x_m, hs.y_m, 1.08),
            0.085,
            tokens::CLIPPED_PEAK,
            0.38,
        );
    }

    // -------------------------------------------------------------------------
    // 5. INTERIOR TRANSLUCENT DRYWALL PARTITION WALL (THROUGH-WALL DEMO!)
    // -------------------------------------------------------------------------
    let wy = room.partition_y_m;
    let (wx0, wx1) = room.partition_x_span;
    let w0 = Vec3::new(wx0, wy, 0.0);
    let w1 = Vec3::new(wx1, wy, 0.0);
    let w2 = Vec3::new(wx1, wy, room.height_m);
    let w3 = Vec3::new(wx0, wy, room.height_m);

    canvas.draw_quad_alpha(w0, w1, w2, w3, wall_tint, 0.24);
    for (a, b) in [(w0, w1), (w1, w2), (w2, w3), (w3, w0)] {
        canvas.draw_line_3d_thick(a, b, wall_edge, 0.85, 0.02);
    }
    // Subtle architectural wall stud hairlines along drywall panel
    let mut sx = wx0 + 0.85;
    while sx < wx1 - 0.2 {
        canvas.draw_line_3d(
            Vec3::new(sx, wy, 0.0),
            Vec3::new(sx, wy, room.height_m),
            wall_edge,
            0.26,
            0.015,
        );
        sx += 0.85;
    }

    // -------------------------------------------------------------------------
    // 6. 12 PERIMETER ESP32 NODE BEACONS (WITH STANDOFF MASTS TO FLOOR)
    // -------------------------------------------------------------------------
    for node in &solver.nodes {
        let base = Vec3::new(node.x_m, node.y_m, 0.0);
        let top = Vec3::new(node.x_m, node.y_m, node.z_m);
        canvas.draw_line_3d(base, top, node_col, 0.42, 0.015);
        canvas.draw_sphere_3d(top, 0.075, node_col, 0.32);
    }

    // -------------------------------------------------------------------------
    // 7. 3D SCIENTIFIC CALLOUTS (DRYWALL PARTITION + RECONSTRUCTED HOTSPOTS)
    // -------------------------------------------------------------------------
    canvas.draw_3d_callout(
        Vec3::new(-2.45, wy, room.height_m * 0.82),
        (-160.0, -34.0),
        "INTERIOR DRYWALL",
        Some(&format!(
            "STATIC -{:.1} dB PARTITION",
            room.partition_loss_db
        )),
        wall_edge,
    );

    for (idx, hs) in recon.hotspots.iter().enumerate() {
        let title = if hs.behind_wall {
            format!("THROUGH-WALL CLOUD #{}", idx + 1)
        } else {
            format!("ATTENUATION CLOUD #{}", idx + 1)
        };
        let sub = format!(
            "({:.2}, {:.2}) m · +/-{:.2} m · {:.1} {}",
            hs.x_m,
            hs.y_m,
            hs.uncertainty_radius_m,
            hs.peak_attenuation,
            // A live mesh reports the loss of one person, the fixture a density.
            if recon.source == SourceKind::Synthetic {
                "dB/m"
            } else {
                "dB"
            }
        );
        let offset = if hs.behind_wall {
            (-60.0, -108.0)
        } else {
            (46.0, -76.0)
        };
        canvas.draw_3d_callout(
            Vec3::new(hs.x_m, hs.y_m, 1.48),
            offset,
            &title,
            Some(&sub),
            accent,
        );
    }

    // -------------------------------------------------------------------------
    // 8. TOP-RIGHT 2D ORTHOGRAPHIC TOMOGRAPHIC FLOORPLAN INSET
    // -------------------------------------------------------------------------
    if config.show_minimap && config.width >= 900 {
        let map_w = 186;
        let map_h = 155;
        let map_x = (config.width as i32) - map_w - 96;
        let map_y = 74;

        canvas.fb().fill_rounded_rect_aa(
            map_x - 10,
            map_y - 24,
            map_w + 20,
            map_h + 36,
            6.0,
            Rgb8::new(0x0C, 0x11, 0x19),
            0.88,
            Some((Rgb8::new(0x2F, 0x3C, 0x4E), 0.88)),
        );
        let map_title = format!(
            "TOP-DOWN RTI SLICE ({:.1}x{:.1} m)",
            room.width_m, room.depth_m
        );
        canvas.fb().draw_text_aa(
            map_x as f32,
            (map_y - 16) as f32,
            &map_title,
            8.6,
            1.1,
            tokens::TEXT_PRIMARY,
            0.92,
        );
        canvas
            .fb()
            .fill_rect(map_x, map_y, map_w, map_h, Rgb8::new(0x05, 0x0A, 0x13));

        // Render exact tomographic pixel matrix top-down (Y+ at top of floorplan)
        for py in 0..map_h {
            let iy = (((map_h - 1 - py) as usize) * solver.ny) / (map_h as usize);
            let iy = iy.min(solver.ny - 1);
            for px in 0..map_w {
                let ix = ((px as usize) * solver.nx) / (map_w as usize);
                let ix = ix.min(solver.nx - 1);
                let v = (recon.field[iy * solver.nx + ix] / norm_max).clamp(0.0, 1.0);
                let c = lut.sample(v);
                canvas.fb().set_px(map_x + px, map_y + py, c);
            }
        }
        // Draw drywall partition bar on top-down inset
        let to_mx = |x: f32| -> i32 {
            map_x + (((x + room.width_m * 0.5) / room.width_m) * (map_w as f32)).round() as i32
        };
        let to_my = |y: f32| -> i32 {
            map_y
                + ((1.0 - (y + room.depth_m * 0.5) / room.depth_m) * (map_h as f32)).round() as i32
        };
        let wy_px = to_my(room.partition_y_m);
        canvas.fb().hline(to_mx(wx0), to_mx(wx1), wy_px, wall_edge);
        canvas
            .fb()
            .hline(to_mx(wx0), to_mx(wx1), wy_px + 1, wall_edge);

        // Draw 12 perimeter nodes & hotspot uncertainty circles on inset
        for node in &solver.nodes {
            canvas.fb().fill_circle_aa(
                to_mx(node.x_m) as f32,
                to_my(node.y_m) as f32,
                2.5,
                node_col,
                0.95,
            );
        }
        for hs in &recon.hotspots {
            let rx_px = (hs.uncertainty_radius_m / room.width_m) * (map_w as f32);
            canvas.fb().draw_circle_ring_aa(
                to_mx(hs.x_m) as f32,
                to_my(hs.y_m) as f32,
                rx_px,
                1.2,
                accent,
                0.92,
            );
        }
        canvas
            .fb()
            .stroke_rect(map_x - 1, map_y - 1, map_w + 2, map_h + 2, wall_edge);
    }

    // -------------------------------------------------------------------------
    // 9. STUDIO 3D CHROME, CALIBRATED COLORBAR & AXIS GIZMO
    // -------------------------------------------------------------------------
    let active_links = recon.link_deltas_db.iter().filter(|&&d| d > 0.75).count();
    let base_telemetry = format!(
        "{} NODES ({}/{} LINKS · {} PERTURBED)  ·  TIKHONOV-MAP  ·  HOTSPOTS {}",
        solver.nodes.len(),
        recon.online_links,
        solver.links.len(),
        active_links,
        recon.hotspots.len(),
    );
    let telemetry = match recon.log_ts_ms {
        Some(ms) => {
            let mins = ms / 60_000;
            let secs = (ms % 60_000) / 1_000;
            let tenths = (ms % 1_000) / 100;
            format!("T+{mins:02}:{secs:02}.{tenths}  ·  {base_telemetry}")
        }
        None => base_telemetry,
    };
    let footer_left = format!(
        "ROOM {:.1}x{:.1}x{:.1} m · DRYWALL -{:.1} dB · CAM AZ {:.0} DEG · EL {:.0} DEG",
        room.width_m,
        room.depth_m,
        room.height_m,
        room.partition_loss_db,
        config.camera.yaw_deg,
        config.camera.pitch_deg
    );
    let footer_right = "PHYSICAL RF ATTENUATION FIELD · NO CAMERA · NO SILHOUETTES";

    let t0 = format!("{norm_max:.1}");
    let t1 = format!("{:.1}", norm_max * 0.75);
    let t2 = format!("{:.1}", norm_max * 0.50);
    let t3 = format!("{:.1}", norm_max * 0.25);
    let t4 = "0.0";

    canvas.draw_axis_gizmo(("X (m)", "Y (m)", "Z (m)"), config.palette);
    canvas.draw_studio_chrome(
        recon.source,
        "3D RTI THROUGH-WALL",
        &telemetry,
        &footer_left,
        footer_right,
        config.palette,
        "dB/m",
        &[&t0, &t1, &t2, &t3, t4],
    );

    let _ = measure_text("", 10.0);
    Ok(canvas.into_framebuffer())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::{Rti3DConfig, render_canonical_rti_3d};
    use crate::sha256::sha256_hex;

    #[test]
    fn canonical_rti_3d_render_is_valid_and_deterministic() {
        let cfg = Rti3DConfig {
            width: 800,
            height: 600,
            ..Rti3DConfig::default()
        };
        let (r1, fb1) = render_canonical_rti_3d(cfg).unwrap();
        let (r2, fb2) = render_canonical_rti_3d(cfg).unwrap();
        assert_eq!(r1, r2);
        let p1 = fb1.to_png_bytes();
        let p2 = fb2.to_png_bytes();
        assert_eq!(&p1[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        assert_eq!(sha256_hex(&p1), sha256_hex(&p2));
    }
}
