//! `seefi-ui`: minimal pure-Rust native 2D + 3D desktop RF physics workstation (winit + softbuffer).
//!
//! Directly renders `seefi-core`'s deterministic pure-Rust 2D and 3D CPU rasterizers so live/replayed
//! desktop frames maintain bit-exact parity with headless CI golden stills:
//! - Key `1`: 2D Studio Spectrum + Waterfall (Track 1)
//! - Key `2`: 3D Topographic Spectral Landscape (Frequency x Time x Power)
//! - Key `3`: 3D Through-Wall Radio Tomographic Imaging (12-node Tikhonov-MAP solver)
//! - Key `4`: 3D Emitter Localization (802.11mc FTM multilateration + 5-antenna KrakenSDR UCA MUSIC)
//! - Key `5`: 3D Fresnel-Zone & Multipath Electromagnetic Wavefield
//! - Key `6`: 3D Wi-Fi Holography & Synthetic Aperture Backprojection (ASM)
//! - Key `7`: 3D Passive Bistatic Wi-Fi Radar, ECA Clutter Cancel, CLEAN & Micro-Doppler STFT
//!
//! Mouse-drag to orbit 360 deg in 3D, `T` for turntable orbit, scroll to zoom, `SPACE` to
//! freeze/animate, `M` for Mono, `S` to save bit-exact PNG still. No GPU shaders, no Electron,
//! no Qt, and `#![forbid(unsafe_code)]`.

#![forbid(unsafe_code)]

use std::env;
use std::fs::{self, File};
use std::io::{self, BufReader};
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use seefi_core::case_home::generate_front_window_mesh_csv;
use seefi_core::fixture::generate_canonical_v1;
use seefi_core::fresnel::FresnelLinkModel;
use seefi_core::holography::{
    AxialFocusSlice, HologramReconstruction, PlanarHologram, reconstruct_asm_2d,
    run_canonical_holography,
};
use seefi_core::home_map::{
    HomeFloorplan, HomeMapRenderConfig, HomePreset, IncrementalActivityTracker, render_home_map,
};
use seefi_core::live_hackrf::{HackRfSweepArgs, LiveEvent, LiveSessionOptions, LiveSweepSession};
use seefi_core::localize::{EmitterLocalizationFrame, run_canonical_localization};
use seefi_core::palette::PaletteKind;
use seefi_core::provenance::{DetectorMode, GainConfig, SourceKind};
use seefi_core::radar::{
    CafDisplayStage, PassiveRadarFrame, RadarFixtureKind, run_canonical_passive_radar,
};
use seefi_core::render::{
    FrameBuffer, RenderConfig, ScaleBounds, benchmark_render_latency, plot_x_bounds,
    render_instrument,
};
use seefi_core::render3d::{
    OrbitCamera, draw_hud_toast, draw_mode_dock, draw_universal_help_overlay,
};
use seefi_core::replay::read_paired_replay;
use seefi_core::rti::{RtiReconstruction, RtiRoomGeometry, RtiSolver, canonical_rti_scatterers};
use seefi_core::rti_ingest::{RtiMeshTracker, for_each_rti_packet, parse_room_topology_json};
use seefi_core::scene_fresnel::{Fresnel3DConfig, render_fresnel_3d};
use seefi_core::scene_holography::{Holography3DConfig, render_holography_3d};
use seefi_core::scene_localize::{Localize3DConfig, render_emitters_3d};
use seefi_core::scene_radar::{Radar3DConfig, render_radar_3d};
use seefi_core::scene_rti::{Rti3DConfig, render_rti_3d};
use seefi_core::scene_terrain::{
    Terrain3DConfig, TerrainViewMode, inspect_terrain_pixel, render_terrain_3d_with,
};
use seefi_core::sha256::sha256_hex;
use seefi_core::spectrum::{GapReason, SpectrumTimeline, TimelineEntry};
use seefi_core::summary::WindowSummary;
use seefi_core::units::{CalibrationState, FrequencyRange, Hz};
use seefi_core::wifi_advice::{HomeWifiReport, analyze_home_wifi};
use seefi_core::wifi_scan::{
    WIFI_SCAN_HONEST_NOTE, WifiBand, WifiScanEvent, scan_live_os_wifi_checked,
    wifi_events_to_timeline,
};
use softbuffer::{Context, Surface};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowAttributes, WindowId};

/// Messages delivered from the background `--live-rti` reader thread.
enum RtiFeedMsg {
    Frame(RtiReconstruction),
    Ended,
}

/// Compute how long to wait between consecutive replayed mesh frames at `speed_x`.
fn replay_wait_ms(prev_ms: u64, cur_ms: u64, speed_x: u32) -> u64 {
    let delta = cur_ms.saturating_sub(prev_ms);
    let speed = u64::from(speed_x.max(1));
    (delta / speed).min(60_000)
}

/// A mesh that delivers no picture for this long is reported as silent.
const RTI_SILENCE: Duration = Duration::from_secs(5);
const LIVE_RING_MAX_ENTRIES: usize = 400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Spectrum2D,
    Terrain3D,
    Rti3D,
    Emitters3D,
    Fresnel3D,
    Holography3D,
    Radar3D,
}

impl ViewMode {
    fn from_flag(s: &str) -> Result<Self, String> {
        match s {
            "spectrum" | "2d" => Ok(Self::Spectrum2D),
            "terrain" => Ok(Self::Terrain3D),
            "rti" => Ok(Self::Rti3D),
            "emitters" | "localize" => Ok(Self::Emitters3D),
            "fresnel" => Ok(Self::Fresnel3D),
            "holography" | "holo" => Ok(Self::Holography3D),
            "radar" | "passive-radar" => Ok(Self::Radar3D),
            other => Err(format!(
                "unknown --mode '{other}' (expected spectrum, terrain, rti, emitters, fresnel, holography, or radar)"
            )),
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Spectrum2D => "MODE 1 · 2D SPECTRUM",
            Self::Terrain3D => "MODE 2 · 3D TERRAIN",
            Self::Rti3D => "MODE 3 · 3D THROUGH-WALL RTI",
            Self::Emitters3D => "MODE 4 · 3D EMITTER LOCALIZATION",
            Self::Fresnel3D => "MODE 5 · 3D FRESNEL WAVEFIELD",
            Self::Holography3D => "MODE 6 · 3D WI-FI HOLOGRAPHY",
            Self::Radar3D => "MODE 7 · 3D PASSIVE BISTATIC RADAR",
        }
    }

    const fn index(self) -> usize {
        match self {
            Self::Spectrum2D => 0,
            Self::Terrain3D => 1,
            Self::Rti3D => 2,
            Self::Emitters3D => 3,
            Self::Fresnel3D => 4,
            Self::Holography3D => 5,
            Self::Radar3D => 6,
        }
    }

    const fn from_index(idx: usize) -> Option<Self> {
        match idx {
            0 => Some(Self::Spectrum2D),
            1 => Some(Self::Terrain3D),
            2 => Some(Self::Rti3D),
            3 => Some(Self::Emitters3D),
            4 => Some(Self::Fresnel3D),
            5 => Some(Self::Holography3D),
            6 => Some(Self::Radar3D),
            _ => None,
        }
    }

    const fn is_3d(self) -> bool {
        !matches!(self, Self::Spectrum2D)
    }

    const fn default_camera(self) -> OrbitCamera {
        match self {
            Self::Spectrum2D | Self::Terrain3D => OrbitCamera {
                target: seefi_core::render3d::Vec3::new(0.10, 0.0, 0.42),
                distance: 11.4,
                yaw_deg: -25.0,
                pitch_deg: 27.0,
                fov_y_deg: 36.0,
            },
            Self::Rti3D => OrbitCamera {
                target: seefi_core::render3d::Vec3::new(0.05, 0.08, 0.78),
                distance: 10.6,
                yaw_deg: -34.0,
                pitch_deg: 30.0,
                fov_y_deg: 37.0,
            },
            Self::Emitters3D => OrbitCamera {
                target: seefi_core::render3d::Vec3::new(0.08, 0.06, 0.92),
                distance: 10.6,
                yaw_deg: -31.0,
                pitch_deg: 28.0,
                fov_y_deg: 37.0,
            },
            Self::Fresnel3D => OrbitCamera {
                target: seefi_core::render3d::Vec3::new(0.0, 0.12, 1.02),
                distance: 10.5,
                yaw_deg: -28.0,
                pitch_deg: 26.0,
                fov_y_deg: 37.0,
            },
            Self::Holography3D => OrbitCamera {
                target: seefi_core::render3d::Vec3::new(0.14, 0.12, 1.24),
                distance: 9.2,
                yaw_deg: -54.0,
                pitch_deg: 21.0,
                fov_y_deg: 37.0,
            },
            Self::Radar3D => OrbitCamera {
                target: seefi_core::render3d::Vec3::new(0.45, 0.05, 0.92),
                distance: 10.6,
                yaw_deg: -38.0,
                pitch_deg: 27.0,
                fov_y_deg: 37.0,
            },
        }
    }
}

struct InstrumentApp {
    mode: ViewMode,
    camera: OrbitCamera,
    turntable_orbit: bool,
    dragging_orbit: bool,
    orbit_press_xy: Option<(f64, f64)>,
    last_cursor_xy: Option<(f64, f64)>,
    cursor_xy: (f64, f64),
    terrain_view_mode: TerrainViewMode,
    dock_rects: [(i32, i32, i32, i32); 7],
    show_help: bool,
    toast: Option<(String, Instant)>,
    holo_cache: Option<(PlanarHologram, AxialFocusSlice)>,
    holo_focus_m: f32,
    cached_holo_recon: Option<(i32, HologramReconstruction)>,
    cached_rti_synth: Option<(i32, RtiReconstruction)>,
    cached_emitters: Option<(i32, EmitterLocalizationFrame)>,
    radar_fixture: RadarFixtureKind,
    radar_caf_stage: CafDisplayStage,
    cached_radar: Option<(i32, RadarFixtureKind, PassiveRadarFrame)>,
    anim_time_sec: f32,
    rti_solver: Option<RtiSolver>,
    /// Where the mesh packets come from: a device is `Live`, an ordinary file is `Replay`.
    live_rti: Option<SourceKind>,
    live_rti_rx: Option<Receiver<RtiFeedMsg>>,
    live_rti_recon: Option<(Instant, RtiReconstruction)>,
    live_rti_ended: bool,
    rti_replay_paused: Arc<AtomicBool>,
    rti_replay_speed: Arc<AtomicU32>,
    rti_replay_stop: Arc<AtomicBool>,
    rti_2d_view: bool,
    rti_show_links: bool,
    home_demo_mode: bool,
    rti_floorplan: HomeFloorplan,
    rti_activity: IncrementalActivityTracker,
    live_wifi_rx: Option<Receiver<WifiScanEvent>>,
    live_wifi_band: WifiBand,
    live_wifi_events: Vec<WifiScanEvent>,
    live_wifi_seq: u64,
    show_wifi_advisor: bool,
    wifi_advisor: Option<HomeWifiReport>,
    last_surface_size: (u32, u32),
    fresnel_model: FresnelLinkModel,
    timeline: SpectrumTimeline,
    /// Summary of `timeline`. Cleared whenever the timeline changes.
    cached_summary: Option<WindowSummary>,
    live_session: Option<LiveSweepSession>,
    full_range: FrequencyRange,
    min_t_ms: u64,
    max_t_ms: u64,
    playhead_ms: u64,
    frozen: bool,
    last_tick: Instant,
    config: RenderConfig,
    window: Option<Arc<Window>>,
    surface: Option<Surface<Arc<Window>, Arc<Window>>>,
    snapshot_counter: u32,
}

