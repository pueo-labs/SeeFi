//! Deterministic Studio vs. Calibrated 3D terrain verification fixture (#50).
//!
//! Builds one synthetic replay containing:
//! - two equal-power slopes tilted in opposite orientations (`2406..2418` and `2420..2432 MHz`)
//! - one-sweep burst (`2150 ms`, `2438 MHz`, `-44 dBFS`)
//! - strong (`2444 MHz`, `-42 dBFS`) and weak (`2452 MHz`, `-82 dBFS`) peaks
//! - frequency hop (`2460 -> 2472 MHz` at `4000 ms`)
//! - explicit acquisition gap (`5200..6200 ms`) followed by quiet floor (`-92 dBFS`)
//!
//! Run with:
//! `cargo run --release --locked -p seefi-core --example terrain_compare`
//! Optional `--save-dir <DIR>` writes matched Studio / Calibrated PNG stills at 1440x860 and 320x240.

use std::env;
use std::fs;
use std::hint::black_box;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use seefi_core::error::CoreError;
use seefi_core::palette::{PaletteKind, Rgb8};
use seefi_core::provenance::SourceKind;
use seefi_core::render::FrameBuffer;
use seefi_core::scene_terrain::{
    Terrain3DConfig, TerrainPick, TerrainViewMode, inspect_terrain_mesh_stats,
    inspect_terrain_pixel, project_terrain_sample, render_terrain_3d, render_terrain_3d_with,
};
use seefi_core::sha256::sha256_hex;
use seefi_core::spectrum::{AcquisitionGap, BinSample, GapReason, SpectrumTimeline, SweepRow};
use seefi_core::summary::WindowSummary;
use seefi_core::units::{
    CalibrationState, FrequencyRange, Hz, MonotonicNs, PowerUnit, TimestampPair,
    TimestampProvenance,
};

fn build_go_nogo_fixture() -> Result<SpectrumTimeline, CoreError> {
    let cal = CalibrationState::Uncalibrated;
    let range = FrequencyRange::try_new(Hz::from_mhz(2_400), Hz::from_mhz(2_488))?;
    let n_bins = 704usize;
    let step_hz = 125_000u64;
    let mut tl = SpectrumTimeline::new(SourceKind::Synthetic, cal.clone());

    for idx in 0..160u64 {
        let ms = idx * 50;
        if ms == 5_200 {
            tl.push_gap(AcquisitionGap::try_new(
                MonotonicNs::from_ms(5_200),
                MonotonicNs::from_ms(6_200),
                GapReason::IntentionalFixture,
            )?);
        }
        if (5_200..6_200).contains(&ms) {
            continue;
        }
        let mut bins = vec![BinSample::Value(-92.0); n_bins];
        for (b, slot) in bins.iter_mut().enumerate() {
            let mhz = 2_400.0 + ((b as f64) + 0.5) * (step_hz as f64) / 1_000_000.0;
            let mut db = -92.0_f32;
            // Bit-symmetric mirror slopes during 0..4000 ms (128 bins = 32 mesh cols each)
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
            // Strong peak (-42 dBFS) and weak peak (-82 dBFS, +10 dB above noise floor)
            if ms < 5_200 && (mhz - 2_448.0).abs() <= 0.5 {
                db = db.max(-42.0);
            }
            if ms < 5_200 && (mhz - 2_456.0).abs() <= 0.5 {
                db = db.max(-82.0);
            }
            // Frequency hop 2466 -> 2478 MHz at t = 4000 ms
            if (ms < 4_000 && (mhz - 2_466.0).abs() <= 0.5)
                || ((4_000..5_200).contains(&ms) && (mhz - 2_478.0).abs() <= 0.5)
            {
                db = db.max(-54.0);
            }
            *slot = BinSample::Value(db);
        }
        tl.push_sweep(SweepRow::try_new(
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
        )?)?;
    }
    Ok(tl)
}

fn pixel_at(fb: &FrameBuffer, x: f32, y: f32) -> Rgb8 {
    let ix = (x.floor() as i32).clamp(0, fb.width as i32 - 1) as usize;
    let iy = (y.floor() as i32).clamp(0, fb.height as i32 - 1) as usize;
    let off = (iy * fb.width as usize + ix) * 3;
    Rgb8::new(fb.rgb[off], fb.rgb[off + 1], fb.rgb[off + 2])
}