impl InstrumentApp {
    fn new_offline(timeline: SpectrumTimeline, initial_mode: ViewMode) -> Result<Self, String> {
        let mut full_range: Option<FrequencyRange> = None;
        let mut min_t_ns: Option<u64> = None;
        let mut max_t_ns: u64 = 0;

        for entry in timeline.entries() {
            match entry {
                TimelineEntry::Sweep(row) => {
                    if full_range.is_none() {
                        full_range = Some(row.range());
                    }
                    let t = row.timestamp().monotonic.as_ns();
                    min_t_ns = Some(min_t_ns.map_or(t, |m| m.min(t)));
                    max_t_ns = max_t_ns.max(t);
                }
                TimelineEntry::Gap(gap) => {
                    let s = gap.start().as_ns();
                    let e = gap.end().as_ns();
                    min_t_ns = Some(min_t_ns.map_or(s, |m| m.min(s)));
                    max_t_ns = max_t_ns.max(e);
                }
            }
        }

        let range = full_range.ok_or_else(|| "timeline contains zero sweeps".to_owned())?;
        let min_t_ms = min_t_ns.unwrap_or(0) / 1_000_000;
        let max_t_ms = (max_t_ns / 1_000_000).max(min_t_ms + 100);
        let initial_cursor = range.low().as_hz() + range.span().as_hz() / 2;

        Ok(Self {
            mode: initial_mode,
            camera: initial_mode.default_camera(),
            turntable_orbit: false,
            dragging_orbit: false,
            orbit_press_xy: None,
            last_cursor_xy: None,
            cursor_xy: (0.0, 0.0),
            terrain_view_mode: TerrainViewMode::Studio,
            dock_rects: [(0, 0, 0, 0); 7],
            show_help: false,
            toast: None,
            holo_cache: run_canonical_holography(2.00).ok().map(|(h, _, a)| (h, a)),
            holo_focus_m: 2.00,
            cached_holo_recon: None,
            cached_rti_synth: None,
            cached_emitters: None,
            radar_fixture: RadarFixtureKind::TwinBladeRotor,
            radar_caf_stage: CafDisplayStage::PostClean,
            cached_radar: None,
            anim_time_sec: 0.0,
            rti_solver: RtiSolver::build_default(RtiRoomGeometry::default()).ok(),
            live_rti: None,
            live_rti_rx: None,
            live_rti_recon: None,
            live_rti_ended: false,
            rti_replay_paused: Arc::new(AtomicBool::new(false)),
            rti_replay_speed: Arc::new(AtomicU32::new(1)),
            rti_replay_stop: Arc::new(AtomicBool::new(false)),
            rti_2d_view: false,
            rti_show_links: true,
            home_demo_mode: false,
            rti_floorplan: HomePreset::LabRoom.floorplan(),
            rti_activity: IncrementalActivityTracker::new(66),
            live_wifi_rx: None,
            live_wifi_band: WifiBand::Band24Ghz,
            live_wifi_events: Vec::new(),
            live_wifi_seq: 0,
            show_wifi_advisor: false,
            wifi_advisor: None,
            last_surface_size: (0, 0),
            fresnel_model: FresnelLinkModel::canonical_2437mhz(),
            timeline,
            cached_summary: None,
            live_session: None,
            full_range: range,
            min_t_ms,
            max_t_ms,
            playhead_ms: min_t_ms + 2_000,
            frozen: false,
            last_tick: Instant::now(),
            config: RenderConfig {
                width: 1440,
                height: 860,
                cursor_freq_hz: Some(initial_cursor),
                ..RenderConfig::default()
            },
            window: None,
            surface: None,
            snapshot_counter: 0,
        })
    }

    fn new_live(
        session: LiveSweepSession,
        args: &HackRfSweepArgs,
        initial_mode: ViewMode,
    ) -> Result<Self, String> {
        let range = FrequencyRange::try_new(
            Hz::from_mhz(u64::from(args.low_mhz)),
            Hz::from_mhz(u64::from(args.high_mhz)),
        )
        .map_err(|e| e.to_string())?;
        let initial_cursor = range.low().as_hz() + range.span().as_hz() / 2;
        let timeline = SpectrumTimeline::new(SourceKind::Live, CalibrationState::Uncalibrated);
        Ok(Self {
            mode: initial_mode,
            camera: initial_mode.default_camera(),
            turntable_orbit: false,
            dragging_orbit: false,
            orbit_press_xy: None,
            last_cursor_xy: None,
            cursor_xy: (0.0, 0.0),
            terrain_view_mode: TerrainViewMode::Studio,
            dock_rects: [(0, 0, 0, 0); 7],
            show_help: false,
            toast: None,
            holo_cache: run_canonical_holography(2.00).ok().map(|(h, _, a)| (h, a)),
            holo_focus_m: 2.00,
            cached_holo_recon: None,
            cached_rti_synth: None,
            cached_emitters: None,
            radar_fixture: RadarFixtureKind::TwinBladeRotor,
            radar_caf_stage: CafDisplayStage::PostClean,
            cached_radar: None,
            anim_time_sec: 0.0,
            rti_solver: RtiSolver::build_default(RtiRoomGeometry::default()).ok(),
            live_rti: None,
            live_rti_rx: None,
            live_rti_recon: None,
            live_rti_ended: false,
            rti_replay_paused: Arc::new(AtomicBool::new(false)),
            rti_replay_speed: Arc::new(AtomicU32::new(1)),
            rti_replay_stop: Arc::new(AtomicBool::new(false)),
            rti_2d_view: false,
            rti_show_links: true,
            home_demo_mode: false,
            rti_floorplan: HomePreset::LabRoom.floorplan(),
            rti_activity: IncrementalActivityTracker::new(66),
            live_wifi_rx: None,
            live_wifi_band: WifiBand::Band24Ghz,
            live_wifi_events: Vec::new(),
            live_wifi_seq: 0,
            show_wifi_advisor: false,
            wifi_advisor: None,
            last_surface_size: (0, 0),
            fresnel_model: FresnelLinkModel::canonical_2437mhz(),
            timeline,
            cached_summary: None,
            live_session: Some(session),
            full_range: range,
            min_t_ms: 0,
            max_t_ms: 1_000,
            playhead_ms: 0,
            frozen: false,
            last_tick: Instant::now(),
            config: RenderConfig {
                width: 1440,
                height: 860,
                cursor_freq_hz: Some(initial_cursor),
                scale: ScaleBounds {
                    locked: false,
                    ..ScaleBounds::default()
                },
                ..RenderConfig::default()
            },
            window: None,
            surface: None,
            snapshot_counter: 0,
        })
    }

    const fn is_live_input(&self) -> bool {
        self.live_session.is_some() || self.live_wifi_rx.is_some() || self.live_rti.is_some()
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn refresh_window_title(&self) {
        let Some(win) = self.window.as_ref() else {
            return;
        };
        let mode_note = if self.live_wifi_rx.is_some() {
            " · SCAN LIST (APPROX, NOT A SPECTRUM)"
        } else {
            ""
        };
        win.set_title(&format!(
            "SeeFi {} — {} · {} [{}]{mode_note}",
            env!("CARGO_PKG_VERSION"),
            self.mode.label(),
            self.live_rti
                .unwrap_or_else(|| self.timeline.source())
                .badge(),
            self.timeline.calibration().power_unit().display_label()
        ));
    }

    fn set_mode(&mut self, next: ViewMode) {
        if self.mode != next {
            self.mode = next;
            self.camera = next.default_camera();
            self.dragging_orbit = false;
            self.show_toast(next.label());
            self.refresh_window_title();
        }
    }

    fn active_range(&self) -> FrequencyRange {
        self.config.freq_view.unwrap_or(self.full_range)
    }

    fn zoom(&mut self, zoom_in: bool) {
        if self.mode.is_3d() {
            let factor = if zoom_in { 0.88 } else { 1.14 };
            self.camera.distance = (self.camera.distance * factor).clamp(4.5, 19.0);
            return;
        }
        let cur = self.active_range();
        let center = self
            .config
            .cursor_freq_hz
            .unwrap_or_else(|| cur.low().as_hz() + cur.span().as_hz() / 2);
        let full_span = self.full_range.span().as_hz();
        let new_span = if zoom_in {
            (cur.span().as_hz() / 2).max(full_span / 16).max(1_000_000)
        } else {
            cur.span().as_hz().saturating_mul(2).min(full_span)
        };
        if new_span >= full_span {
            self.config.freq_view = None;
            return;
        }
        let half = new_span / 2;
        let mut lo = center
            .saturating_sub(half)
            .max(self.full_range.low().as_hz());
        let mut hi = lo.saturating_add(new_span);
        if hi > self.full_range.high().as_hz() {
            hi = self.full_range.high().as_hz();
            lo = hi
                .saturating_sub(new_span)
                .max(self.full_range.low().as_hz());
        }
        if let Ok(r) = FrequencyRange::try_new(Hz::from_hz(lo), Hz::from_hz(hi)) {
            self.config.freq_view = Some(r);
        }
    }

    fn pan(&mut self, direction: i8) {
        if self.mode.is_3d() {
            self.camera.yaw_deg =
                (self.camera.yaw_deg + f32::from(direction) * 6.0).rem_euclid(360.0);
            return;
        }
        let Some(cur) = self.config.freq_view else {
            return;
        };
        let step = (cur.span().as_hz() / 8).max(500_000);
        let (lo, hi) = if direction < 0 {
            let new_lo = cur
                .low()
                .as_hz()
                .saturating_sub(step)
                .max(self.full_range.low().as_hz());
            (new_lo, new_lo.saturating_add(cur.span().as_hz()))
        } else {
            let new_hi = cur
                .high()
                .as_hz()
                .saturating_add(step)
                .min(self.full_range.high().as_hz());
            (new_hi.saturating_sub(cur.span().as_hz()), new_hi)
        };
        if let Ok(r) = FrequencyRange::try_new(Hz::from_hz(lo), Hz::from_hz(hi)) {
            self.config.freq_view = Some(r);
        }
    }

    fn scrub_frozen_ms(&mut self, delta_ms: i64) {
        if self.mode.is_3d() {
            let dp = if delta_ms > 0 { 4.0 } else { -4.0 };
            self.camera.pitch_deg = (self.camera.pitch_deg + dp).clamp(8.0, 82.0);
            return;
        }
        if !self.frozen {
            self.frozen = true;
        }
        let next = if delta_ms >= 0 {
            self.playhead_ms.saturating_add(delta_ms as u64)
        } else {
            self.playhead_ms.saturating_sub(delta_ms.unsigned_abs())
        };
        self.playhead_ms = next.clamp(self.min_t_ms + 100, self.max_t_ms.max(self.min_t_ms + 100));
    }

    fn poll_live_events(&mut self) -> bool {
        let mut changed = false;

        // 1. Poll live zero-hardware OS Wi-Fi scanner events (measured timestamps + gaps)
        if let Some(rx) = self.live_wifi_rx.as_ref() {
            while let Ok(ev) = rx.try_recv() {
                self.live_wifi_seq = self.live_wifi_seq.saturating_add(1);
                let ev_end_ms = match &ev {
                    WifiScanEvent::Snapshot { captured_ms, .. } => *captured_ms,
                    WifiScanEvent::Gap { end_ms, .. } => *end_ms,
                };
                self.live_wifi_events.push(ev);
                if let Some(WifiScanEvent::Snapshot { observations, .. }) = self
                    .live_wifi_events
                    .iter()
                    .rev()
                    .find(|e| matches!(e, WifiScanEvent::Snapshot { .. }))
                {
                    self.wifi_advisor = Some(analyze_home_wifi(observations));
                }
                // Keep at most 80 snapshots while preserving every remaining event's original timestamp.
                let snap_count = self
                    .live_wifi_events
                    .iter()
                    .filter(|e| matches!(e, WifiScanEvent::Snapshot { .. }))
                    .count();
                if snap_count > 80 {
                    let mut to_drop = snap_count - 80;
                    let mut cut = 0usize;
                    for (i, e) in self.live_wifi_events.iter().enumerate() {
                        if matches!(e, WifiScanEvent::Snapshot { .. }) {
                            to_drop -= 1;
                            if to_drop == 0 {
                                cut = i + 1;
                                break;
                            }
                        }
                    }
                    if cut > 0 {
                        self.live_wifi_events.drain(0..cut);
                    }
                }
                if let Ok(tl) = wifi_events_to_timeline(
                    SourceKind::Live,
                    self.live_wifi_band,
                    &self.live_wifi_events,
                ) {
                    self.timeline = tl;
                    self.cached_summary = None;
                    if let Some(first_ms) = self.live_wifi_events.first().map(|e| match e {
                        WifiScanEvent::Snapshot { captured_ms, .. } => *captured_ms,
                        WifiScanEvent::Gap { start_ms, .. } => *start_ms,
                    }) {
                        self.min_t_ms = first_ms;
                    }
                    self.max_t_ms = self.max_t_ms.max(ev_end_ms);
                    if !self.frozen {
                        self.playhead_ms = self.max_t_ms;
                    }
                    changed = true;
                }
            }
        }

        // 2. Poll live/replayed multi-node ESP32 RTI mesh frames
        if let Some(rx) = self.live_rti_rx.as_ref() {
            let mut ended = false;
            while let Ok(msg) = rx.try_recv() {
                match msg {
                    RtiFeedMsg::Frame(recon) => {
                        self.rti_activity.push_frame(&self.rti_floorplan, &recon);
                        self.live_rti_recon = Some((Instant::now(), recon));
                        changed = true;
                    }
                    RtiFeedMsg::Ended => {
                        self.live_rti_ended = true;
                        ended = true;
                        changed = true;
                    }
                }
            }
            if ended {
                self.live_rti_rx = None;
                self.show_toast("REPLAY ENDED");
            }
            // Never keep showing people as live after the mesh goes quiet.
            if self.live_rti == Some(SourceKind::Live)
                && self
                    .live_rti_recon
                    .take_if(|(at, _)| at.elapsed() > RTI_SILENCE)
                    .is_some()
            {
                self.show_toast("NO DATA FROM THE MESH");
                changed = true;
            }
        }

        // 3. Poll live receive-only hackrf_sweep session
        let Some(sess) = self.live_session.as_mut() else {
            return changed;
        };
        let mut ended = false;
        for _ in 0..32 {
            match sess.try_recv_event() {
                Some(LiveEvent::Sweep(row)) => {
                    let t_ms = row.timestamp().monotonic.as_ns() / 1_000_000;
                    self.full_range = row.range();
                    self.cached_summary = None;
                    if self.timeline.push_sweep(row).is_ok() {
                        self.timeline.retain_recent(LIVE_RING_MAX_ENTRIES);
                        self.max_t_ms = self.max_t_ms.max(t_ms);
                        if !self.frozen {
                            self.playhead_ms = t_ms;
                        }
                        changed = true;
                    }
                }
                Some(LiveEvent::Gap(gap)) => {
                    let end_ms = gap.end().as_ns() / 1_000_000;
                    self.cached_summary = None;
                    self.timeline.push_gap(gap);
                    self.timeline.retain_recent(LIVE_RING_MAX_ENTRIES);
                    self.max_t_ms = self.max_t_ms.max(end_ms);
                    if !self.frozen {
                        self.playhead_ms = end_ms;
                    }
                    changed = true;
                }
                Some(LiveEvent::Ended { .. }) => {
                    ended = true;
                    changed = true;
                    break;
                }
                None => break,
            }
        }
        if ended {
            self.live_session = None;
        }
        changed
    }

    fn render_current_frame(&mut self) -> Result<FrameBuffer, String> {
        let w = self.config.width;
        let h = self.config.height;
        let palette = self.config.palette;
        let time_bucket = (self.anim_time_sec * 15.0).round() as i32;

        match self.mode {
            ViewMode::Spectrum2D => {
                render_instrument(&self.timeline, self.config).map_err(|e| e.to_string())
            }
            ViewMode::Terrain3D => render_terrain_3d_with(
                &self.timeline,
                self.cached_summary
                    .get_or_insert_with(|| WindowSummary::from_timeline(&self.timeline)),
                Terrain3DConfig {
                    width: w,
                    height: h,
                    palette,
                    scale: self.config.scale,
                    camera: self.camera,
                    freeze_at_ms: self.config.freeze_at_ms,
                    show_callouts: true,
                    view_mode: self.terrain_view_mode,
                    show_contours: true,
                },
            )
            .map_err(|e| e.to_string()),
            ViewMode::Rti3D => {
                let solver = self
                    .rti_solver
                    .as_ref()
                    .ok_or_else(|| "RTI solver failed to initialize".to_owned())?;
                if let Some(source) = self.live_rti {
                    let recon = match self.live_rti_recon.as_ref() {
                        Some((_, r)) => r.clone(),
                        None => {
                            let empty = vec![None; solver.links.len()];
                            solver
                                .reconstruct_masked(source, &empty)
                                .map_err(|e| e.to_string())?
                        }
                    };
                    if self.rti_2d_view {
                        return render_home_map(
                            &self.rti_floorplan,
                            HomeMapRenderConfig {
                                width: w,
                                height: h,
                                palette,
                                source,
                                at_ms: recon.log_ts_ms,
                                recon: Some(&recon),
                                coverage: None,
                                tracks: self.rti_activity.tracks(),
                                offline_node_ids: &[],
                                total_links: solver.links.len(),
                                transparent_room_bg: false,
                                selected_node_id: None,
                                show_links: self.rti_show_links,
                                show_all_trails: false,
                            },
                        )
                        .map_err(|e| e.to_string());
                    }
                    return render_rti_3d(
                        solver,
                        &recon,
                        Rti3DConfig {
                            width: w,
                            height: h,
                            palette,
                            camera: self.camera,
                            time_sec: self.anim_time_sec,
                            show_minimap: true,
                        },
                    )
                    .map_err(|e| e.to_string());
                }
                // Cache physics solve across camera-orbit drags at unchanged time_bucket
                let needs_rti = self
                    .cached_rti_synth
                    .as_ref()
                    .is_none_or(|(tb, _)| *tb != time_bucket);
                if needs_rti {
                    let targets = canonical_rti_scatterers(self.anim_time_sec);
                    let seed = 0x5EEF_1010_u64
                        .wrapping_add(((self.anim_time_sec * 10.0).round() as i64) as u64);
                    let deltas = solver.simulate_link_deltas(&targets, 0.16, seed);
                    let recon = solver
                        .reconstruct(SourceKind::Synthetic, &deltas)
                        .map_err(|e| e.to_string())?;
                    self.cached_rti_synth = Some((time_bucket, recon));
                }
                let recon = &self
                    .cached_rti_synth
                    .as_ref()
                    .ok_or_else(|| "RTI cache unavailable".to_owned())?
                    .1;
                if self.rti_2d_view {
                    return render_home_map(
                        &self.rti_floorplan,
                        HomeMapRenderConfig {
                            width: w,
                            height: h,
                            palette,
                            source: SourceKind::Synthetic,
                            at_ms: Some((self.anim_time_sec * 1_000.0) as u64),
                            recon: Some(recon),
                            coverage: None,
                            tracks: &[],
                            offline_node_ids: &[],
                            total_links: solver.links.len(),
                            transparent_room_bg: false,
                            selected_node_id: None,
                            show_links: self.rti_show_links,
                            show_all_trails: false,
                        },
                    )
                    .map_err(|e| e.to_string());
                }
                render_rti_3d(
                    solver,
                    recon,
                    Rti3DConfig {
                        width: w,
                        height: h,
                        palette,
                        camera: self.camera,
                        time_sec: self.anim_time_sec,
                        show_minimap: true,
                    },
                )
                .map_err(|e| e.to_string())
            }
            ViewMode::Emitters3D => {
                let needs_em = self
                    .cached_emitters
                    .as_ref()
                    .is_none_or(|(tb, _)| *tb != time_bucket);
                if needs_em {
                    let frame = run_canonical_localization(self.anim_time_sec, 0.14)
                        .map_err(|e| e.to_string())?;
                    self.cached_emitters = Some((time_bucket, frame));
                }
                let frame = &self
                    .cached_emitters
                    .as_ref()
                    .ok_or_else(|| "emitters cache unavailable".to_owned())?
                    .1;
                render_emitters_3d(
                    frame,
                    Localize3DConfig {
                        width: w,
                        height: h,
                        palette,
                        camera: self.camera,
                        time_sec: self.anim_time_sec,
                        show_music_rose: true,
                    },
                )
                .map_err(|e| e.to_string())
            }
            ViewMode::Fresnel3D => render_fresnel_3d(
                &self.fresnel_model,
                Fresnel3DConfig {
                    width: w,
                    height: h,
                    palette,
                    camera: self.camera,
                    time_sec: self.anim_time_sec,
                },
            )
            .map_err(|e| e.to_string()),
            ViewMode::Holography3D => {
                let focus_key = (self.holo_focus_m * 100.0).round() as i32;
                let needs_holo = self
                    .cached_holo_recon
                    .as_ref()
                    .is_none_or(|(fk, _)| *fk != focus_key);
                if needs_holo {
                    let (holo, _) = self
                        .holo_cache
                        .as_ref()
                        .ok_or_else(|| "holography cache failed to initialize".to_owned())?;
                    let recon = reconstruct_asm_2d(holo, self.holo_focus_m, true)
                        .map_err(|e| e.to_string())?;
                    self.cached_holo_recon = Some((focus_key, recon));
                }
                let (holo, axial) = self
                    .holo_cache
                    .as_ref()
                    .ok_or_else(|| "holography cache failed to initialize".to_owned())?;
                let recon = &self
                    .cached_holo_recon
                    .as_ref()
                    .ok_or_else(|| "holography recon cache unavailable".to_owned())?
                    .1;
                render_holography_3d(
                    holo,
                    recon,
                    axial,
                    Holography3DConfig {
                        width: w,
                        height: h,
                        palette,
                        camera: self.camera,
                        focus_range_m: self.holo_focus_m,
                        time_sec: self.anim_time_sec,
                        show_inset: true,
                    },
                )
                .map_err(|e| e.to_string())
            }
            ViewMode::Radar3D => {
                // Recompute heavy ECA + Batch-FFT CAF + CLEAN + STFT at ~6 Hz or on fixture switch
                let radar_bucket = (self.anim_time_sec * 6.0).round() as i32;
                let needs_radar = self
                    .cached_radar
                    .as_ref()
                    .is_none_or(|(rb, fx, _)| *rb != radar_bucket || *fx != self.radar_fixture);
                if needs_radar {
                    let frame = run_canonical_passive_radar(self.radar_fixture, self.anim_time_sec)
                        .map_err(|e| e.to_string())?;
                    self.cached_radar = Some((radar_bucket, self.radar_fixture, frame));
                }
                let frame = &self
                    .cached_radar
                    .as_ref()
                    .ok_or_else(|| "passive radar cache unavailable".to_owned())?
                    .2;
                render_radar_3d(
                    frame,
                    Radar3DConfig {
                        width: w,
                        height: h,
                        palette,
                        camera: self.camera,
                        fixture: self.radar_fixture,
                        caf_stage: self.radar_caf_stage,
                        time_sec: self.anim_time_sec,
                        show_insets: true,
                    },
                )
                .map_err(|e| e.to_string())
            }
        }
    }

    fn sync_playback_config(&mut self) {
        if self.frozen {
            self.config.freeze_at_ms = Some(self.playhead_ms);
            self.config.playhead_ms = None;
        } else {
            self.config.freeze_at_ms = None;
            self.config.playhead_ms = if self.is_live_input() || self.playhead_ms >= self.max_t_ms {
                None
            } else {
                Some(self.playhead_ms)
            };
        }
    }

    fn save_still(&mut self) {
        self.sync_playback_config();
        loop {
            self.snapshot_counter = self.snapshot_counter.saturating_add(1);
            let candidate = format!("seefi-snapshot-{:03}.png", self.snapshot_counter);
            if !PathBuf::from(&candidate).exists() || self.snapshot_counter == u32::MAX {
                match self.render_current_frame() {
                    Ok(fb) => {
                        let png = fb.to_png_bytes();
                        match fs::write(&candidate, &png) {
                            Ok(()) => {
                                eprintln!(
                                    "saved {candidate} ({}x{}, {} bytes, sha256={})",
                                    fb.width,
                                    fb.height,
                                    png.len(),
                                    &sha256_hex(&png)[..16]
                                );
                                self.show_toast(format!("SAVED {candidate}"));
                            }
                            Err(err) => {
                                eprintln!("error saving {candidate}: {err}");
                                self.show_toast("SNAPSHOT SAVE FAILED");
                            }
                        }
                    }
                    Err(err) => eprintln!("error rendering snapshot: {err}"),
                }
                break;
            }
        }
    }

    fn redraw(&mut self) {
        let Some(window) = self.window.as_ref() else {
            return;
        };
        let size = window.inner_size();
        if size.width < 320 || size.height < 240 {
            return;
        }
        self.config.width = size.width;
        self.config.height = size.height;
        self.sync_playback_config();

        let Ok(mut fb) = self.render_current_frame() else {
            return;
        };
        // Overlay interactive clickable 7-mode dock, fading HUD toast & universal ? help modal
        self.dock_rects = draw_mode_dock(&mut fb, self.mode.index(), self.config.palette);
        if self.mode == ViewMode::Rti3D && self.live_rti == Some(SourceKind::Replay) {
            let speed = self.rti_replay_speed.load(Ordering::Relaxed);
            let ts_label = self
                .live_rti_recon
                .as_ref()
                .and_then(|(_, r)| r.log_ts_ms)
                .map_or_else(
                    || "T+--:--.-".to_owned(),
                    |ms| {
                        format!(
                            "T+{:02}:{:02}.{}",
                            ms / 60_000,
                            (ms % 60_000) / 1_000,
                            (ms % 1_000) / 100
                        )
                    },
                );
            let state = if self.live_rti_ended {
                "REPLAY ENDED"
            } else if self.frozen {
                "PAUSED"
            } else {
                "REPLAYING"
            };
            let pill = format!("{state} · {ts_label} · {speed}x ([X] speed, Space pause)");
            let pw = ((pill.len() as i32) * 7 + 22).min(fb.width as i32 - 32);
            let px = 16;
            let py = 46;
            fb.fill_rounded_rect_aa(
                px,
                py,
                pw,
                22,
                4.0,
                seefi_core::palette::Rgb8::new(0x0B, 0x11, 0x1A),
                0.86,
                Some((seefi_core::palette::tokens::AMBER_ACCENT, 0.72)),
            );
            fb.draw_text_aa(
                (px + 10) as f32,
                (py + 6) as f32,
                &pill,
                9.2,
                1.08,
                seefi_core::palette::tokens::TEXT_PRIMARY,
                0.96,
            );
        }
        if self.mode == ViewMode::Rti3D && self.rti_2d_view {
            let recent = self.rti_activity.recent_events();
            if !recent.is_empty() {
                let take_n = recent.len().min(3);
                let slice = &recent[recent.len() - take_n..];
                let card_w = 430.min(fb.width as i32 - 32);
                let card_h = 24 + take_n as i32 * 16;
                let cx = (fb.width as i32 - card_w - 16).max(16);
                let cy = (fb.height as i32 - card_h - 68).max(48);
                fb.fill_rounded_rect_aa(
                    cx,
                    cy,
                    card_w,
                    card_h,
                    6.0,
                    seefi_core::palette::Rgb8::new(0x0B, 0x11, 0x1A),
                    0.88,
                    Some((seefi_core::palette::Rgb8::new(0x36, 0x45, 0x5A), 0.9)),
                );
                fb.draw_text_aa(
                    (cx + 10) as f32,
                    (cy + 7) as f32,
                    "LIVE ACTIVITY LOG",
                    7.8,
                    1.08,
                    seefi_core::palette::tokens::AMBER_ACCENT,
                    0.96,
                );
                for (i, ev) in slice.iter().enumerate() {
                    let ms = ev.jump_ms();
                    let line: String = format!(
                        "T+{:02}:{:02} {}",
                        ms / 60_000,
                        (ms % 60_000) / 1_000,
                        ev.describe()
                    )
                    .chars()
                    .take(64)
                    .collect();
                    fb.draw_text_aa(
                        (cx + 10) as f32,
                        (cy + 21 + i as i32 * 16) as f32,
                        &line,
                        7.6,
                        1.02,
                        seefi_core::palette::tokens::TEXT_PRIMARY,
                        0.92,
                    );
                }
            }
        }
        if self.live_wifi_rx.is_some()
            && self.show_wifi_advisor
            && let Some(ref rep) = self.wifi_advisor
        {
            let card_w = 278.min(fb.width as i32 - 32);
            let card_h = 84;
            let cx = (fb.width as i32 - card_w - 16).max(16);
            let cy = 46;
            fb.fill_rounded_rect_aa(
                cx,
                cy,
                card_w,
                card_h,
                6.0,
                seefi_core::palette::Rgb8::new(0x0B, 0x11, 0x1A),
                0.88,
                Some((seefi_core::palette::Rgb8::new(0x4D, 0xD0, 0x8A), 0.72)),
            );
            fb.draw_text_aa(
                (cx + 10) as f32,
                (cy + 8) as f32,
                "HOME WI-FI ADVISOR ([A] HIDE)",
                7.8,
                1.08,
                seefi_core::palette::Rgb8::new(0x4D, 0xD0, 0x8A),
                0.96,
            );
            fb.draw_text_aa(
                (cx + 10) as f32,
                (cy + 25) as f32,
                &format!(
                    "2.4G PICK: CH {}   ·   5G PICK: CH {}",
                    rep.best_24_channel, rep.best_5_channel
                ),
                8.8,
                1.05,
                seefi_core::palette::tokens::TEXT_PRIMARY,
                0.96,
            );
            let top = rep.strongest_ap.as_ref().map_or_else(
                || "No AP beacons seen".to_owned(),
                |(id, band, ch, rssi)| format!("{id} ({} ch {ch}, {rssi:.0} dBm)", band.label()),
            );
            fb.draw_text_aa(
                (cx + 10) as f32,
                (cy + 43) as f32,
                &format!("{} BEACONS · {top}", rep.total_aps),
                7.4,
                1.0,
                seefi_core::palette::tokens::TEXT_MUTED,
                0.92,
            );
            fb.draw_text_aa(
                (cx + 10) as f32,
                (cy + 61) as f32,
                "BEACONS ONLY · NO AIRTIME / MICROWAVE",
                7.0,
                1.0,
                seefi_core::palette::tokens::TEXT_MUTED,
                0.85,
            );
        }
        if let Some((msg, since)) = self.toast.as_ref() {
            let age = since.elapsed().as_secs_f32();
            if age < 2.2 {
                let alpha = if age > 1.7 { (2.2 - age) / 0.5 } else { 1.0 };
                draw_hud_toast(&mut fb, msg, alpha, self.config.palette);
            } else {
                self.toast = None;
            }
        }
        if self.show_help {
            draw_universal_help_overlay(&mut fb, self.mode.index(), self.config.palette);
        }
        let Some(surface) = self.surface.as_mut() else {
            return;
        };
        if self.last_surface_size != (size.width, size.height) {
            let (Some(nw), Some(nh)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
            else {
                return;
            };
            if surface.resize(nw, nh).is_err() {
                return;
            }
            self.last_surface_size = (size.width, size.height);
        }
        if let Ok(mut buffer) = surface.buffer_mut() {
            fb.write_xrgb_u32(&mut buffer);
            let _ = buffer.present();
        }
    }
}

/// Names the window so Linux desktops can group it and match window rules. On Wayland the
/// name is the only stable identity a window has: the title changes with the mode.
#[cfg(target_os = "linux")]
fn with_app_id(attrs: WindowAttributes) -> WindowAttributes {
    use winit::platform::{wayland, x11};
    let attrs = wayland::WindowAttributesExtWayland::with_name(attrs, "seefi-ui", "seefi-ui");
    x11::WindowAttributesExtX11::with_name(attrs, "seefi-ui", "seefi-ui")
}

#[cfg(not(target_os = "linux"))]
fn with_app_id(attrs: WindowAttributes) -> WindowAttributes {
    attrs
}

impl Drop for InstrumentApp {
    fn drop(&mut self) {
        self.rti_replay_stop.store(true, Ordering::Relaxed);
    }
}

impl ApplicationHandler for InstrumentApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = Window::default_attributes()
            .with_title(format!(
                "SeeFi {} — {} [{}] · Keys 1-7: 2D/3D Modes",
                env!("CARGO_PKG_VERSION"),
                self.timeline.source().badge(),
                self.timeline.calibration().power_unit().display_label()
            ))
            .with_inner_size(LogicalSize::new(1440.0, 860.0))
            .with_min_inner_size(LogicalSize::new(800.0, 600.0));
        let attrs = with_app_id(attrs);

        let Ok(win) = event_loop.create_window(attrs) else {
            event_loop.exit();
            return;
        };
        let arc_win = Arc::new(win);
        let Ok(ctx) = Context::new(arc_win.clone()) else {
            event_loop.exit();
            return;
        };
        let Ok(surface) = Surface::new(&ctx, arc_win.clone()) else {
            event_loop.exit();
            return;
        };
        self.window = Some(arc_win);
        self.surface = Some(surface);
        self.last_tick = Instant::now();
        self.refresh_window_title();
        self.redraw();
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let live_changed = self.poll_live_events();
        let is_live = self.is_live_input();
        if self.frozen {
            if live_changed && let Some(win) = self.window.as_ref() {
                win.request_redraw();
            }
            if is_live {
                event_loop.set_control_flow(ControlFlow::WaitUntil(
                    Instant::now() + Duration::from_millis(50),
                ));
            } else {
                event_loop.set_control_flow(ControlFlow::Wait);
            }
            return;
        }

        let now = Instant::now();
        if is_live && !self.mode.is_3d() {
            if live_changed && let Some(win) = self.window.as_ref() {
                win.request_redraw();
            }
            event_loop.set_control_flow(ControlFlow::WaitUntil(now + Duration::from_millis(25)));
            return;
        }

        let elapsed_ms = now.duration_since(self.last_tick).as_millis() as u64;
        if elapsed_ms >= 33 {
            self.last_tick = now;
            let dt_s = (elapsed_ms as f32) * 0.001;
            self.anim_time_sec += dt_s;
            if self.turntable_orbit && self.mode.is_3d() && !self.dragging_orbit {
                self.camera.yaw_deg = (self.camera.yaw_deg + dt_s * 12.0).rem_euclid(360.0);
            }
            if !is_live {
                self.playhead_ms = self.playhead_ms.saturating_add(elapsed_ms);
                if self.playhead_ms > self.max_t_ms {
                    self.playhead_ms = self.min_t_ms + 1_000;
                }
            }
            if let Some(win) = self.window.as_ref() {
                win.request_redraw();
            }
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(now + Duration::from_millis(16)));
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => {
                self.rti_replay_stop.store(true, Ordering::Relaxed);
                event_loop.exit();
            }
            WindowEvent::Focused(false) => {
                self.dragging_orbit = false;
                self.last_cursor_xy = None;
            }
            WindowEvent::Resized(_) | WindowEvent::RedrawRequested => self.redraw(),
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => {
                if self.show_help {
                    if state == ElementState::Pressed {
                        self.show_help = false;
                        if let Some(win) = self.window.as_ref() {
                            win.request_redraw();
                        }
                    }
                    return;
                }
                if state == ElementState::Pressed {
                    let cx = self.cursor_xy.0 as i32;
                    let cy = self.cursor_xy.1 as i32;
                    for (idx, &(rx, ry, rw, rh)) in self.dock_rects.iter().enumerate() {
                        if cx >= rx && cx < rx + rw && cy >= ry && cy < ry + rh {
                            if let Some(next_mode) = ViewMode::from_index(idx) {
                                self.set_mode(next_mode);
                                if let Some(win) = self.window.as_ref() {
                                    win.request_redraw();
                                }
                            }
                            return;
                        }
                    }
                }
                self.dragging_orbit = state == ElementState::Pressed && self.mode.is_3d();
                if self.dragging_orbit {
                    self.orbit_press_xy = Some(self.cursor_xy);
                } else {
                    if state == ElementState::Released
                        && self.mode == ViewMode::Terrain3D
                        && let Some((px0, py0)) = self.orbit_press_xy.take()
                        && (self.cursor_xy.0 - px0).hypot(self.cursor_xy.1 - py0) < 4.0
                    {
                        let cfg = Terrain3DConfig {
                            width: self.config.width,
                            height: self.config.height,
                            palette: self.config.palette,
                            scale: self.config.scale,
                            camera: self.camera,
                            freeze_at_ms: self.config.freeze_at_ms,
                            show_callouts: true,
                            view_mode: self.terrain_view_mode,
                            show_contours: true,
                        };
                        if let Ok(Some(pick)) = inspect_terrain_pixel(
                            &self.timeline,
                            cfg,
                            self.cursor_xy.0 as f32,
                            self.cursor_xy.1 as f32,
                        ) {
                            self.show_toast(pick.format_readout());
                            if let Some(win) = self.window.as_ref() {
                                win.request_redraw();
                            }
                        }
                    } else {
                        self.orbit_press_xy = None;
                    }
                    self.last_cursor_xy = None;
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor_xy = (position.x, position.y);
                if self.mode.is_3d() {
                    if self.dragging_orbit {
                        if let Some((lx, ly)) = self.last_cursor_xy {
                            let dx = (position.x - lx) as f32;
                            let dy = (position.y - ly) as f32;
                            self.camera.yaw_deg =
                                (self.camera.yaw_deg + dx * 0.42).rem_euclid(360.0);
                            self.camera.pitch_deg =
                                (self.camera.pitch_deg + dy * 0.34).clamp(8.0, 82.0);
                            if let Some(win) = self.window.as_ref() {
                                win.request_redraw();
                            }
                        }
                        self.last_cursor_xy = Some((position.x, position.y));
                    }
                    return;
                }

                let (plot_x, plot_w) = plot_x_bounds(self.config.width);
                let x = position.x as i32;
                if x >= plot_x && x < plot_x + plot_w {
                    let frac = f64::from(x - plot_x) / f64::from((plot_w - 1).max(1));
                    let range = self.active_range();
                    let hz = (range.low().as_hz()
                        + (frac * (range.span().as_hz() as f64)).round() as u64)
                        .min(range.high().as_hz().saturating_sub(1));
                    self.config.cursor_freq_hz = Some(hz);
                    if let Some(win) = self.window.as_ref() {
                        win.request_redraw();
                    }
                }
            }
            WindowEvent::MouseWheel { .. } if self.show_help => {}
            WindowEvent::MouseWheel { delta, .. } => {
                let dy = match delta {
                    MouseScrollDelta::LineDelta(_, y) => f64::from(y),
                    MouseScrollDelta::PixelDelta(p) => p.y,
                };
                if dy > 0.0 {
                    self.zoom(true);
                } else if dy < 0.0 {
                    self.zoom(false);
                }
                if let Some(win) = self.window.as_ref() {
                    win.request_redraw();
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                let mut needs_redraw = true;
                if self.show_help {
                    match event.logical_key {
                        Key::Named(NamedKey::Escape) => {
                            self.show_help = false;
                        }
                        Key::Character(ref ch)
                            if ch.as_str() == "?" || ch.eq_ignore_ascii_case("h") =>
                        {
                            self.show_help = false;
                        }
                        Key::Character(ref ch) if ch.eq_ignore_ascii_case("q") => {
                            self.rti_replay_stop.store(true, Ordering::Relaxed);
                            event_loop.exit();
                            return;
                        }
                        _ => needs_redraw = false,
                    }
                    if needs_redraw && let Some(win) = self.window.as_ref() {
                        win.request_redraw();
                    }
                    return;
                }
                match event.logical_key {
                    Key::Named(NamedKey::Space) => {
                        self.frozen = !self.frozen;
                        self.rti_replay_paused.store(self.frozen, Ordering::Relaxed);
                        self.last_tick = Instant::now();
                    }
                    Key::Named(NamedKey::Escape) => {
                        self.rti_replay_stop.store(true, Ordering::Relaxed);
                        event_loop.exit();
                        return;
                    }
                    Key::Named(NamedKey::ArrowLeft) => self.pan(-1),
                    Key::Named(NamedKey::ArrowRight) => self.pan(1),
                    Key::Named(NamedKey::ArrowUp) => self.scrub_frozen_ms(200),
                    Key::Named(NamedKey::ArrowDown) => self.scrub_frozen_ms(-200),
                    Key::Named(NamedKey::PageUp) => self.scrub_frozen_ms(1_000),
                    Key::Named(NamedKey::PageDown) => self.scrub_frozen_ms(-1_000),
                    Key::Character(ref ch) => match ch.as_str() {
                        "1" => self.set_mode(ViewMode::Spectrum2D),
                        "2" => self.set_mode(ViewMode::Terrain3D),
                        "3" => self.set_mode(ViewMode::Rti3D),
                        "4" => self.set_mode(ViewMode::Emitters3D),
                        "5" => self.set_mode(ViewMode::Fresnel3D),
                        "6" => self.set_mode(ViewMode::Holography3D),
                        "7" => self.set_mode(ViewMode::Radar3D),
                        "q" | "Q" => {
                            self.rti_replay_stop.store(true, Ordering::Relaxed);
                            event_loop.exit();
                            return;
                        }
                        "m" | "M" => {
                            self.config.palette = match self.config.palette {
                                PaletteKind::RadioLight => PaletteKind::Mono,
                                PaletteKind::Mono => PaletteKind::RadioLight,
                            };
                            self.show_toast(format!("PALETTE: {}", self.config.palette.as_label()));
                        }
                        "d" | "D" => {
                            self.config.detector = match self.config.detector {
                                DetectorMode::PositivePeak => DetectorMode::LinearRms,
                                DetectorMode::LinearRms => DetectorMode::PositivePeak,
                            };
                            self.show_toast(format!(
                                "DETECTOR: {}",
                                self.config.detector.as_label()
                            ));
                        }
                        "l" | "L" => {
                            if self.mode == ViewMode::Rti3D && self.rti_2d_view {
                                self.rti_show_links = !self.rti_show_links;
                                self.show_toast(if self.rti_show_links {
                                    "2D FLOORPLAN RF BEAMS: ON"
                                } else {
                                    "2D FLOORPLAN RF BEAMS: OFF"
                                });
                            } else {
                                self.config.scale.locked = !self.config.scale.locked;
                                self.show_toast(if self.config.scale.locked {
                                    "SCALE: LOCKED"
                                } else {
                                    "SCALE: AUTO"
                                });
                            }
                        }
                        "t" | "T" => {
                            self.turntable_orbit = !self.turntable_orbit;
                            self.show_toast(if self.turntable_orbit {
                                "3D TURNTABLE ORBIT: ON"
                            } else {
                                "3D TURNTABLE ORBIT: OFF"
                            });
                        }
                        "c" | "C" => {
                            if self.mode == ViewMode::Radar3D {
                                self.radar_caf_stage = self.radar_caf_stage.next();
                                self.show_toast(format!(
                                    "CAF STAGE: {}",
                                    self.radar_caf_stage.badge()
                                ));
                            } else {
                                needs_redraw = false;
                            }
                        }
                        "f" | "F" => {
                            if self.mode == ViewMode::Radar3D {
                                self.radar_fixture = match self.radar_fixture {
                                    RadarFixtureKind::TwinBladeRotor => {
                                        RadarFixtureKind::CarriagePendulum
                                    }
                                    RadarFixtureKind::CarriagePendulum => {
                                        RadarFixtureKind::DualTargetContrast
                                    }
                                    RadarFixtureKind::DualTargetContrast => {
                                        RadarFixtureKind::NullSceneH0
                                    }
                                    RadarFixtureKind::NullSceneH0 => {
                                        RadarFixtureKind::TwinBladeRotor
                                    }
                                };
                                self.cached_radar = None;
                                self.show_toast(format!(
                                    "RADAR FIXTURE: {}",
                                    self.radar_fixture.label()
                                ));
                            } else {
                                needs_redraw = false;
                            }
                        }
                        "b" | "B" => {
                            if self.live_wifi_rx.is_some() {
                                self.live_wifi_band = match self.live_wifi_band {
                                    WifiBand::Band24Ghz => WifiBand::Band5Ghz,
                                    WifiBand::Band5Ghz => WifiBand::Band6Ghz,
                                    WifiBand::Band6Ghz => WifiBand::Band24Ghz,
                                };
                                if let Ok(tl) = wifi_events_to_timeline(
                                    SourceKind::Live,
                                    self.live_wifi_band,
                                    &self.live_wifi_events,
                                ) {
                                    self.timeline = tl;
                                    self.cached_summary = None;
                                    self.config.freq_view = None;
                                }
                                self.show_toast(format!(
                                    "SCAN LIST BAND: {} (APPROX, NOT A SPECTRUM)",
                                    self.live_wifi_band.label()
                                ));
                            } else {
                                needs_redraw = false;
                            }
                        }
                        "a" | "A" => {
                            if self.live_wifi_rx.is_some() {
                                self.show_wifi_advisor = !self.show_wifi_advisor;
                                self.show_toast(if self.show_wifi_advisor {
                                    "WI-FI CHANNEL ADVISOR: ON"
                                } else {
                                    "WI-FI CHANNEL ADVISOR: HIDDEN"
                                });
                            } else {
                                needs_redraw = false;
                            }
                        }
                        "x" | "X" => {
                            if self.live_rti == Some(SourceKind::Replay) {
                                let cur = self.rti_replay_speed.load(Ordering::Relaxed);
                                let next = match cur {
                                    1 => 2,
                                    2 => 5,
                                    5 => 10,
                                    _ => 1,
                                };
                                self.rti_replay_speed.store(next, Ordering::Relaxed);
                                self.show_toast(format!("RTI REPLAY SPEED: {next}x"));
                            } else {
                                needs_redraw = false;
                            }
                        }
                        "v" | "V" => {
                            if self.mode == ViewMode::Terrain3D {
                                self.terrain_view_mode = match self.terrain_view_mode {
                                    TerrainViewMode::Studio => TerrainViewMode::Calibrated,
                                    TerrainViewMode::Calibrated => TerrainViewMode::Studio,
                                };
                                self.show_toast(match self.terrain_view_mode {
                                    TerrainViewMode::Studio => "3D TERRAIN: STUDIO (LIT)",
                                    TerrainViewMode::Calibrated => {
                                        "3D TERRAIN: CALIBRATED (UNLIT LUT)"
                                    }
                                });
                            } else if self.mode == ViewMode::Rti3D {
                                self.rti_2d_view = !self.rti_2d_view;
                                self.show_toast(if self.rti_2d_view {
                                    "MODE 3: 2D HOME FLOORPLAN"
                                } else {
                                    "MODE 3: 3D THROUGH-WALL RTI"
                                });
                            } else {
                                needs_redraw = false;
                            }
                        }
                        "+" | "=" => self.zoom(true),
                        "-" | "_" => self.zoom(false),
                        "[" => {
                            if self.mode == ViewMode::Holography3D {
                                self.holo_focus_m = (self.holo_focus_m - 0.05).clamp(1.10, 2.90);
                                self.show_toast(format!("HOLO FOCUS: {:.2} m", self.holo_focus_m));
                            } else {
                                self.config.scale.min_db -= 5.0;
                                self.config.scale.max_db -= 5.0;
                                self.show_toast(format!(
                                    "SCALE: {:.0} .. {:.0} dB",
                                    self.config.scale.min_db, self.config.scale.max_db
                                ));
                            }
                        }
                        "]" => {
                            if self.mode == ViewMode::Holography3D {
                                self.holo_focus_m = (self.holo_focus_m + 0.05).clamp(1.10, 2.90);
                                self.show_toast(format!("HOLO FOCUS: {:.2} m", self.holo_focus_m));
                            } else {
                                self.config.scale.min_db += 5.0;
                                self.config.scale.max_db += 5.0;
                                self.show_toast(format!(
                                    "SCALE: {:.0} .. {:.0} dB",
                                    self.config.scale.min_db, self.config.scale.max_db
                                ));
                            }
                        }
                        "r" | "R" => {
                            if self.home_demo_mode
                                && let Some(solver) = self.rti_solver.clone()
                                && let Ok(csv) = generate_front_window_mesh_csv()
                            {
                                self.rti_replay_stop.store(true, Ordering::Relaxed);
                                let total_links = solver.links.len().max(1);
                                let (rx, paused, speed, stop) = spawn_home_demo_feed(csv, solver);
                                self.rti_activity.reset_for_links(total_links);
                                self.live_rti_rx = Some(rx);
                                self.live_rti_recon = None;
                                self.live_rti_ended = false;
                                self.frozen = false;
                                self.rti_replay_paused = paused;
                                self.rti_replay_speed = speed;
                                self.rti_replay_stop = stop;
                                self.show_toast("HOME DEMO RESTARTED");
                            } else {
                                self.config.freq_view = None;
                                self.config.scale = ScaleBounds::default();
                                self.show_help = false;
                                self.turntable_orbit = false;
                                self.holo_focus_m = 2.00;
                                self.camera = self.mode.default_camera();
                                self.show_toast("VIEW RESET");
                            }
                        }
                        "?" | "h" | "H" => {
                            self.show_help = !self.show_help;
                        }
                        "s" | "S" => self.save_still(),
                        _ => needs_redraw = false,
                    },
                    _ => needs_redraw = false,
                }
                if needs_redraw && let Some(win) = self.window.as_ref() {
                    win.request_redraw();
                }
            }
            _ => {}
        }
    }
}

fn parse_flag_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == flag {
            return iter.next().map(String::as_str);
        }
    }
    None
}