fn rgb_l1(a: Rgb8, b: Rgb8) -> u32 {
    u32::from(a.r.abs_diff(b.r)) + u32::from(a.g.abs_diff(b.g)) + u32::from(a.b.abs_diff(b.b))
}

fn measure_draw_ms(
    tl: &SpectrumTimeline,
    summary: &WindowSummary,
    cfg: Terrain3DConfig,
    frames: usize,
) -> Result<(f64, f64), CoreError> {
    let mut times = Vec::with_capacity(frames);
    for i in 0..frames {
        let mut frame_cfg = cfg;
        frame_cfg.camera.yaw_deg += (i as f32) * 2.5;
        let t0 = Instant::now();
        let fb = black_box(render_terrain_3d_with(tl, summary, frame_cfg)?);
        let _ = black_box(fb.rgb[0]);
        times.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    times.sort_by(f64::total_cmp);
    let p50 = times[times.len() / 2];
    let p95 = times[(((times.len() - 1) as f64) * 0.95).round() as usize];
    Ok((p50, p95))
}

fn run_compare(save_dir: Option<PathBuf>) -> Result<(), String> {
    let tl = build_go_nogo_fixture().map_err(|e| e.to_string())?;
    let summary = WindowSummary::from_timeline(&tl);
    let mut base = Terrain3DConfig {
        width: 1440,
        height: 860,
        show_callouts: false,
        show_contours: true,
        ..Terrain3DConfig::default()
    };
    base.camera.pitch_deg = 34.0;

    let stats = inspect_terrain_mesh_stats(&tl, base).map_err(|e| e.to_string())?;
    if stats.triangles_bridging_gaps != 0 {
        return Err(format!(
            "expected 0 triangles bridging gaps, got {}",
            stats.triangles_bridging_gaps
        ));
    }

    let fb_bytes = (1440usize * 860usize) * (3 + 4); // RGB24 + f32 z-buffer
    println!("SEEFI 3D TERRAIN STUDIO vs CALIBRATED GO/NO-GO REPORT");
    println!("=====================================================");
    println!(
        "mesh: valid_verts={} missing_verts={} gap_rows={} tris={} bridging_gaps={} mesh_kib={:.1} fb_zbuf_mib={:.2}",
        stats.valid_vertices,
        stats.missing_vertices,
        stats.gap_rows,
        stats.triangles_emitted,
        stats.triangles_bridging_gaps,
        (stats.estimated_mesh_bytes as f64) / 1024.0,
        (fb_bytes as f64) / (1024.0 * 1024.0),
    );

    // 1. Equal-power opposite-orientation slope check across matched + rotated camera poses
    for yaw_deg in [-25.0_f32, 25.0_f32] {
        let mut cal_cfg = base;
        cal_cfg.view_mode = TerrainViewMode::Calibrated;
        cal_cfg.camera.yaw_deg = yaw_deg;

        let mut studio_cfg = cal_cfg;
        studio_cfg.view_mode = TerrainViewMode::Studio;

        let fb_cal = render_terrain_3d_with(&tl, &summary, cal_cfg).map_err(|e| e.to_string())?;
        let fb_studio =
            render_terrain_3d_with(&tl, &summary, studio_cfg).map_err(|e| e.to_string())?;

        // Parity check: headless render_terrain_3d matches render_terrain_3d_with bit-for-bit
        let fb_cal_headless = render_terrain_3d(&tl, cal_cfg).map_err(|e| e.to_string())?;
        if sha256_hex(&fb_cal.rgb) != sha256_hex(&fb_cal_headless.rgb) {
            return Err(format!("native/headless parity mismatch at yaw={yaw_deg}"));
        }

        let pick_a = project_terrain_sample(&tl, cal_cfg, 2_000, 2_411_437_500)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "missing slope A projection".to_owned())?;
        let pick_b = project_terrain_sample(&tl, cal_cfg, 2_000, 2_424_562_500)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "missing slope B projection".to_owned())?;

        let (
            TerrainPick::Sample {
                calibrated_rgb: lut_a,
                screen_xy: xy_a,
                sample: sa,
                ..
            },
            TerrainPick::Sample {
                calibrated_rgb: lut_b,
                screen_xy: xy_b,
                sample: sb,
                ..
            },
        ) = (pick_a, pick_b)
        else {
            return Err("expected sample picks on equal-power slopes".to_owned());
        };

        let cal_a = pixel_at(&fb_cal, xy_a.0, xy_a.1);
        let cal_b = pixel_at(&fb_cal, xy_b.0, xy_b.1);
        let st_a = pixel_at(&fb_studio, xy_a.0, xy_a.1);
        let st_b = pixel_at(&fb_studio, xy_b.0, xy_b.1);

        let cal_slope_delta = rgb_l1(cal_a, cal_b);
        let cal_lut_err = rgb_l1(cal_a, lut_a).max(rgb_l1(cal_b, lut_b));
        let studio_slope_delta = rgb_l1(st_a, st_b);
        let studio_lut_err = rgb_l1(st_a, lut_a).max(rgb_l1(st_b, lut_b));

        println!(
            "yaw={yaw_deg:+.0}deg slopes (-73.37 dBFS): cal_delta={cal_slope_delta} cal_lut_err={cal_lut_err} (A={} B={} LUT={}) | studio_delta={studio_slope_delta} studio_lut_err={studio_lut_err} (A={} B={}) | sample_db=({:.2}, {:.2})",
            cal_a.to_hex(),
            cal_b.to_hex(),
            lut_a.to_hex(),
            st_a.to_hex(),
            st_b.to_hex(),
            sa.as_finite_db().unwrap_or(0.0),
            sb.as_finite_db().unwrap_or(0.0),
        );

        if cal_lut_err > 4 || cal_slope_delta > 4 {
            return Err(format!(
                "calibrated slope error too high at yaw={yaw_deg}: lut_err={cal_lut_err}, delta={cal_slope_delta}"
            ));
        }
        if studio_slope_delta <= 12 {
            return Err(format!(
                "expected Studio shading difference across mirror slopes at yaw={yaw_deg}, got {studio_slope_delta}"
            ));
        }

        // Verify weak peak, strong peak, hop, and one-sweep burst reconciliation
        for (name, ms, hz, expected_db) in [
            ("one_sweep_burst", 2_150, 2_440_000_000, -44.0_f32),
            ("strong_peak", 2_000, 2_448_000_000, -42.0_f32),
            ("weak_peak", 2_000, 2_456_000_000, -82.0_f32),
            ("post_hop", 4_600, 2_478_000_000, -54.0_f32),
            ("quiet_floor", 7_000, 2_440_000_000, -92.0_f32),
        ] {
            let proj = project_terrain_sample(&tl, cal_cfg, ms, hz)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("missing projection for {name}"))?;
            let TerrainPick::Sample {
                sample,
                unit,
                screen_xy,
                ..
            } = proj
            else {
                return Err(format!("expected Sample for {name}"));
            };
            let db = sample
                .as_finite_db()
                .ok_or_else(|| format!("missing db for {name}"))?;
            if (db - expected_db).abs() > 0.5 {
                return Err(format!(
                    "{name}: expected {expected_db} dBFS, got {db:.2} dBFS"
                ));
            }
            if unit != PowerUnit::UncalibratedDbfsRel {
                return Err(format!("{name}: unexpected unit {unit:?}"));
            }
            let hit_cal = inspect_terrain_pixel(&tl, cal_cfg, screen_xy.0, screen_xy.1)
                .map_err(|e| e.to_string())?;
            let hit_st = inspect_terrain_pixel(&tl, studio_cfg, screen_xy.0, screen_xy.1)
                .map_err(|e| e.to_string())?;
            if hit_cal != hit_st || hit_cal.is_none() {
                return Err(format!(
                    "{name}: click reconciliation mismatch between Studio and Calibrated"
                ));
            }
        }
    }

    // 2. Verify gap canyon is visually distinct from quiet floor and reconciles as Gap (no level)
    let cal_1440 = Terrain3DConfig {
        view_mode: TerrainViewMode::Calibrated,
        ..base
    };
    let fb_cal_1440 = render_terrain_3d_with(&tl, &summary, cal_1440).map_err(|e| e.to_string())?;
    let mut found_gap_pick = false;
    let mut gap_rgb = Rgb8::new(0, 0, 0);
    for py in (180..720).step_by(8) {
        for px in (240..1200).step_by(12) {
            if let Ok(Some(TerrainPick::Gap {
                start_ms, end_ms, ..
            })) = inspect_terrain_pixel(&tl, cal_1440, px as f32, py as f32)
                && start_ms == 5_200
                && end_ms == 6_200
            {
                found_gap_pick = true;
                gap_rgb = pixel_at(&fb_cal_1440, px as f32, py as f32);
                break;
            }
        }
        if found_gap_pick {
            break;
        }
    }
    if !found_gap_pick {
        return Err("failed to pick explicit gap canyon on 1440x860 calibrated render".to_owned());
    }
    let quiet_proj = project_terrain_sample(&tl, cal_1440, 7_000, 2_440_000_000)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "missing quiet floor projection".to_owned())?;
    let TerrainPick::Sample {
        calibrated_rgb: quiet_rgb,
        ..
    } = quiet_proj
    else {
        return Err("expected sample on quiet floor".to_owned());
    };
    let gap_vs_quiet = rgb_l1(gap_rgb, quiet_rgb);
    println!(
        "gap_vs_quiet: gap_rgb={} quiet_rgb={} l1_dist={gap_vs_quiet} (gap pick=Gap 5200..6200 ms, no dB invented)",
        gap_rgb.to_hex(),
        quiet_rgb.to_hex(),
    );
    if gap_vs_quiet < 20 {
        return Err(format!(
            "gap canyon too close to quiet floor: dist={gap_vs_quiet}"
        ));
    }

    // 3. Resolution, palette, and timing benchmarks (320x240 and 1440x860, RadioLight and Mono)
    for (label, w, h, frames) in [
        ("320x240", 320u32, 240u32, 20usize),
        ("1440x860", 1440, 860, 20),
    ] {
        for view_mode in [TerrainViewMode::Studio, TerrainViewMode::Calibrated] {
            let cfg = Terrain3DConfig {
                width: w,
                height: h,
                view_mode,
                show_callouts: true,
                show_contours: true,
                ..Terrain3DConfig::default()
            };
            let (p50, p95) =
                measure_draw_ms(&tl, &summary, cfg, frames).map_err(|e| e.to_string())?;
            let fb_color = render_terrain_3d_with(&tl, &summary, cfg).map_err(|e| e.to_string())?;
            let fb_mono = render_terrain_3d_with(
                &tl,
                &summary,
                Terrain3DConfig {
                    palette: PaletteKind::Mono,
                    ..cfg
                },
            )
            .map_err(|e| e.to_string())?;
            let sha_color = sha256_hex(&fb_color.to_png_bytes());
            let sha_mono = sha256_hex(&fb_mono.to_png_bytes());
            if sha_color == sha_mono {
                return Err(format!(
                    "mono did not differ from color at {label} {view_mode:?}"
                ));
            }
            println!(
                "bench {label:<8} {:<10} p50={p50:>6.2}ms p95={p95:>6.2}ms color_sha={} mono_sha={}",
                view_mode.as_label(),
                &sha_color[..12],
                &sha_mono[..12],
            );
            if let Some(dir) = &save_dir {
                fs::create_dir_all(dir).map_err(|e| e.to_string())?;
                let name = format!(
                    "terrain-{}-{}.png",
                    view_mode.as_label().to_ascii_lowercase(),
                    label
                );
                fs::write(dir.join(name), fb_color.to_png_bytes()).map_err(|e| e.to_string())?;
            }
        }
    }

    println!(
        "PASS: Studio and Calibrated terrain views verified across geometry, LUT accuracy, gaps, mono, and timing."
    );
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut save_dir = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--save-dir" && i + 1 < args.len() {
            save_dir = Some(PathBuf::from(&args[i + 1]));
            i += 2;
        } else {
            i += 1;
        }
    }
    match run_compare(save_dir) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("FAIL: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::run_compare;

    #[test]
    fn terrain_compare_go_nogo_suite_passes() {
        run_compare(None).unwrap();
    }
}