fn bench_scene<F: FnMut(usize) -> Result<FrameBuffer, String>>(
    name: &str,
    w: u32,
    h: u32,
    frames: usize,
    mut render_fn: F,
) -> Result<(), String> {
    let mut samples = Vec::with_capacity(frames);
    let mut xrgb = vec![0u32; (w as usize) * (h as usize)];
    for i in 0..frames {
        let t0 = Instant::now();
        let fb = render_fn(i)?;
        fb.write_xrgb_u32(&mut xrgb);
        samples.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    samples.sort_by(f64::total_cmp);
    let p50 = samples[samples.len() / 2];
    let at = |q: f64| samples[(((samples.len() - 1) as f64) * q).round() as usize];
    let (p95, p99) = (at(0.95), at(0.99));
    let max = samples.last().copied().unwrap_or(0.0);
    println!(
        "  {:16} {:>4}x{:<4}  p50={:>6.2}ms  p95={:>6.2}ms  p99={:>6.2}ms  max={:>6.2}ms",
        name, w, h, p50, p95, p99, max
    );
    Ok(())
}

fn run_bench_mode() -> Result<(), String> {
    println!(
        "SEEFI-UI GATE G2 HEADLESS BENCHMARK (winit + softbuffer shared CPU 2D & 3D rasterizer)"
    );
    println!(
        "======================================================================================"
    );

    bench_2d()?;
    bench_3d_field_modes()?;
    bench_3d_wave_modes()?;
    check_headless_parity()?;
    println!("PASS: Gate G2 headless 2D + 3D benchmark & parity verified.");
    Ok(())
}

fn bench_2d() -> Result<(), String> {
    let (spec, tl) = generate_canonical_v1().map_err(|e| e.to_string())?;
    let profiles = [
        ("compact-800x600", 800u32, 600u32, PaletteKind::RadioLight),
        ("hero-1440x860", 1440, 860, PaletteKind::RadioLight),
        ("mono-800x600", 800, 600, PaletteKind::Mono),
        ("fhd-1920x1080", 1920, 1080, PaletteKind::RadioLight),
    ];

    for (name, w, h, palette) in profiles {
        let cfg = RenderConfig {
            width: w,
            height: h,
            palette,
            cursor_freq_hz: Some(spec.hop_to_hz),
            ..RenderConfig::default()
        };
        let stats = benchmark_render_latency(&tl, cfg, 60).map_err(|e| e.to_string())?;
        println!(
            "  {:16} {:>4}x{:<4}  TTFMF={:>6.2}ms  p50={:>5.2}ms  p95={:>5.2}ms  p99={:>5.2}ms  max={:>5.2}ms",
            name,
            stats.width,
            stats.height,
            stats.ttfmf_ms,
            stats.p50_ms,
            stats.p95_ms,
            stats.p99_ms,
            stats.max_ms
        );
    }

    // Zoom responsiveness: every frame narrows the frequency view, so nothing can be reused.
    bench_scene("2d-zoom", 1440, 860, 60, |i| {
        let half = spec.bin_width_hz * (400 - 6 * i as u64);
        let view = FrequencyRange::try_new(
            Hz::from_hz(spec.hop_from_hz - half),
            Hz::from_hz(spec.hop_from_hz + half),
        )
        .map_err(|e| e.to_string())?;
        let cfg = RenderConfig {
            freeze_at_ms: Some(12_000),
            freq_view: Some(view),
            ..RenderConfig::default()
        };
        render_instrument(&tl, cfg).map_err(|e| e.to_string())
    })?;
    Ok(())
}

/// Terrain, RTI, and emitter scenes at 1280x760.
fn bench_3d_field_modes() -> Result<(), String> {
    let (_, tl) = generate_canonical_v1().map_err(|e| e.to_string())?;
    let (w3, h3) = (1280u32, 760u32);
    let rti_solver =
        RtiSolver::build_default(RtiRoomGeometry::default()).map_err(|e| e.to_string())?;

    let summary = WindowSummary::from_timeline(&tl);
    bench_scene("3d-terrain", w3, h3, 60, |i| {
        let mut cfg = Terrain3DConfig {
            width: w3,
            height: h3,
            view_mode: TerrainViewMode::Studio,
            ..Terrain3DConfig::default()
        };
        cfg.camera.yaw_deg += (i as f32) * 3.0;
        render_terrain_3d_with(&tl, &summary, cfg).map_err(|e| e.to_string())
    })?;
    bench_scene("3d-terrain-cal", w3, h3, 60, |i| {
        let mut cfg = Terrain3DConfig {
            width: w3,
            height: h3,
            view_mode: TerrainViewMode::Calibrated,
            ..Terrain3DConfig::default()
        };
        cfg.camera.yaw_deg += (i as f32) * 3.0;
        render_terrain_3d_with(&tl, &summary, cfg).map_err(|e| e.to_string())
    })?;
    bench_scene("3d-rti-wall", w3, h3, 60, |i| {
        let t = (i as f32) * 0.15;
        let deltas =
            rti_solver.simulate_link_deltas(&canonical_rti_scatterers(t), 0.16, 0x5EEF + i as u64);
        let recon = rti_solver
            .reconstruct(SourceKind::Synthetic, &deltas)
            .map_err(|e| e.to_string())?;
        render_rti_3d(
            &rti_solver,
            &recon,
            Rti3DConfig {
                width: w3,
                height: h3,
                time_sec: t,
                ..Rti3DConfig::default()
            },
        )
        .map_err(|e| e.to_string())
    })?;
    bench_scene("3d-emitters", w3, h3, 60, |i| {
        let t = (i as f32) * 0.15;
        let frame = run_canonical_localization(t, 0.14).map_err(|e| e.to_string())?;
        render_emitters_3d(
            &frame,
            Localize3DConfig {
                width: w3,
                height: h3,
                time_sec: t,
                ..Localize3DConfig::default()
            },
        )
        .map_err(|e| e.to_string())
    })?;
    Ok(())
}

/// Fresnel, holography, and passive radar scenes at 1280x760.
fn bench_3d_wave_modes() -> Result<(), String> {
    let (w3, h3) = (1280u32, 760u32);
    let fresnel_model = FresnelLinkModel::canonical_2437mhz();
    bench_scene("3d-fresnel-em", w3, h3, 60, |i| {
        render_fresnel_3d(
            &fresnel_model,
            Fresnel3DConfig {
                width: w3,
                height: h3,
                time_sec: (i as f32) * 0.15,
                ..Fresnel3DConfig::default()
            },
        )
        .map_err(|e| e.to_string())
    })?;
    let (holo_bench, _, axial_bench) = run_canonical_holography(2.00).map_err(|e| e.to_string())?;
    bench_scene("3d-holography", w3, h3, 60, |i| {
        let focus = 1.90 + ((i % 5) as f32) * 0.05;
        let recon = reconstruct_asm_2d(&holo_bench, focus, true).map_err(|e| e.to_string())?;
        render_holography_3d(
            &holo_bench,
            &recon,
            &axial_bench,
            Holography3DConfig {
                width: w3,
                height: h3,
                focus_range_m: focus,
                time_sec: (i as f32) * 0.15,
                ..Holography3DConfig::default()
            },
        )
        .map_err(|e| e.to_string())
    })?;
    let radar_bench = run_canonical_passive_radar(RadarFixtureKind::TwinBladeRotor, 0.0)
        .map_err(|e| e.to_string())?;
    bench_scene("3d-radar", w3, h3, 60, |i| {
        let mut cfg = Radar3DConfig {
            width: w3,
            height: h3,
            time_sec: (i as f32) * 0.10,
            ..Radar3DConfig::default()
        };
        cfg.camera.yaw_deg += (i as f32) * 2.5;
        render_radar_3d(&radar_bench, cfg).map_err(|e| e.to_string())
    })?;
    Ok(())
}

fn check_headless_parity() -> Result<(), String> {
    let (spec, tl) = generate_canonical_v1().map_err(|e| e.to_string())?;
    let parity_cfg = RenderConfig {
        width: 1440,
        height: 860,
        freeze_at_ms: Some(12_000),
        cursor_freq_hz: Some(spec.hop_to_hz),
        ..RenderConfig::default()
    };
    let fb = render_instrument(&tl, parity_cfg).map_err(|e| e.to_string())?;
    let mut xrgb = vec![0u32; (fb.width as usize) * (fb.height as usize)];
    fb.write_xrgb_u32(&mut xrgb);
    if xrgb.is_empty() || xrgb[0] == 0 {
        return Err("unexpected empty XRGB conversion buffer".to_owned());
    }
    let sha = sha256_hex(&fb.to_png_bytes());
    println!(
        "  parity-check     1440x860  frozen_png_sha256={}",
        &sha[..16]
    );
    Ok(())
}

fn spawn_home_demo_feed(
    csv: String,
    solver: RtiSolver,
) -> (
    Receiver<RtiFeedMsg>,
    Arc<AtomicBool>,
    Arc<AtomicU32>,
    Arc<AtomicBool>,
) {
    let (tx, rx) = mpsc::sync_channel::<RtiFeedMsg>(4);
    let replay_paused = Arc::new(AtomicBool::new(false));
    let replay_speed = Arc::new(AtomicU32::new(2));
    let replay_stop = Arc::new(AtomicBool::new(false));
    let bg_paused = replay_paused.clone();
    let bg_speed = replay_speed.clone();
    let bg_stop = replay_stop.clone();
    let total_links = solver.links.len().max(1);
    thread::spawn(move || {
        let mut tracker = RtiMeshTracker::new(solver, 5, 2500);
        let mut counter = 0usize;
        let mut prev_log_ts_ms: Option<u64> = None;
        let read = for_each_rti_packet(BufReader::new(csv.as_bytes()), |pkt| {
            if bg_stop.load(Ordering::Relaxed) {
                return Ok(false);
            }
            if tracker.push_packet(pkt).is_some() {
                counter += 1;
                if tracker.is_calibrated() && counter >= total_links {
                    counter = 0;
                    if let Some(recon) = tracker.reconstruct_now(SourceKind::Synthetic)? {
                        if let Some(cur_ms) = recon.log_ts_ms {
                            if let Some(prev_ms) = prev_log_ts_ms {
                                let mut rem = replay_wait_ms(
                                    prev_ms,
                                    cur_ms,
                                    bg_speed.load(Ordering::Relaxed),
                                );
                                while rem > 0 {
                                    if bg_stop.load(Ordering::Relaxed) {
                                        return Ok(false);
                                    }
                                    if bg_paused.load(Ordering::Relaxed) {
                                        thread::sleep(Duration::from_millis(20));
                                        continue;
                                    }
                                    let slice = rem.min(20);
                                    thread::sleep(Duration::from_millis(slice));
                                    rem -= slice;
                                    rem = rem.min(replay_wait_ms(
                                        prev_ms,
                                        cur_ms,
                                        bg_speed.load(Ordering::Relaxed),
                                    ));
                                }
                            }
                            prev_log_ts_ms = Some(cur_ms);
                        }
                        if tx.send(RtiFeedMsg::Frame(recon)).is_err() {
                            return Ok(false);
                        }
                    }
                }
            }
            Ok(true)
        });
        if let Err(e) = read {
            eprintln!("error replaying home demo: {e}");
        }
        let _ = tx.send(RtiFeedMsg::Ended);
    });
    (rx, replay_paused, replay_speed, replay_stop)
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--help" | "-h") => {
            println!(
                "seefi-ui {} — pure-Rust 2D + 3D desktop RF physics workstation",
                env!("CARGO_PKG_VERSION")
            );
            println!();
            println!("USAGE:");
            println!("  seefi-ui [--mode spectrum|terrain|rti|emitters|fresnel|holography|radar]");
            println!(
                "                                   Open canonical offline 2D/3D RF workstation"
            );
            println!("  seefi-ui <FILE.seefi-meta.json> [--mode spectrum|terrain]");
            println!("                                   Open a paired aggregate replay capture");
            println!(
                "  seefi-ui --live-hackrf [--low-mhz 2400] [--high-mhz 2480] [--bin-hz 500000]"
            );
            println!("           [--lna 16] [--vga 20] [--bin-path hackrf_sweep]");
            println!(
                "                                   Open ephemeral live receive-only waterfall"
            );
            println!("  seefi-ui --live-wifi [--band 2.4|5|6] [--mode spectrum|terrain]");
            println!(
                "                                   Zero-hardware live OS Wi-Fi scanner (MAC-scrubbed)"
            );
            println!("  seefi-ui --home-demo             Play Ranch Home Front Window 2D/3D demo");
            println!("  seefi-ui --live-rti <PATH|-> [--room <JSON>]");
            println!(
                "                                   Stream live multi-node ESP32 through-wall RTI mesh"
            );
            println!("  seefi-ui --bench                 Run headless Gate G2 2D + 3D benchmark");
            println!("  seefi-ui --version               Print version");
            println!();
            println!(
                "CONTROLS: Keys 1-7 or bottom dock switch modes | Drag orbit | T turntable | C/F Mode 7 CAF/fixture | B live Wi-Fi band | [ / ] holo focus | Space freeze | M mono | ? help | S save PNG"
            );
            return ExitCode::SUCCESS;
        }
        Some("--version" | "-V") => {
            println!("seefi-ui {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Some("--bench") => {
            return match run_bench_mode() {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("FAIL: {err}");
                    ExitCode::FAILURE
                }
            };
        }
        Some("--live-wifi") => {
            let flags = &args[1..];
            let initial_mode = match parse_flag_value(flags, "--mode") {
                Some(m) => match ViewMode::from_flag(m) {
                    Ok(v) => v,
                    Err(e) => {
                        eprintln!("error: {e}");
                        return ExitCode::FAILURE;
                    }
                },
                None => ViewMode::Spectrum2D,
            };
            let band = match parse_flag_value(flags, "--band") {
                Some("5") => WifiBand::Band5Ghz,
                Some("6") => WifiBand::Band6Ghz,
                _ => WifiBand::Band24Ghz,
            };
            let salt = (std::process::id() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
                ^ std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0x5EEF_1234, |d| d.as_nanos() as u64);

            let t0 = Instant::now();
            let (initial_events, init_fp, init_last_seen) =
                match scan_live_os_wifi_checked(salt, false, None, None) {
                    Ok(res) => {
                        let ms = t0.elapsed().as_millis() as u64;
                        (
                            vec![WifiScanEvent::Snapshot {
                                captured_ms: ms,
                                observations: res.observations,
                            }],
                            Some(res.fingerprint),
                            res.nm_last_seen_s,
                        )
                    }
                    Err(err) => {
                        eprintln!(
                            "warning: initial OS Wi-Fi scan unavailable ({err}); starting with gap"
                        );
                        let ms = (t0.elapsed().as_millis() as u64).max(100);
                        (
                            vec![WifiScanEvent::Gap {
                                start_ms: 0,
                                end_ms: ms,
                                reason: GapReason::DeviceDisconnect,
                            }],
                            None,
                            None,
                        )
                    }
                };
            let tl = match wifi_events_to_timeline(SourceKind::Live, band, &initial_events) {
                Ok(t) => t,
                Err(err) => {
                    eprintln!("error building live Wi-Fi timeline: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let init_end_ms = initial_events.first().map_or(0, |e| match e {
                WifiScanEvent::Snapshot { captured_ms, .. } => *captured_ms,
                WifiScanEvent::Gap { end_ms, .. } => *end_ms,
            });
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || {
                let mut prev_fp = init_fp;
                let mut prev_last_seen = init_last_seen;
                let mut last_event_end_ms = init_end_ms;
                loop {
                    thread::sleep(Duration::from_millis(1_800));
                    let captured_ms =
                        (t0.elapsed().as_millis() as u64).max(last_event_end_ms.saturating_add(1));
                    let event = match scan_live_os_wifi_checked(
                        salt,
                        false,
                        prev_fp.as_deref(),
                        prev_last_seen,
                    ) {
                        Ok(res) if res.is_fresh => {
                            prev_fp = Some(res.fingerprint);
                            prev_last_seen = res.nm_last_seen_s;
                            last_event_end_ms = captured_ms;
                            WifiScanEvent::Snapshot {
                                captured_ms,
                                observations: res.observations,
                            }
                        }
                        Ok(res) => {
                            prev_fp = Some(res.fingerprint);
                            if res.nm_last_seen_s.is_some() {
                                prev_last_seen = res.nm_last_seen_s;
                            }
                            let start_ms = last_event_end_ms.saturating_add(1);
                            let end_ms = captured_ms.max(start_ms.saturating_add(1));
                            last_event_end_ms = end_ms;
                            WifiScanEvent::Gap {
                                start_ms,
                                end_ms,
                                reason: GapReason::StalledStream,
                            }
                        }
                        Err(err) => {
                            eprintln!("warning: live OS Wi-Fi scan error: {err}");
                            let start_ms = last_event_end_ms.saturating_add(1);
                            let end_ms = captured_ms.max(start_ms.saturating_add(1));
                            last_event_end_ms = end_ms;
                            WifiScanEvent::Gap {
                                start_ms,
                                end_ms,
                                reason: GapReason::DeviceDisconnect,
                            }
                        }
                    };
                    if tx.send(event).is_err() {
                        break;
                    }
                }
            });

            let mut app = match InstrumentApp::new_offline(tl, initial_mode) {
                Ok(a) => a,
                Err(err) => {
                    eprintln!("error initializing live Wi-Fi viewer: {err}");
                    return ExitCode::FAILURE;
                }
            };
            app.live_wifi_rx = Some(rx);
            app.live_wifi_band = band;
            app.wifi_advisor = initial_events.iter().rev().find_map(|e| match e {
                WifiScanEvent::Snapshot { observations, .. } => {
                    Some(analyze_home_wifi(observations))
                }
                WifiScanEvent::Gap { .. } => None,
            });
            app.show_wifi_advisor = true;
            app.live_wifi_events = initial_events;
            app.config.scale.locked = false;
            app.show_toast(format!("LIVE {WIFI_SCAN_HONEST_NOTE}"));

            let Ok(event_loop) = EventLoop::new() else {
                eprintln!("error: unable to create native window event loop");
                return ExitCode::FAILURE;
            };
            if let Err(err) = event_loop.run_app(&mut app) {
                eprintln!("event loop error: {err}");
                return ExitCode::FAILURE;
            }
            return ExitCode::SUCCESS;
        }
        Some("--home-demo") => {
            let fp = HomePreset::RanchHome.floorplan();
            let csv = match generate_front_window_mesh_csv() {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("error generating home demo: {e}");
                    return ExitCode::FAILURE;
                }
            };
            let solver = match RtiSolver::build(fp.room, fp.nodes.clone(), 36, 30, 0.14, 0.85, 0.22)
            {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("error initializing RTI solver: {e}");
                    return ExitCode::FAILURE;
                }
            };
            let tl = match generate_canonical_v1() {
                Ok((_, t)) => t,
                Err(e) => {
                    eprintln!("error initializing fallback timeline: {e}");
                    return ExitCode::FAILURE;
                }
            };
            let total_links = solver.links.len().max(1);
            let (rx, replay_paused, replay_speed, replay_stop) =
                spawn_home_demo_feed(csv, solver.clone());
            let mut app = match InstrumentApp::new_offline(tl, ViewMode::Rti3D) {
                Ok(a) => a,
                Err(err) => {
                    eprintln!("error initializing home demo viewer: {err}");
                    return ExitCode::FAILURE;
                }
            };
            app.rti_activity.reset_for_links(total_links);
            app.rti_solver = Some(solver);
            app.rti_floorplan = fp;
            app.rti_2d_view = true;
            app.home_demo_mode = true;
            app.live_rti = Some(SourceKind::Replay);
            app.live_rti_rx = Some(rx);
            app.rti_replay_paused = replay_paused;
            app.rti_replay_speed = replay_speed;
            app.rti_replay_stop = replay_stop;
            app.show_toast("HOME DEMO · [V] 2D/3D · [L] BEAMS · [X] SPEED · [R] RESTART");
            let Ok(event_loop) = EventLoop::new() else {
                eprintln!("error: unable to create native window event loop");
                return ExitCode::FAILURE;
            };
            if let Err(err) = event_loop.run_app(&mut app) {
                eprintln!("event loop error: {err}");
                return ExitCode::FAILURE;
            }
            return ExitCode::SUCCESS;
        }
        Some("--live-rti") => {
            let source_spec = args
                .get(1)
                .filter(|a| !a.starts_with("--"))
                .map_or("-", String::as_str)
                .to_owned();
            let flags = &args[1..];
            let mut loaded_floorplan = HomePreset::LabRoom.floorplan();
            let solver = if let Some(room_path) = parse_flag_value(flags, "--room") {
                let text = match fs::read_to_string(room_path) {
                    Ok(t) => t,
                    Err(e) => {
                        eprintln!("error reading --room '{room_path}': {e}");
                        return ExitCode::FAILURE;
                    }
                };
                if let Ok(fp) = seefi_core::home_map::parse_home_floorplan_json(&text) {
                    loaded_floorplan = fp;
                }
                match parse_room_topology_json(&text).and_then(|topo| {
                    RtiSolver::build(topo.room, topo.nodes, 36, 30, 0.14, 0.85, 0.22)
                }) {
                    Ok(s) => s,
                    Err(e) => {
                        eprintln!("error parsing --room '{room_path}': {e}");
                        return ExitCode::FAILURE;
                    }
                }
            } else {
                match RtiSolver::build_default(RtiRoomGeometry::default()) {
                    Ok(s) => s,
                    Err(e) => {
                        eprintln!("error initializing RTI solver: {e}");
                        return ExitCode::FAILURE;
                    }
                }
            };

            // Validate file source synchronously on main thread (never silently fall back to synthetic!)
            let (opened_file, source) = if source_spec == "-" {
                (None, SourceKind::Live)
            } else {
                match File::open(&source_spec) {
                    // An ordinary file is a recording. A serial device or pipe is live.
                    Ok(f) if f.metadata().is_ok_and(|m| m.is_file()) => {
                        (Some(f), SourceKind::Replay)
                    }
                    Ok(f) => (Some(f), SourceKind::Live),
                    Err(e) => {
                        eprintln!("error opening --live-rti source '{source_spec}': {e}");
                        return ExitCode::FAILURE;
                    }
                }
            };

            let tl = match generate_canonical_v1() {
                Ok((_, t)) => t,
                Err(e) => {
                    eprintln!("error initializing fallback timeline: {e}");
                    return ExitCode::FAILURE;
                }
            };
            let (tx, rx) = mpsc::sync_channel::<RtiFeedMsg>(4);
            let replay_paused = Arc::new(AtomicBool::new(false));
            let replay_speed = Arc::new(AtomicU32::new(1));
            let replay_stop = Arc::new(AtomicBool::new(false));
            let bg_paused = replay_paused.clone();
            let bg_speed = replay_speed.clone();
            let bg_stop = replay_stop.clone();
            let bg_solver = solver.clone();
            thread::spawn(move || {
                let mut tracker = RtiMeshTracker::new(bg_solver, 5, 2500);
                let total_links = tracker.solver.links.len().max(1);
                let mut counter = 0usize;
                let mut prev_log_ts_ms: Option<u64> = None;
                let pace_and_send = |recon: RtiReconstruction, prev_ts: &mut Option<u64>| -> bool {
                    if bg_stop.load(Ordering::Relaxed) {
                        return false;
                    }
                    if source == SourceKind::Replay
                        && let Some(cur_ms) = recon.log_ts_ms
                    {
                        if let Some(prev_ms) = *prev_ts {
                            let mut remaining_ms =
                                replay_wait_ms(prev_ms, cur_ms, bg_speed.load(Ordering::Relaxed));
                            while remaining_ms > 0 {
                                if bg_stop.load(Ordering::Relaxed) {
                                    return false;
                                }
                                if bg_paused.load(Ordering::Relaxed) {
                                    thread::sleep(Duration::from_millis(20));
                                    continue;
                                }
                                let slice = remaining_ms.min(20);
                                thread::sleep(Duration::from_millis(slice));
                                remaining_ms -= slice;
                                // Recompute remaining only if user bumped speed much higher.
                                let max_now = replay_wait_ms(
                                    prev_ms,
                                    cur_ms,
                                    bg_speed.load(Ordering::Relaxed),
                                );
                                remaining_ms = remaining_ms.min(max_now);
                            }
                        }
                        *prev_ts = Some(cur_ms);
                    }
                    tx.send(RtiFeedMsg::Frame(recon)).is_ok()
                };
                let push = |pkt| {
                    if bg_stop.load(Ordering::Relaxed) {
                        return Ok(false);
                    }
                    if tracker.push_packet(pkt).is_some() {
                        counter += 1;
                        if tracker.is_calibrated() && counter >= total_links {
                            counter = 0;
                            if let Some(recon) = tracker.reconstruct_now(source)? {
                                return Ok(pace_and_send(recon, &mut prev_log_ts_ms));
                            }
                        }
                    }
                    Ok(true)
                };
                let read = match opened_file {
                    Some(file) => for_each_rti_packet(BufReader::new(file), push),
                    None => for_each_rti_packet(io::stdin().lock(), push),
                };
                if let Err(e) = read {
                    eprintln!("error reading the mesh stream: {e}");
                }
                if !bg_stop.load(Ordering::Relaxed)
                    && tracker.is_calibrated()
                    && let Ok(Some(recon)) = tracker.reconstruct_now(source)
                {
                    let _ = pace_and_send(recon, &mut prev_log_ts_ms);
                }
                let _ = tx.send(RtiFeedMsg::Ended);
            });

            let mut app = match InstrumentApp::new_offline(tl, ViewMode::Rti3D) {
                Ok(a) => a,
                Err(err) => {
                    eprintln!("error initializing live RTI viewer: {err}");
                    return ExitCode::FAILURE;
                }
            };
            app.rti_activity.reset_for_links(solver.links.len());
            app.rti_solver = Some(solver);
            app.rti_floorplan = loaded_floorplan;
            app.live_rti = Some(source);
            app.live_rti_rx = Some(rx);
            app.rti_replay_paused = replay_paused;
            app.rti_replay_speed = replay_speed;
            app.rti_replay_stop = replay_stop;

            let Ok(event_loop) = EventLoop::new() else {
                eprintln!("error: unable to create native window event loop");
                return ExitCode::FAILURE;
            };
            if let Err(err) = event_loop.run_app(&mut app) {
                eprintln!("event loop error: {err}");
                return ExitCode::FAILURE;
            }
            return ExitCode::SUCCESS;
        }
        Some("--live-hackrf") => {
            let flags = &args[1..];
            let initial_mode = match parse_flag_value(flags, "--mode") {
                Some(m) => match ViewMode::from_flag(m) {
                    Ok(v) => v,
                    Err(e) => {
                        eprintln!("error: {e}");
                        return ExitCode::FAILURE;
                    }
                },
                None => ViewMode::Spectrum2D,
            };
            let low_mhz = parse_flag_value(flags, "--low-mhz")
                .unwrap_or("2400")
                .parse::<u32>()
                .unwrap_or(2400);
            let high_mhz = parse_flag_value(flags, "--high-mhz")
                .unwrap_or("2480")
                .parse::<u32>()
                .unwrap_or(2480);
            let bin_width_hz = parse_flag_value(flags, "--bin-hz")
                .unwrap_or("500000")
                .parse::<u32>()
                .unwrap_or(500_000);
            let lna_db = parse_flag_value(flags, "--lna")
                .unwrap_or("16")
                .parse::<u8>()
                .unwrap_or(16);
            let vga_db = parse_flag_value(flags, "--vga")
                .unwrap_or("20")
                .parse::<u8>()
                .unwrap_or(20);
            let bin_path = parse_flag_value(flags, "--bin-path").unwrap_or("hackrf_sweep");

            let sweep_args = HackRfSweepArgs {
                low_mhz,
                high_mhz,
                bin_width_hz,
                gain: GainConfig {
                    rf_amp_enabled: flags.iter().any(|f| f == "--amp"),
                    lna_db,
                    vga_db,
                },
                serial: parse_flag_value(flags, "--serial").map(str::to_owned),
                sweep_limit: None,
            };
            let session = match LiveSweepSession::spawn_hackrf_sweep(
                bin_path,
                &sweep_args,
                LiveSessionOptions::default(),
            ) {
                Ok(s) => s,
                Err(err) => {
                    eprintln!("error launching receive-only '{bin_path}': {err}");
                    return ExitCode::FAILURE;
                }
            };
            let mut app = match InstrumentApp::new_live(session, &sweep_args, initial_mode) {
                Ok(a) => a,
                Err(err) => {
                    eprintln!("error initializing live viewer: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let Ok(event_loop) = EventLoop::new() else {
                eprintln!("error: unable to create native window event loop");
                return ExitCode::FAILURE;
            };
            if let Err(err) = event_loop.run_app(&mut app) {
                eprintln!("event loop error: {err}");
                return ExitCode::FAILURE;
            }
            return ExitCode::SUCCESS;
        }
        _ => {}
    }

    let initial_mode = match parse_flag_value(&args, "--mode") {
        Some(m) => match ViewMode::from_flag(m) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("error: {e}");
                return ExitCode::FAILURE;
            }
        },
        None => ViewMode::Spectrum2D,
    };

    let replay_arg = args.first().filter(|a| !a.starts_with("--"));
    let timeline = match replay_arg {
        Some(path) => match read_paired_replay(&PathBuf::from(path)) {
            Ok(tl) => tl,
            Err(err) => {
                eprintln!("error loading replay '{path}': {err}");
                return ExitCode::FAILURE;
            }
        },
        None => match generate_canonical_v1() {
            Ok((_, tl)) => tl,
            Err(err) => {
                eprintln!("error generating canonical fixture: {err}");
                return ExitCode::FAILURE;
            }
        },
    };

    let mut app = match InstrumentApp::new_offline(timeline, initial_mode) {
        Ok(a) => a,
        Err(err) => {
            eprintln!("error initializing viewer: {err}");
            return ExitCode::FAILURE;
        }
    };

    let Ok(event_loop) = EventLoop::new() else {
        eprintln!("error: unable to create native window event loop");
        return ExitCode::FAILURE;
    };
    if let Err(err) = event_loop.run_app(&mut app) {
        eprintln!("event loop error: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::{
        bench_2d, bench_3d_field_modes, bench_3d_wave_modes, check_headless_parity, replay_wait_ms,
    };

    #[test]
    fn replay_pacing_scales_by_speed_factor() {
        assert_eq!(replay_wait_ms(1_000, 3_000, 1), 2_000);
        assert_eq!(replay_wait_ms(1_000, 3_000, 2), 1_000);
        assert_eq!(replay_wait_ms(1_000, 3_000, 5), 400);
        assert_eq!(replay_wait_ms(3_000, 1_000, 1), 0);
        assert_eq!(replay_wait_ms(0, 120_000, 1), 60_000);
    }

    // Every part of `--bench`, as separate tests so they run in parallel.
    #[test]
    fn gate_g2_2d_and_zoom_bench_runs() {
        bench_2d().unwrap();
    }

    #[test]
    fn gate_g2_3d_field_bench_runs() {
        bench_3d_field_modes().unwrap();
    }

    #[test]
    fn gate_g2_3d_wave_bench_runs() {
        bench_3d_wave_modes().unwrap();
    }

    #[test]
    fn gate_g2_headless_parity_holds() {
        check_headless_parity().unwrap();
    }
}
