//! SeeFi in a browser.
//!
//! [`Viewer`] holds one recording and draws it with the same code as the desktop app. The
//! functions in [`exports`] make it available to the page in `page.html`. Nothing here can reach
//! the network or the disk: the page hands over the bytes of files the user picked.

mod case_rows;

use seefi_core::case_file::Case;
use seefi_core::case_home::{
    HomeCase, export_custom_walkby_csv, generate_busy_evening_scenario, simulate_custom_walkby,
};
use seefi_core::change_nav::{ChangeTimeline, DEFAULT_ACTIVITY_THRESHOLD_DB};
use seefi_core::error::CoreError;
use seefi_core::fixture::generate_canonical_v1;
use seefi_core::hackrf_sweep::{HackRfSweepImportConfig, import_hackrf_sweep_csv};
use seefi_core::home_map::{
    ActivityTimeline, HomeFloorplan, HomeMapRenderConfig, HomePreset, HomeWall, HomeZone,
    MAX_FLOORPLAN_SIDE_M, MAX_FLOORPLAN_WALLS, MAX_FLOORPLAN_ZONES, extract_activity_timeline,
    parse_home_floorplan_json, render_home_map_rgba,
};
use seefi_core::layout::{LayoutPlan, plan_layout_with_draws};
use seefi_core::palette::PaletteKind;
use seefi_core::provenance::SourceKind;
use seefi_core::render::{
    FrameBuffer, RenderConfig, ScaleBounds, plot_x_bounds, render_instrument, waterfall_y_bounds,
};
use seefi_core::render3d::OrbitCamera;
use seefi_core::replay::decode_paired_replay;
use seefi_core::rti::{RtiNode, RtiReconstruction, RtiSolver};
use seefi_core::rti_ingest::{RtiMeshTracker, for_each_rti_packet};
use seefi_core::rtl_power::import_rtl_power_csv;
use seefi_core::scene_terrain::{Terrain3DConfig, render_terrain_3d_with};
use seefi_core::sigmf::{SigmfConfig, import_sigmf};
use seefi_core::spectrum::{SpectrumTimeline, TimelineEntry};
use seefi_core::summary::WindowSummary;
use seefi_core::units::{FrequencyRange, Hz};

/// Narrowest frequency span that can be shown, in bins.
const MIN_BINS: u64 = 16;

/// A file picked by the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickedFile {
    /// File name without a path.
    pub name: String,
    /// Contents.
    pub bytes: Vec<u8>,
}

/// One open recording and how it is shown.
pub struct Viewer {
    timeline: SpectrumTimeline,
    summary: WindowSummary,
    full: FrequencyRange,
    view: (u64, u64),
    bin_hz: u64,
    span_ms: (u64, u64),
    at_ms: u64,
    cursor_hz: Option<u64>,
    camera: OrbitCamera,
    /// Level scale, the same for every moment, so that colors do not change during playback.
    scale: ScaleBounds,
}

/// Which picture to draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    /// Trace and waterfall.
    Waterfall,
    /// 3D landscape.
    Landscape,
}

impl Viewer {
    /// The built-in synthetic recording.
    pub fn example() -> Result<Self, CoreError> {
        let mut viewer = Self::new(generate_canonical_v1()?.1)?;
        viewer.scale = ScaleBounds::default();
        Ok(viewer)
    }

    /// The recording of "Who killed movie night?" and the case itself.
    pub fn case() -> Result<(Self, Case), CoreError> {
        let (case, timeline) = Case::open()?;
        let mut viewer = Self::new(timeline)?;
        viewer.scale = ScaleBounds::default();
        Ok((viewer, case))
    }

    /// Construct a viewer directly from an in-memory synthetic `SpectrumTimeline` with locked scale.
    pub fn from_synthetic(timeline: SpectrumTimeline) -> Result<Self, CoreError> {
        let mut viewer = Self::new(timeline)?;
        viewer.scale = ScaleBounds::default();
        Ok(viewer)
    }

    /// Borrow the underlying `SpectrumTimeline`.
    #[must_use]
    pub const fn timeline(&self) -> &SpectrumTimeline {
        &self.timeline
    }

    /// Derive the bounded three-level change timeline up to `until_ms` from the exact same bins and gaps.
    #[must_use]
    pub fn change_timeline(&self, until_ms: Option<u64>) -> ChangeTimeline {
        let threshold_db = if self.scale == ScaleBounds::default() {
            DEFAULT_ACTIVITY_THRESHOLD_DB
        } else {
            self.scale.min_db + 0.35 * (self.scale.max_db - self.scale.min_db)
        };
        ChangeTimeline::from_timeline(&self.timeline, until_ms, threshold_db)
    }

    /// Frequency and moment at a point of the waterfall, if the point is inside it.
    #[must_use]
    pub fn spot(&self, (x, y): (f64, f64), width: u32, height: u32) -> Option<(u64, u64)> {
        let share = |v: f64, (start, length): (i32, i32)| {
            let s = (v - f64::from(start)) / f64::from(length);
            (0.0..1.0).contains(&s).then_some(s)
        };
        let across = share(x, plot_x_bounds(width))?;
        let down = share(y, waterfall_y_bounds(height))?;
        let hz = self.view.0 + (across * (self.view.1 - self.view.0) as f64) as u64;
        // The newest moment is at the top.
        let shown = self.at_ms.saturating_sub(self.span_ms.0);
        Some((hz, self.at_ms - (down * shown as f64) as u64))
    }

    /// Open the files the user picked. Formats are recognized by name, then by content.
    pub fn open(files: &[PickedFile]) -> Result<Self, CoreError> {
        let ending = |e: &str| {
            let mut found = files.iter().filter(|f| f.name.to_lowercase().ends_with(e));
            found.next()
        };
        let need = |e: &str, pair: &str| {
            ending(e).ok_or_else(|| {
                CoreError::Format(format!("pick the {pair} file together with the {e} file"))
            })
        };
        let text = |f: &PickedFile| {
            String::from_utf8(f.bytes.clone())
                .map_err(|_| CoreError::Format(format!("{} is not a text file", f.name)))
        };
        if ending(".seefi-meta.json").is_some() || ending(".seefi-bin").is_some() {
            let meta = need(".seefi-meta.json", ".seefi-bin")?;
            let data = need(".seefi-bin", ".seefi-meta.json")?;
            return Self::new(decode_paired_replay(&text(meta)?, &data.bytes)?.1);
        }
        if ending(".sigmf-meta").is_some() || ending(".sigmf-data").is_some() {
            let meta = need(".sigmf-meta", ".sigmf-data")?;
            let data = need(".sigmf-data", ".sigmf-meta")?;
            let len = data.bytes.len() as u64;
            let config = SigmfConfig::default();
            return Self::new(import_sigmf(&text(meta)?, data.bytes.as_slice(), len, config)?.0);
        }
        let [file] = files else {
            return Err(CoreError::Format(
                "pick one recording at a time (two files for SeeFi and SigMF recordings)"
                    .to_owned(),
            ));
        };
        let csv = text(file)?;
        // Both tools write date, time, low, high, step, count, levels. hackrf_sweep always steps
        // in blocks of whole megahertz with a microsecond clock; rtl_power has whole seconds.
        let micros = csv.lines().find(|l| !l.trim().is_empty()).is_some_and(|l| {
            let time = l.split(',').nth(1).unwrap_or_default();
            time.contains('.')
        });
        let timeline = if micros {
            import_hackrf_sweep_csv(&csv, HackRfSweepImportConfig::default())?.0
        } else {
            import_rtl_power_csv(&csv)
                .map_err(|e| {
                    CoreError::Format(format!(
                        "{} does not look like a hackrf_sweep or rtl_power scan ({e})",
                        file.name
                    ))
                })?
                .0
        };
        Self::new(timeline)
    }

    fn new(timeline: SpectrumTimeline) -> Result<Self, CoreError> {
        let mut first = None;
        let (mut start, mut end) = (u64::MAX, 0);
        for entry in timeline.entries() {
            let (a, b) = match entry {
                TimelineEntry::Sweep(row) => {
                    first.get_or_insert((row.range(), row.bin_width().as_hz()));
                    let t = row.timestamp().monotonic.as_ns();
                    (t, t)
                }
                TimelineEntry::Gap(gap) => (gap.start().as_ns(), gap.end().as_ns()),
            };
            start = start.min(a / 1_000_000);
            end = end.max(b / 1_000_000);
        }
        let (full, bin_hz) =
            first.ok_or_else(|| CoreError::Format("the recording has no sweeps".to_owned()))?;
        let end = end.max(start + 100);
        let sweeps: Vec<_> = timeline
            .entries()
            .iter()
            .filter_map(|e| match e {
                TimelineEntry::Sweep(row) => Some(row),
                TimelineEntry::Gap(_) => None,
            })
            .collect();
        let scale = ScaleBounds {
            locked: true,
            ..ScaleBounds::default().fitted_to(&sweeps)
        };
        Ok(Self {
            summary: WindowSummary::from_timeline(&timeline),
            timeline,
            full,
            view: (full.low().as_hz(), full.high().as_hz()),
            bin_hz: bin_hz.max(1),
            span_ms: (start, end),
            at_ms: end,
            cursor_hz: None,
            camera: Terrain3DConfig::default().camera,
            scale,
        })
    }

    /// First and last moment of the recording, in milliseconds.
    #[must_use]
    pub const fn span_ms(&self) -> (u64, u64) {
        self.span_ms
    }

    /// Show the recording up to this moment.
    pub fn seek(&mut self, ms: u64) {
        self.at_ms = ms.clamp(self.span_ms.0 + 100, self.span_ms.1);
    }

    /// Zoom by `factor` (below 1 zooms in) around a point given as a share of the visible span.
    pub fn zoom(&mut self, factor: f64, around: f64) {
        let (full_lo, full_hi) = (self.full.low().as_hz(), self.full.high().as_hz());
        let full = full_hi - full_lo;
        let (lo, hi) = self.view;
        let span = (hi - lo) as f64;
        let around = around.clamp(0.0, 1.0);
        let smallest = (self.bin_hz * MIN_BINS).min(full) as f64;
        let new = (span * factor).clamp(smallest, full as f64);
        let start = lo as f64 + around * (span - new);
        self.place(start, new);
    }

    /// Move by a share of the visible span.
    pub fn pan(&mut self, share: f64) {
        let span = (self.view.1 - self.view.0) as f64;
        self.place(self.view.0 as f64 + share * span, span);
    }

    fn place(&mut self, start: f64, span: f64) {
        let (lo, hi) = (self.full.low().as_hz(), self.full.high().as_hz());
        let span = (span.round() as u64).clamp(1, hi - lo);
        let start = (start.max(lo as f64).round() as u64).min(hi - span);
        self.view = (start, start + span);
    }

    /// Put the cursor at a pixel column of an image `width` pixels wide, or remove it.
    pub fn cursor(&mut self, x: Option<f64>, width: u32) {
        let (left, plot) = plot_x_bounds(width);
        self.cursor_hz = x
            .map(|x| (x - f64::from(left)) / f64::from(plot))
            .filter(|s| (0.0..1.0).contains(s))
            .map(|s| self.view.0 + (s * (self.view.1 - self.view.0) as f64) as u64);
    }

    /// Show the whole recording from the usual angle.
    pub fn reset(&mut self) {
        self.zoom(1e9, 0.5);
        self.camera = Terrain3DConfig::default().camera;
    }

    /// Turn the landscape, in degrees, and change its distance by a factor.
    pub fn orbit(&mut self, yaw: f32, pitch: f32, distance: f32) {
        let c = &mut self.camera;
        c.yaw_deg = (c.yaw_deg + yaw) % 360.0;
        c.pitch_deg = (c.pitch_deg + pitch).clamp(8.0, 82.0);
        c.distance = (c.distance * distance).clamp(4.0, 30.0);
    }

    /// Draw the current view.
    pub fn draw(
        &self,
        view: View,
        width: u32,
        height: u32,
        mono: bool,
    ) -> Result<FrameBuffer, CoreError> {
        let palette = if mono {
            PaletteKind::Mono
        } else {
            PaletteKind::RadioLight
        };
        let part = (self.at_ms < self.span_ms.1).then_some(self.at_ms);
        match view {
            View::Waterfall => {
                let zoomed =
                    FrequencyRange::try_new(Hz::from_hz(self.view.0), Hz::from_hz(self.view.1))?;
                let config = RenderConfig {
                    width,
                    height,
                    palette,
                    scale: self.scale,
                    playhead_ms: part,
                    cursor_freq_hz: self.cursor_hz,
                    freq_view: (zoomed != self.full).then_some(zoomed),
                    ..RenderConfig::default()
                };
                render_instrument(&self.timeline, config)
            }
            View::Landscape => {
                // Step back on tall screens, or the sides of the scene are cut off.
                let mut camera = self.camera;
                camera.distance *= (1.7 * height as f32 / width as f32).clamp(1.0, 2.2);
                let config = Terrain3DConfig {
                    width,
                    height,
                    palette,
                    scale: self.scale,
                    camera,
                    freeze_at_ms: part,
                    ..Terrain3DConfig::default()
                };
                render_terrain_3d_with(&self.timeline, &self.summary, config)
            }
        }
    }

    /// The whole recording described in text.
    #[must_use]
    pub fn describe(&self) -> String {
        self.summary.format_tabular()
    }
}

/// Interactive home floorplan, RTI replay, coverage preview, and Case 002 session.
pub struct HomeSession {
    /// Active floorplan topology (room dimensions, nodes, walls, zones).
    pub floorplan: HomeFloorplan,
    /// Provenance badge of the loaded frames.
    pub source: SourceKind,
    /// Timestamped RTI reconstructions, if a scenario or mesh CSV is loaded.
    pub frames: Vec<RtiReconstruction>,
    /// Offline node IDs aligned with `frames`.
    pub offline_nodes: Vec<Vec<usize>>,
    /// Extracted zone activity timeline & breadcrumb trails.
    pub activity: ActivityTimeline,
    /// Total links in the full mesh.
    pub total_links: usize,
    /// Cached coverage preview (`plan_layout_with_draws`).
    pub coverage: Option<LayoutPlan>,
    /// Whether the coverage overlay is visible.
    pub show_coverage: bool,
    /// Whether RF mesh link beams are drawn.
    pub show_links: bool,
    /// Last exported CSV from a custom walk-by simulation.
    pub last_sim_csv: Option<String>,
    /// Current playback timestamp (milliseconds).
    pub at_ms: u64,
    /// Start/end timestamp span (milliseconds).
    pub span_ms: (u64, u64),
    /// Leave the room interior transparent so an uploaded diagram shows through.
    pub transparent_bg: bool,
    /// Currently selected node ID in edit mode.
    pub selected_node_id: Option<usize>,
    /// Optional Case 002 state machine.
    pub case: Option<HomeCase>,
}

impl HomeSession {
    /// Open a built-in starter floorplan preset.
    #[must_use]
    pub fn from_preset(preset: HomePreset) -> Self {
        let floorplan = preset.floorplan();
        let total_links = floorplan.nodes.len() * floorplan.nodes.len().saturating_sub(1) / 2;
        Self {
            floorplan,
            source: SourceKind::Synthetic,
            frames: Vec::new(),
            offline_nodes: Vec::new(),
            activity: ActivityTimeline::default(),
            total_links,
            coverage: None,
            show_coverage: false,
            show_links: true,
            last_sim_csv: None,
            at_ms: 0,
            span_ms: (0, 1_000),
            transparent_bg: false,
            selected_node_id: None,
            case: None,
        }
    }

    /// Open Case 002 ("Who ran to the front window at 2:14 PM?").
    pub fn open_case() -> Result<Self, CoreError> {
        let case = HomeCase::open()?;
        let sc = &case.scenario;
        let first_ms = sc.frames.first().and_then(|f| f.log_ts_ms).unwrap_or(0);
        let last_ms = sc
            .frames
            .last()
            .and_then(|f| f.log_ts_ms)
            .unwrap_or(48_000)
            .max(first_ms + 1_000);
        Ok(Self {
            floorplan: sc.floorplan.clone(),
            source: SourceKind::Synthetic,
            frames: sc.frames.clone(),
            offline_nodes: sc.offline_nodes.clone(),
            activity: sc.activity.clone(),
            total_links: sc.total_links,
            coverage: None,
            show_coverage: false,
            show_links: true,
            last_sim_csv: None,
            at_ms: case.scene().at_ms,
            span_ms: (first_ms, last_ms),
            transparent_bg: false,
            selected_node_id: None,
            case: Some(case),
        })
    }

    /// Open the "Busy Evening" scenario (2 simultaneous crossing shadows).
    pub fn open_busy_evening() -> Result<Self, CoreError> {
        let sc = generate_busy_evening_scenario()?;
        let first_ms = sc.frames.first().and_then(|f| f.log_ts_ms).unwrap_or(0);
        let last_ms = sc
            .frames
            .last()
            .and_then(|f| f.log_ts_ms)
            .unwrap_or(36_000)
            .max(first_ms + 1_000);
        Ok(Self {
            floorplan: sc.floorplan,
            source: SourceKind::Synthetic,
            frames: sc.frames,
            offline_nodes: sc.offline_nodes,
            activity: sc.activity,
            total_links: sc.total_links,
            coverage: None,
            show_coverage: false,
            show_links: true,
            last_sim_csv: None,
            at_ms: 10_000,
            span_ms: (first_ms, last_ms),
            transparent_bg: false,
            selected_node_id: None,
            case: None,
        })
    }

    /// Load a user `room.json` floorplan and/or RTI mesh CSV (`ts_ms,tx,rx,rssi`).
    pub fn open_files(&mut self, files: &[PickedFile]) -> Result<String, CoreError> {
        let mut msg_parts = Vec::new();
        for f in files {
            let lower = f.name.to_ascii_lowercase();
            let text = std::str::from_utf8(&f.bytes)
                .map_err(|_| CoreError::Format(format!("{} is not valid UTF-8 text", f.name)))?;
            if lower.ends_with(".json") {
                let fp = parse_home_floorplan_json(text)?;
                self.total_links = fp.nodes.len() * fp.nodes.len().saturating_sub(1) / 2;
                self.floorplan = fp;
                self.coverage = None;
                self.case = None;
                msg_parts.push(format!("loaded floorplan '{}'", self.floorplan.name));
            }
        }
        for f in files {
            let lower = f.name.to_ascii_lowercase();
            if lower.ends_with(".csv") || lower.ends_with(".ndjson") || lower.ends_with(".log") {
                let solver = RtiSolver::build(
                    self.floorplan.room,
                    self.floorplan.nodes.clone(),
                    36,
                    30,
                    0.14,
                    0.85,
                    0.22,
                )?;
                let total_links = solver.links.len().max(1);
                let mut tracker = RtiMeshTracker::new(solver, 5, 2_500);
                let mut frames = Vec::new();
                let mut since = 0usize;
                for_each_rti_packet(std::io::Cursor::new(&f.bytes), |pkt| {
                    if tracker.push_packet(pkt).is_some() {
                        since += 1;
                        if tracker.is_calibrated()
                            && since >= total_links
                            && let Some(recon) = tracker.reconstruct_now(SourceKind::Replay)?
                        {
                            frames.push(recon);
                            since = 0;
                        }
                    }
                    Ok(true)
                })?;
                if tracker.is_calibrated()
                    && (since > 0 || frames.is_empty())
                    && let Some(recon) = tracker.reconstruct_now(SourceKind::Replay)?
                {
                    frames.push(recon);
                }
                if frames.is_empty() {
                    return Err(CoreError::Format(format!(
                        "{} did not contain enough RTI packets to calibrate this floorplan",
                        f.name
                    )));
                }
                let first_ms = frames.first().and_then(|r| r.log_ts_ms).unwrap_or(0);
                let last_ms = frames
                    .last()
                    .and_then(|r| r.log_ts_ms)
                    .unwrap_or(first_ms + 1_000)
                    .max(first_ms + 1_000);
                self.offline_nodes = vec![Vec::new(); frames.len()];
                self.activity = extract_activity_timeline(&self.floorplan, &frames, total_links);
                self.frames = frames;
                self.total_links = total_links;
                self.source = SourceKind::Replay;
                self.span_ms = (first_ms, last_ms);
                self.at_ms = first_ms;
                self.case = None;
                msg_parts.push(format!(
                    "replayed {} frames from {}",
                    self.frames.len(),
                    f.name
                ));
            }
        }
        if msg_parts.is_empty() {
            return Err(CoreError::Format(
                "pick a room.json floorplan and/or an RTI mesh CSV".to_owned(),
            ));
        }
        Ok(msg_parts.join("; "))
    }

    fn invalidate_layout(&mut self) {
        self.coverage = None;
        self.total_links =
            self.floorplan.nodes.len() * self.floorplan.nodes.len().saturating_sub(1) / 2;
    }

    /// Recompute coverage overlay if enabled and stale.
    pub fn ensure_coverage(&mut self) -> Result<(), CoreError> {
        if self.show_coverage && self.coverage.is_none() && self.floorplan.nodes.len() >= 4 {
            // Use 8 Monte Carlo draws per cell for responsive WASM preview.
            let plan = plan_layout_with_draws(self.floorplan.room, &self.floorplan.nodes, 0.5, 8)?;
            self.coverage = Some(plan);
        }
        Ok(())
    }

    /// Set room width and depth in meters, clamping nodes inside bounds.
    pub fn set_dims(&mut self, width_m: f32, depth_m: f32) -> Result<(), CoreError> {
        if !width_m.is_finite()
            || !depth_m.is_finite()
            || !(1.5..=50.0).contains(&width_m)
            || !(1.5..=50.0).contains(&depth_m)
        {
            return Err(CoreError::Format(
                "room width and depth must be between 1.5 and 50 m".to_owned(),
            ));
        }
        self.floorplan.room.width_m = width_m;
        self.floorplan.room.depth_m = depth_m;
        let (hx, hy) = (width_m * 0.5, depth_m * 0.5);
        for n in &mut self.floorplan.nodes {
            n.x_m = n.x_m.clamp(-hx, hx);
            n.y_m = n.y_m.clamp(-hy, hy);
        }
        self.invalidate_layout();
        Ok(())
    }

    /// Add a sensor node at `(x_m, y_m)`. Returns its assigned ID.
    pub fn add_node(&mut self, x_m: f32, y_m: f32) -> Result<usize, CoreError> {
        if !x_m.is_finite() || !y_m.is_finite() {
            return Err(CoreError::Format(
                "node coordinates must be finite".to_owned(),
            ));
        }
        if self.floorplan.nodes.len() >= 32 {
            return Err(CoreError::Format(
                "a floorplan can have at most 32 nodes".to_owned(),
            ));
        }
        let hx = self.floorplan.room.width_m * 0.5;
        let hy = self.floorplan.room.depth_m * 0.5;
        let id = self
            .floorplan
            .nodes
            .iter()
            .map(|n| n.id + 1)
            .max()
            .unwrap_or(0);
        self.floorplan.nodes.push(RtiNode {
            id,
            x_m: x_m.clamp(-hx, hx),
            y_m: y_m.clamp(-hy, hy),
            z_m: self.floorplan.room.sensor_z_m,
        });
        self.selected_node_id = Some(id);
        self.invalidate_layout();
        Ok(id)
    }

    /// Move an existing sensor node.
    pub fn move_node(&mut self, id: usize, x_m: f32, y_m: f32) {
        if !x_m.is_finite() || !y_m.is_finite() {
            return;
        }
        let hx = self.floorplan.room.width_m * 0.5;
        let hy = self.floorplan.room.depth_m * 0.5;
        if let Some(n) = self.floorplan.nodes.iter_mut().find(|n| n.id == id) {
            n.x_m = x_m.clamp(-hx, hx);
            n.y_m = y_m.clamp(-hy, hy);
            self.invalidate_layout();
        }
    }

    /// Remove a sensor node (keeps at least 4 nodes required for RTI).
    pub fn remove_node(&mut self, id: usize) -> Result<(), CoreError> {
        if self.floorplan.nodes.len() <= 4 {
            return Err(CoreError::Format(
                "RTI requires at least 4 nodes".to_owned(),
            ));
        }
        self.floorplan.nodes.retain(|n| n.id != id);
        if self.selected_node_id == Some(id) {
            self.selected_node_id = None;
        }
        self.invalidate_layout();
        Ok(())
    }

    /// Add a named rectangular zone.
    pub fn add_zone(
        &mut self,
        name: String,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        outside_ring: bool,
    ) -> Result<(), CoreError> {
        if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
            return Err(CoreError::Format(
                "zone coordinates must be finite".to_owned(),
            ));
        }
        if self.floorplan.zones.len() >= MAX_FLOORPLAN_ZONES {
            return Err(CoreError::Format(format!(
                "a floorplan can have at most {MAX_FLOORPLAN_ZONES} zones"
            )));
        }
        let stripped: String = name.chars().filter(|c| !c.is_control()).collect();
        let clean: String = stripped.trim().chars().take(36).collect();
        if clean.is_empty() {
            return Err(CoreError::Format("zone name cannot be empty".to_owned()));
        }
        self.floorplan.zones.push(HomeZone {
            name: clean,
            x_min: x0.min(x1),
            y_min: y0.min(y1),
            x_max: x0.max(x1),
            y_max: y0.max(y1),
            outside_ring,
        });
        Ok(())
    }

    /// Add an interior wall segment.
    pub fn add_wall(&mut self, x1: f32, y1: f32, x2: f32, y2: f32) -> Result<(), CoreError> {
        if !x1.is_finite() || !y1.is_finite() || !x2.is_finite() || !y2.is_finite() {
            return Err(CoreError::Format(
                "wall coordinates must be finite".to_owned(),
            ));
        }
        if self.floorplan.walls.len() >= MAX_FLOORPLAN_WALLS {
            return Err(CoreError::Format(format!(
                "a floorplan can have at most {MAX_FLOORPLAN_WALLS} walls"
            )));
        }
        if (x2 - x1).hypot(y2 - y1) < 0.2 {
            return Err(CoreError::Format(
                "drag a longer line to place a wall (>= 0.2 m)".to_owned(),
            ));
        }
        self.floorplan.walls.push(HomeWall {
            x1,
            y1,
            x2,
            y2,
            label: "Wall".to_owned(),
        });
        Ok(())
    }

    /// Rescale the entire floorplan proportionally so a known segment measures `known_m`.
    pub fn calibrate_scale(&mut self, current_m: f32, known_m: f32) -> Result<String, CoreError> {
        if !current_m.is_finite() || !known_m.is_finite() || current_m < 0.1 || known_m < 0.2 {
            return Err(CoreError::Format(
                "click two points apart and enter a valid distance (>= 0.2 m)".to_owned(),
            ));
        }
        let factor = known_m / current_m;
        let new_w = self.floorplan.room.width_m * factor;
        let new_d = self.floorplan.room.depth_m * factor;
        if !(1.5..=MAX_FLOORPLAN_SIDE_M).contains(&new_w)
            || !(1.5..=MAX_FLOORPLAN_SIDE_M).contains(&new_d)
        {
            return Err(CoreError::Format(format!(
                "calibrated room ({new_w:.1} x {new_d:.1} m) must stay within 1.5..={MAX_FLOORPLAN_SIDE_M:.0} m"
            )));
        }
        self.floorplan.room.width_m = new_w;
        self.floorplan.room.depth_m = new_d;
        self.floorplan.room.partition_y_m *= factor;
        self.floorplan.room.partition_x_span = (
            self.floorplan.room.partition_x_span.0 * factor,
            self.floorplan.room.partition_x_span.1 * factor,
        );
        for n in &mut self.floorplan.nodes {
            n.x_m *= factor;
            n.y_m *= factor;
        }
        for w in &mut self.floorplan.walls {
            w.x1 *= factor;
            w.y1 *= factor;
            w.x2 *= factor;
            w.y2 *= factor;
        }
        for z in &mut self.floorplan.zones {
            z.x_min *= factor;
            z.x_max *= factor;
            z.y_min *= factor;
            z.y_max *= factor;
        }
        self.invalidate_layout();
        Ok(format!("calibrated scale to {new_w:.1} x {new_d:.1} m"))
    }

    /// Run a custom synthetic walk-by across the current floorplan using real RTI physics.
    pub fn run_custom_walkby(
        &mut self,
        waypoints: &[(f32, f32)],
        speed_mps: f32,
        lighter_profile: bool,
    ) -> Result<String, CoreError> {
        let sc = simulate_custom_walkby(&self.floorplan, waypoints, speed_mps, lighter_profile)?;
        let csv = export_custom_walkby_csv(&self.floorplan, waypoints, speed_mps, lighter_profile)?;
        let first_ms = sc.frames.first().and_then(|f| f.log_ts_ms).unwrap_or(0);
        let last_ms = sc
            .frames
            .last()
            .and_then(|f| f.log_ts_ms)
            .unwrap_or(first_ms + 1_000)
            .max(first_ms + 1_000);
        let n_frames = sc.frames.len();
        self.frames = sc.frames;
        self.offline_nodes = sc.offline_nodes;
        self.activity = sc.activity;
        self.total_links = sc.total_links;
        self.source = SourceKind::Synthetic;
        self.span_ms = (first_ms, last_ms);
        self.at_ms = first_ms + (last_ms - first_ms) / 3;
        self.case = None;
        self.last_sim_csv = Some(csv);
        Ok(format!(
            "simulated {n_frames} synthetic RTI frames across {} waypoints",
            waypoints.len()
        ))
    }

    /// Find the closest node ID within `0.45 m` of `(x_m, y_m)`.
    #[must_use]
    pub fn hit_node(&self, x_m: f32, y_m: f32) -> Option<usize> {
        self.floorplan
            .nodes
            .iter()
            .filter(|n| (n.x_m - x_m).hypot(n.y_m - y_m) <= 0.45)
            .min_by(|a, b| {
                let da = (a.x_m - x_m).hypot(a.y_m - y_m);
                let db = (b.x_m - x_m).hypot(b.y_m - y_m);
                da.total_cmp(&db)
            })
            .map(|n| n.id)
    }

    /// Draw the Home Map into an RGBA buffer.
    pub fn draw_rgba(&mut self, width: u32, height: u32, mono: bool) -> Result<Vec<u8>, CoreError> {
        self.ensure_coverage()?;
        let frame_idx = self
            .frames
            .iter()
            .enumerate()
            .rfind(|(i, f)| f.log_ts_ms.unwrap_or((*i as u64) * 500) <= self.at_ms)
            .map(|(i, _)| i)
            .or_else(|| (!self.frames.is_empty()).then_some(0));
        let recon = frame_idx.and_then(|i| self.frames.get(i));
        let offline = frame_idx
            .and_then(|i| self.offline_nodes.get(i))
            .map_or(&[][..], Vec::as_slice);
        render_home_map_rgba(
            &self.floorplan,
            HomeMapRenderConfig {
                width,
                height,
                palette: if mono {
                    PaletteKind::Mono
                } else {
                    PaletteKind::RadioLight
                },
                source: self.source,
                at_ms: (!self.frames.is_empty()).then_some(self.at_ms),
                recon,
                coverage: if self.show_coverage {
                    self.coverage.as_ref()
                } else {
                    None
                },
                tracks: &self.activity.tracks,
                offline_node_ids: offline,
                total_links: self.total_links,
                transparent_room_bg: self.transparent_bg,
                selected_node_id: self.selected_node_id,
                show_links: self.show_links,
                show_all_trails: false,
            },
        )
    }
}

/// Functions the page calls. State lives in one thread-local, because a page has one thread.
#[allow(unsafe_code)]
pub mod exports {
    #[cfg(test)]
    mod tests;
    use super::{HomeSession, PickedFile, View, Viewer};
    use seefi_core::case_file::Case;
    use seefi_core::case_home::{
        CustomWalkPath, HomeCase, export_multi_walkby_csv, sample_dual_walkby_for_floorplan,
        simulate_multi_walkby,
    };
    use seefi_core::error::CoreError;
    use seefi_core::fixture::generate_canonical_v1;
    use seefi_core::home_map::{
        HomePreset, activity_events_to_json, home_floorplan_to_json, home_map_plot_bounds,
        summarize_zone_activity, zone_summary_to_json,
    };
    use seefi_core::layout::{auto_ring_nodes, plan_layout_with_draws, suggest_node_sequential};
    use seefi_core::provenance::SourceKind;
    use seefi_core::render::{RenderConfig, render_instrument};
    use seefi_core::sha256::sha256_hex;
    use std::cell::RefCell;

    struct Bookmark {
        ms: u64,
        span: (u64, u64),
        cursor: Option<u64>,
    }

    #[derive(Default)]
    struct Page {
        bookmark: Option<Bookmark>,
        input: Vec<u8>,
        files: Vec<PickedFile>,
        viewer: Option<Viewer>,
        case: Option<Case>,
        home: Option<HomeSession>,
        /// Last text result: a description, a digest or an error.
        text: String,
        rgba: Vec<u8>,
    }

    thread_local! {
        static PAGE: RefCell<Page> = RefCell::default();
    }

    /// Run `f`, keep its text, and return 1 for success or 0 for an error.
    fn run(f: impl FnOnce(&mut Page) -> Result<String, CoreError>) -> u32 {
        PAGE.with_borrow_mut(|p| {
            let result = f(p);
            let ok = u32::from(result.is_ok());
            p.text = result.unwrap_or_else(|e| e.to_string());
            ok
        })
    }

    fn viewer(p: &mut Page) -> Result<&mut Viewer, CoreError> {
        p.viewer
            .as_mut()
            .ok_or_else(|| CoreError::Format("no recording is open".to_owned()))
    }

    fn change(f: impl FnOnce(&mut Viewer)) {
        PAGE.with_borrow_mut(|p| p.viewer.as_mut().map(f));
    }

    /// Make room for `len` bytes and return where to write them.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_input(len: usize) -> *mut u8 {
        PAGE.with_borrow_mut(|p| {
            p.input = vec![0; len];
            p.input.as_mut_ptr()
        })
    }

    /// Take the input as one picked file: `name_len` bytes of name, then its contents.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_add_file(name_len: usize) -> u32 {
        run(|p| {
            let mut name = std::mem::take(&mut p.input);
            if name_len > name.len() {
                return Err(CoreError::Format("file name is incomplete".to_owned()));
            }
            let bytes = name.split_off(name_len);
            let name = String::from_utf8_lossy(&name).into_owned();
            p.files.push(PickedFile { name, bytes });
            Ok(String::new())
        })
    }

    /// Open the files added since the last call. On an error the open recording stays open.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_open() -> u32 {
        run(|p| {
            let files = std::mem::take(&mut p.files);
            let viewer = Viewer::open(&files)?;
            let text = viewer.describe();
            p.bookmark = None;
            p.case = None;
            p.viewer = Some(viewer);
            Ok(text)
        })
    }

    /// Open the built-in synthetic recording.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_example() -> u32 {
        run(|p| {
            let viewer = Viewer::example()?;
            let text = viewer.describe();
            p.bookmark = None;
            p.case = None;
            p.viewer = Some(viewer);
            Ok(text)
        })
    }

    /// The buttons of a scene on the first line, then what the narrator says.
    fn told(case: &Case) -> String {
        let scene = case.scene();
        format!("{}\n{}", scene.buttons.join("|"), scene.text)
    }

    /// Run one move in the case. Returns 2 with the next scene as text, 1 with a remark, or 0.
    fn play(f: impl FnOnce(&mut Case, &mut Viewer) -> Option<&'static str>) -> u32 {
        PAGE.with_borrow_mut(|p| {
            let (Some(case), Some(viewer)) = (&mut p.case, &mut p.viewer) else {
                return 0;
            };
            let remark = f(case, viewer);
            if remark.is_none() {
                p.bookmark = None;
            }
            p.text = remark.map_or_else(|| told(case), str::to_owned);
            2 - u32::from(remark.is_some())
        })
    }

    /// Open "Who killed movie night?". The text is its first scene.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_case_start() -> u32 {
        run(|p| {
            let (viewer, case) = Viewer::case()?;
            let text = told(&case);
            p.bookmark = None;
            p.viewer = Some(viewer);
            p.case = Some(case);
            Ok(text)
        })
    }

    /// Tap the image, which is `width` by `height` pixels. Returns as [`play`] does. A tap outside
    /// the waterfall does nothing.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_case_tap(x: f64, y: f64, width: u32, height: u32) -> u32 {
        let spot = PAGE.with_borrow(|p| p.viewer.as_ref()?.spot((x, y), width, height));
        let Some((hz, ms)) = spot else {
            return 0;
        };
        play(|case, viewer| {
            viewer.cursor_hz = None;
            case.tap(case.who(hz, ms))
        })
    }

    /// Press a button of the current scene.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_case_press(button: u32) -> u32 {
        play(|case, viewer| {
            viewer.cursor_hz = None;
            case.press(button as usize)
        })
    }

    /// Point out the answer with the cursor and go on.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_case_give_up() -> u32 {
        play(|case, viewer| {
            viewer.cursor_hz = case.give_up();
            None
        })
    }

    /// How far the recording may play in this scene, in milliseconds.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_case_until_ms() -> f64 {
        PAGE.with_borrow(|p| p.case.as_ref().map_or(0.0, |c| c.scene().until_ms as f64))
    }

    /// List the visible rows of the synthetic case in time order.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_case_rows() -> u32 {
        run(|p| {
            let until = p
                .case
                .as_ref()
                .ok_or_else(|| CoreError::Format("Open Case 001 first".into()))?
                .scene()
                .until_ms;
            let rows = super::case_rows::rows(&viewer(p)?.timeline, until, 0);
            Ok(rows
                .iter()
                .map(|r| {
                    format!(
                        "{}\t{}\t{}\t{}\t{}",
                        r.ms,
                        u8::from(r.changed),
                        r.gap_until.unwrap_or_default(),
                        r.label,
                        r.detail
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"))
        })
    }

    /// Inspect a sweep and bin (zero selects its peak). With submit, try
    /// the same cell as a tap, without revealing its identity in advance.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_case_cell(index: u32, bin: u32, submit: u32) -> u32 {
        let point = PAGE.with_borrow_mut(|p| {
            let scene = p.case.as_ref()?.scene();
            if bin as usize > super::case_rows::MAX_BINS
                || (submit != 0 && !scene.buttons.is_empty())
            {
                return None;
            }
            let until = scene.until_ms;
            let v = p.viewer.as_mut()?;
            let rows = super::case_rows::rows(&v.timeline, until, bin as usize);
            let row = rows.get(index as usize)?;
            if submit != 0 && row.hz.is_none() && row.gap_until.is_none() {
                return None;
            }
            if submit == 0 {
                p.bookmark.get_or_insert(Bookmark {
                    ms: v.at_ms,
                    span: v.view,
                    cursor: v.cursor_hz,
                });
                v.view = (v.full.low().as_hz(), v.full.high().as_hz());
                v.cursor_hz = row.hz;
                v.seek(row.gap_until.unwrap_or(row.ms));
                p.text = format!("{}. {}", row.label, row.detail);
            }
            Some((row.ms, row.hz))
        });
        match point {
            None => 0,
            Some((ms, Some(hz))) if submit != 0 => play(|case, _| case.tap(case.who(hz, ms))),
            Some((_, None)) if submit != 0 => {
                play(|case, _| case.tap(seefi_core::case_file::Suspect::Gap))
            }
            Some(_) => 1,
        }
    }

    /// Return to the time, zoom and cursor before the first inspection.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_case_return() -> f64 {
        PAGE.with_borrow_mut(|p| {
            if let (Some(mark), Some(v)) = (p.bookmark.take(), &mut p.viewer) {
                v.seek(mark.ms);
                v.view = mark.span;
                v.cursor_hz = mark.cursor;
                return mark.ms as f64;
            }
            -1.0
        })
    }

    /// Bounded three-level waterfall change timeline JSON (overview, time intervals, frequency bands).
    ///
    /// During Case 001, entries are strictly capped at `scene().until_ms` so future scenes never leak.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_nav_timeline_json() -> u32 {
        run(|p| {
            let until = p.case.as_ref().map(|c| c.scene().until_ms);
            Ok(viewer(p)?.change_timeline(until).to_json())
        })
    }

    /// Short on-demand comparison of change interval `interval_index` with intervals on either side.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_nav_compare(interval_index: u32) -> u32 {
        run(|p| {
            let until = p.case.as_ref().map(|c| c.scene().until_ms);
            let nav = viewer(p)?.change_timeline(until);
            nav.compare_interval(interval_index as usize)
                .ok_or_else(|| CoreError::Format("no change interval at that index".to_owned()))
        })
    }

    /// Find the change-interval index covering `ms`, or `-1` if no recording is open.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_nav_find_interval(ms: f64) -> i32 {
        PAGE.with_borrow(|p| {
            let Some(v) = p.viewer.as_ref() else {
                return -1;
            };
            let until = p.case.as_ref().map(|c| c.scene().until_ms);
            let nav = v.change_timeline(until);
            nav.interval_at_ms(ms.max(0.0) as u64)
                .map_or(-1, |idx| idx as i32)
        })
    }

    /// Jump to an exact `(row_index, bin)` cell on the waterfall canvas (0 selects peak) and save a bookmark.
    ///
    /// When `submit != 0` during a Case 001 tap scene, submits the exact cell or gap as a clue tap.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_nav_jump(row_index: u32, bin: u32, submit: u32) -> u32 {
        let point = PAGE.with_borrow_mut(|p| {
            let until = p.case.as_ref().map(|c| c.scene().until_ms);
            if submit != 0 {
                let scene = p.case.as_ref()?.scene();
                if !scene.buttons.is_empty() {
                    return None;
                }
            }
            let v = p.viewer.as_mut()?;
            let nav = v.change_timeline(until);
            let cell = nav.inspect_cell(&v.timeline, row_index as usize, bin as usize)?;
            if submit != 0 && cell.center_hz.is_none() && cell.gap_until_ms.is_none() {
                return None;
            }
            if submit == 0 {
                p.bookmark.get_or_insert(Bookmark {
                    ms: v.at_ms,
                    span: v.view,
                    cursor: v.cursor_hz,
                });
                v.view = (v.full.low().as_hz(), v.full.high().as_hz());
                v.cursor_hz = cell.center_hz;
                v.seek(cell.gap_until_ms.unwrap_or(cell.ms));
                p.text = cell.text;
            }
            Some((cell.ms, cell.center_hz, cell.gap_until_ms))
        });
        match point {
            None => 0,
            Some((ms, Some(hz), _)) if submit != 0 => play(|case, _| case.tap(case.who(hz, ms))),
            Some((_, None, Some(_))) if submit != 0 => {
                play(|case, _| case.tap(seefi_core::case_file::Suspect::Gap))
            }
            Some(_) => 1,
        }
    }

    /// Restore the time, zoom, and cursor saved before the first change-timeline inspection.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_nav_return() -> f64 {
        seefi_case_return()
    }

    /// Text description of the open recording.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_describe() -> u32 {
        run(|p| Ok(viewer(p)?.describe()))
    }

    /// Draw into the image buffer as RGBA.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_draw(landscape: u32, width: u32, height: u32, mono: u32) -> u32 {
        run(|p| {
            let view = if landscape == 0 {
                View::Waterfall
            } else {
                View::Landscape
            };
            let fb = viewer(p)?.draw(view, width, height, mono != 0)?;
            p.rgba.clear();
            p.rgba.extend(
                fb.rgb
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .flat_map(|c| [c[0], c[1], c[2], 255]),
            );
            Ok(String::new())
        })
    }

    /// Digest of the reference image that every platform must reproduce, for the parity test.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_reference_digest() -> u32 {
        run(|_| {
            let (spec, timeline) = generate_canonical_v1()?;
            let config = RenderConfig {
                freeze_at_ms: Some(12_000),
                cursor_freq_hz: Some(spec.hop_to_hz),
                ..RenderConfig::default()
            };
            let png = render_instrument(&timeline, config)?.to_png_bytes();
            Ok(sha256_hex(&png))
        })
    }

    /// Where the image is.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_image() -> *const u8 {
        PAGE.with_borrow(|p| p.rgba.as_ptr())
    }

    /// Where the last text result is.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_text() -> *const u8 {
        PAGE.with_borrow(|p| p.text.as_ptr())
    }

    /// Length of the last text result in bytes.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_text_len() -> usize {
        PAGE.with_borrow(|p| p.text.len())
    }

    /// Start of the recording in milliseconds.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_start_ms() -> f64 {
        PAGE.with_borrow(|p| p.viewer.as_ref().map_or(0.0, |v| v.span_ms().0 as f64))
    }

    /// End of the recording in milliseconds.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_end_ms() -> f64 {
        PAGE.with_borrow(|p| p.viewer.as_ref().map_or(0.0, |v| v.span_ms().1 as f64))
    }

    /// See [`Viewer::seek`].
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_seek(ms: f64) {
        change(|v| v.seek(ms.max(0.0) as u64));
    }

    /// See [`Viewer::zoom`].
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_zoom(factor: f64, around: f64) {
        if factor.is_finite() && around.is_finite() {
            change(|v| v.zoom(factor, around));
        }
    }

    /// See [`Viewer::pan`].
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_pan(share: f64) {
        if share.is_finite() {
            change(|v| v.pan(share));
        }
    }

    /// See [`Viewer::cursor`]. A negative `x` removes the cursor.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_cursor(x: f64, width: u32) {
        change(|v| v.cursor((x >= 0.0).then_some(x), width));
    }

    /// See [`Viewer::reset`].
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_reset() {
        change(Viewer::reset);
    }

    /// See [`Viewer::orbit`].
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_orbit(yaw: f32, pitch: f32, distance: f32) {
        if yaw.is_finite() && pitch.is_finite() && distance.is_finite() {
            change(|v| v.orbit(yaw, pitch, distance));
        }
    }

    fn home(p: &mut Page) -> Result<&mut HomeSession, CoreError> {
        p.home
            .as_mut()
            .ok_or_else(|| CoreError::Format("no home floorplan is open".to_owned()))
    }

    fn home_told(case: &HomeCase) -> String {
        let sc = case.scene();
        format!("{}\n{}", sc.buttons.join("|"), sc.text)
    }

    fn home_play(f: impl FnOnce(&mut HomeCase) -> Option<&'static str>) -> u32 {
        PAGE.with_borrow_mut(|p| {
            let Some(sess) = p.home.as_mut() else {
                return 0;
            };
            let Some(case) = sess.case.as_mut() else {
                return 0;
            };
            let remark = f(case);
            let next_ms = case.scene().at_ms;
            let text = remark.map_or_else(|| home_told(case), str::to_owned);
            if remark.is_none() {
                sess.at_ms = next_ms;
            }
            p.text = text;
            2 - u32::from(remark.is_some())
        })
    }

    /// Open a starter home preset (`0`=RanchHome, `1`=Apartment, `2`=LabRoom).
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_open_preset(preset_idx: u32) -> u32 {
        run(|p| {
            let preset = match preset_idx {
                1 => HomePreset::Apartment,
                2 => HomePreset::LabRoom,
                _ => HomePreset::RanchHome,
            };
            let sess = HomeSession::from_preset(preset);
            let name = sess.floorplan.name.clone();
            p.home = Some(sess);
            Ok(name)
        })
    }

    /// Open Case 002 ("Who ran to the front window at 2:14 PM?").
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_open_case() -> u32 {
        run(|p| {
            let sess = HomeSession::open_case()?;
            let text = sess.case.as_ref().map_or_else(String::new, home_told);
            p.home = Some(sess);
            Ok(text)
        })
    }

    /// Open floorplan JSON and/or RTI mesh CSV added with `seefi_add_file`.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_open_files() -> u32 {
        run(|p| {
            let files = std::mem::take(&mut p.files);
            if p.home.is_none() {
                p.home = Some(HomeSession::from_preset(HomePreset::RanchHome));
            }
            home(p)?.open_files(&files)
        })
    }

    /// Render the Home Map into the RGBA image buffer.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_draw(width: u32, height: u32, mono: u32) -> u32 {
        run(|p| {
            let rgba = home(p)?.draw_rgba(width, height, mono != 0)?;
            p.rgba = rgba;
            Ok(String::new())
        })
    }

    /// Seek the Home Map playback clock (milliseconds).
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_seek(ms: f64) {
        PAGE.with_borrow_mut(|p| {
            if let Some(h) = p.home.as_mut() {
                h.at_ms = (ms.max(0.0) as u64).clamp(h.span_ms.0, h.span_ms.1);
            }
        });
    }

    /// Home Map recording start time (ms).
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_start_ms() -> f64 {
        PAGE.with_borrow(|p| p.home.as_ref().map_or(0.0, |h| h.span_ms.0 as f64))
    }

    /// Home Map recording end time (ms).
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_end_ms() -> f64 {
        PAGE.with_borrow(|p| p.home.as_ref().map_or(1_000.0, |h| h.span_ms.1 as f64))
    }

    /// Timestamp of the current Case 002 scene (ms).
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_case_at_ms() -> f64 {
        PAGE.with_borrow(|p| {
            p.home
                .as_ref()
                .and_then(|h| h.case.as_ref())
                .map_or(0.0, |c| c.scene().at_ms as f64)
        })
    }

    /// Set whether the room interior stays transparent over an uploaded floorplan diagram.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_set_transparent(on: u32) {
        PAGE.with_borrow_mut(|p| {
            if let Some(h) = p.home.as_mut() {
                h.transparent_bg = on != 0;
            }
        });
    }

    /// Toggle coverage preview overlay (returns 1 if enabled after toggle).
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_toggle_coverage(on: u32) -> u32 {
        run(|p| {
            let h = home(p)?;
            h.show_coverage = on != 0;
            h.ensure_coverage()?;
            Ok(if h.show_coverage { "on" } else { "off" }.to_owned())
        })
    }

    /// Update room width & depth in meters.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_set_dims(width_m: f32, depth_m: f32) -> u32 {
        run(|p| {
            home(p)?.set_dims(width_m, depth_m)?;
            Ok(String::new())
        })
    }

    /// Add a sensor node at canvas pixel `(px, py)` on a `(width, height)` canvas.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_add_node_px(px: f32, py: f32, width: u32, height: u32) -> u32 {
        run(|p| {
            let h = home(p)?;
            let b = home_map_plot_bounds(&h.floorplan, width, height);
            let (xm, ym) = b.to_room_xy(px, py).ok_or_else(|| {
                CoreError::Format("click inside the room area to place a node".to_owned())
            })?;
            let id = h.add_node(xm, ym)?;
            Ok(format!("added node N{id} at ({xm:.2}, {ym:.2}) m"))
        })
    }

    /// Hit-test a sensor node at canvas pixel `(px, py)`. Returns node ID or `-1`.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_hit_node_px(px: f32, py: f32, width: u32, height: u32) -> i32 {
        PAGE.with_borrow_mut(|p| {
            let Some(h) = p.home.as_mut() else {
                return -1;
            };
            let b = home_map_plot_bounds(&h.floorplan, width, height);
            let hit = b.to_room_xy(px, py).and_then(|(xm, ym)| h.hit_node(xm, ym));
            h.selected_node_id = hit;
            hit.map_or(-1, |id| id as i32)
        })
    }

    /// Move node `id` to canvas pixel `(px, py)`.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_move_node_px(id: u32, px: f32, py: f32, width: u32, height: u32) {
        PAGE.with_borrow_mut(|p| {
            if let Some(h) = p.home.as_mut() {
                let b = home_map_plot_bounds(&h.floorplan, width, height);
                if let Some((xm, ym)) = b.to_room_xy(px, py) {
                    h.move_node(id as usize, xm, ym);
                }
            }
        });
    }

    /// Remove the currently selected node (keeps at least 4 nodes).
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_remove_selected_node() -> u32 {
        run(|p| {
            let h = home(p)?;
            let id = h
                .selected_node_id
                .ok_or_else(|| CoreError::Format("select a node first".to_owned()))?;
            h.remove_node(id)?;
            Ok(format!("removed node N{id}"))
        })
    }

    /// Add a named zone from text in `p.input` (`name|x0|y0|x1|y1|outside`).
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_add_zone() -> u32 {
        run(|p| {
            let bytes = std::mem::take(&mut p.input);
            if bytes.len() > 256 * 1024 {
                return Err(CoreError::Format("input exceeds 256 KiB limit".to_owned()));
            }
            let raw = String::from_utf8(bytes)
                .map_err(|_| CoreError::Format("zone text is not UTF-8".to_owned()))?;
            let parts: Vec<&str> = raw.split('|').collect();
            if parts.len() < 6 {
                return Err(CoreError::Format(
                    "expected name|x0|y0|x1|y1|outside".to_owned(),
                ));
            }
            let num = |s: &str| {
                s.trim()
                    .parse::<f32>()
                    .map_err(|_| CoreError::Format(format!("invalid number '{s}'")))
            };
            home(p)?.add_zone(
                parts[0].to_owned(),
                num(parts[1])?,
                num(parts[2])?,
                num(parts[3])?,
                num(parts[4])?,
                parts[5].trim() == "1" || parts[5].trim().eq_ignore_ascii_case("true"),
            )?;
            Ok("added zone".to_owned())
        })
    }

    /// Write the activity log JSON into `p.text`.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_events_json() -> u32 {
        run(|p| Ok(activity_events_to_json(&home(p)?.activity)))
    }

    /// Write the current floorplan `room.json` into `p.text`.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_export_json() -> u32 {
        run(|p| Ok(home_floorplan_to_json(&home(p)?.floorplan)))
    }

    /// Tap the Home Map canvas during Case 002.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_case_tap(px: f32, py: f32, width: u32, height: u32) -> u32 {
        let spot = PAGE.with_borrow(|p| {
            let h = p.home.as_ref()?;
            let b = home_map_plot_bounds(&h.floorplan, width, height);
            let (xm, ym) = b.to_room_xy(px, py)?;
            Some((xm, ym, h.at_ms))
        });
        let Some((xm, ym, ms)) = spot else {
            return 0;
        };
        home_play(|case| case.tap(case.who_at(xm, ym, ms)))
    }

    /// Press a Case 002 button.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_case_press(button: u32) -> u32 {
        home_play(|case| case.press(button as usize))
    }

    /// Skip the current Case 002 tap clue.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_case_give_up() -> u32 {
        home_play(|case| {
            let _ = case.give_up();
            None
        })
    }

    /// Open the "Busy Evening" scenario (2 simultaneous crossing shadows).
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_open_busy_evening() -> u32 {
        run(|p| {
            let sess = HomeSession::open_busy_evening()?;
            let n = sess.frames.len();
            p.home = Some(sess);
            Ok(format!(
                "Busy Evening: {n} synthetic frames (2 crossing shadows)"
            ))
        })
    }

    /// Toggle RF mesh link beam rendering.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_toggle_links(on: u32) -> u32 {
        run(|p| {
            let h = home(p)?;
            h.show_links = on != 0;
            Ok(if h.show_links { "on" } else { "off" }.to_owned())
        })
    }

    /// Add an interior wall segment from two canvas pixel points.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_add_wall_px(
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        width: u32,
        height: u32,
    ) -> u32 {
        run(|p| {
            let h = home(p)?;
            let b = home_map_plot_bounds(&h.floorplan, width, height);
            let p0 = b.to_room_xy(x0, y0).ok_or_else(|| {
                CoreError::Format("drag inside the floorplan to add a wall".to_owned())
            })?;
            let p1 = b.to_room_xy(x1, y1).ok_or_else(|| {
                CoreError::Format("drag inside the floorplan to add a wall".to_owned())
            })?;
            h.add_wall(p0.0, p0.1, p1.0, p1.1)?;
            Ok(format!("added wall ({} total)", h.floorplan.walls.len()))
        })
    }

    /// Remove the most recently added wall.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_undo_wall() -> u32 {
        run(|p| {
            let h = home(p)?;
            if h.floorplan.walls.pop().is_some() {
                Ok(format!("removed wall ({} left)", h.floorplan.walls.len()))
            } else {
                Err(CoreError::Format("no walls to remove".to_owned()))
            }
        })
    }

    /// Add a named zone from canvas drag corners; zone name is passed in `p.input`.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_add_zone_px(
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        width: u32,
        height: u32,
        outside: u32,
    ) -> u32 {
        run(|p| {
            let bytes = std::mem::take(&mut p.input);
            if bytes.len() > 256 * 1024 {
                return Err(CoreError::Format("input exceeds 256 KiB limit".to_owned()));
            }
            let name = String::from_utf8(bytes)
                .map_err(|_| CoreError::Format("zone name is not UTF-8".to_owned()))?;
            let h = home(p)?;
            let b = home_map_plot_bounds(&h.floorplan, width, height);
            let p0 = b.to_room_xy(x0, y0).ok_or_else(|| {
                CoreError::Format("drag inside the floorplan to draw a zone".to_owned())
            })?;
            let p1 = b.to_room_xy(x1, y1).ok_or_else(|| {
                CoreError::Format("drag inside the floorplan to draw a zone".to_owned())
            })?;
            if (p1.0 - p0.0).abs() < 0.25 || (p1.1 - p0.1).abs() < 0.25 {
                return Err(CoreError::Format(
                    "drag a larger rectangle (>= 0.25 m on each side)".to_owned(),
                ));
            }
            h.add_zone(name, p0.0, p0.1, p1.0, p1.1, outside != 0)?;
            Ok(format!("added zone ({} total)", h.floorplan.zones.len()))
        })
    }

    /// Remove the most recently added zone.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_undo_zone() -> u32 {
        run(|p| {
            let h = home(p)?;
            if h.floorplan.zones.pop().is_some() {
                Ok(format!("removed zone ({} left)", h.floorplan.zones.len()))
            } else {
                Err(CoreError::Format("no zones to remove".to_owned()))
            }
        })
    }

    /// Calibrate floorplan meter scale from two canvas points and a known distance in meters.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_calibrate_scale_px(
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        known_m: f32,
        width: u32,
        height: u32,
    ) -> u32 {
        run(|p| {
            let h = home(p)?;
            let b = home_map_plot_bounds(&h.floorplan, width, height);
            let p0 = b
                .to_room_xy(x0, y0)
                .ok_or_else(|| CoreError::Format("click two points inside the map".to_owned()))?;
            let p1 = b
                .to_room_xy(x1, y1)
                .ok_or_else(|| CoreError::Format("click two points inside the map".to_owned()))?;
            let current_m = (p1.0 - p0.0).hypot(p1.1 - p0.1);
            h.calibrate_scale(current_m, known_m)
        })
    }

    /// Simulate a custom walk-by path passed via `p.input` as `"W,H;x0,y0;x1,y1;..."`.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_simulate_walkby(speed_mps: f32, lighter: u32) -> u32 {
        run(|p| {
            let bytes = std::mem::take(&mut p.input);
            if bytes.len() > 256 * 1024 {
                return Err(CoreError::Format("input exceeds 256 KiB limit".to_owned()));
            }
            let raw = String::from_utf8(bytes)
                .map_err(|_| CoreError::Format("waypoints are not UTF-8".to_owned()))?;
            let mut parts = raw.split(';').filter(|s| !s.trim().is_empty());
            let dims = parts
                .next()
                .ok_or_else(|| CoreError::Format("missing canvas dimensions".to_owned()))?;
            let mut dim_it = dims.split(',');
            let width: u32 = dim_it
                .next()
                .and_then(|s| s.trim().parse().ok())
                .ok_or_else(|| CoreError::Format("bad canvas width".to_owned()))?;
            let height: u32 = dim_it
                .next()
                .and_then(|s| s.trim().parse().ok())
                .ok_or_else(|| CoreError::Format("bad canvas height".to_owned()))?;
            let h = home(p)?;
            let b = home_map_plot_bounds(&h.floorplan, width, height);
            let mut pts = Vec::new();
            for pair in parts {
                if pts.len() >= 64 {
                    return Err(CoreError::Format(
                        "a walk-by path can have at most 64 waypoints".to_owned(),
                    ));
                }
                let mut it = pair.split(',');
                let px: f32 = it
                    .next()
                    .and_then(|s| s.trim().parse().ok())
                    .ok_or_else(|| CoreError::Format("bad waypoint x".to_owned()))?;
                let py: f32 = it
                    .next()
                    .and_then(|s| s.trim().parse().ok())
                    .ok_or_else(|| CoreError::Format("bad waypoint y".to_owned()))?;
                if let Some((xm, ym)) = b.to_room_xy(px, py) {
                    pts.push((xm, ym));
                }
            }
            h.run_custom_walkby(&pts, speed_mps, lighter != 0)
        })
    }

    /// Write the last simulated walk-by RTI mesh CSV into `p.text`.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_export_sim_csv() -> u32 {
        run(|p| {
            let h = home(p)?;
            h.last_sim_csv
                .clone()
                .ok_or_else(|| CoreError::Format("run a walk-by simulation first".to_owned()))
        })
    }

    /// Write compact room dimensions & counts JSON into `p.text`.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_dims_json() -> u32 {
        run(|p| {
            let fp = &home(p)?.floorplan;
            Ok(format!(
                "{{\"width_m\":{:.2},\"depth_m\":{:.2},\"nodes\":{},\"zones\":{},\"walls\":{}}}",
                fp.room.width_m,
                fp.room.depth_m,
                fp.nodes.len(),
                fp.zones.len(),
                fp.walls.len()
            ))
        })
    }

    /// Replace sensor nodes with an evenly spaced perimeter ring of `count` nodes (4..=32).
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_auto_ring(count: u32) -> u32 {
        run(|p| {
            let h = home(p)?;
            h.floorplan.nodes = auto_ring_nodes(h.floorplan.room, count as usize);
            h.selected_node_id = None;
            h.invalidate_layout();
            Ok(format!(
                "placed {} evenly spaced perimeter sensors",
                h.floorplan.nodes.len()
            ))
        })
    }

    /// Single-threaded, WASM-safe search for one extra sensor maximizing mean room coverage.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_suggest_node() -> u32 {
        run(|p| {
            let h = home(p)?;
            if h.floorplan.nodes.len() >= 32 {
                return Err(CoreError::Format(
                    "a floorplan can have at most 32 nodes".to_owned(),
                ));
            }
            let base = plan_layout_with_draws(h.floorplan.room, &h.floorplan.nodes, 0.5, 4)?;
            let before = base.mean_found() * 100.0;
            let (node, improved) = suggest_node_sequential(&base, 0.5, 4, 1.0)?;
            let after = improved.mean_found() * 100.0;
            let id = node.id;
            let (x, y) = (node.x_m, node.y_m);
            h.floorplan.nodes.push(node);
            h.coverage = Some(improved);
            h.show_coverage = true;
            h.selected_node_id = Some(id);
            h.total_links = h.floorplan.nodes.len() * h.floorplan.nodes.len().saturating_sub(1) / 2;
            Ok(format!(
                "placed N{id} at ({x:.1}, {y:.1}) m (coverage {before:.0}% -> {after:.0}%)"
            ))
        })
    }

    /// Write per-zone activity summary JSON into `p.text`.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_zone_summary_json() -> u32 {
        run(|p| {
            let h = home(p)?;
            Ok(zone_summary_to_json(&summarize_zone_activity(
                &h.floorplan,
                &h.activity,
            )))
        })
    }

    /// Format hovered meter coordinates and zone name for the live HUD pill.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_hover_info(px: f32, py: f32, width: u32, height: u32) -> u32 {
        run(|p| {
            let h = home(p)?;
            let b = home_map_plot_bounds(&h.floorplan, width, height);
            let Some((xm, ym)) = b.to_room_xy(px, py) else {
                return Ok(String::new());
            };
            let zone = h.floorplan.zone_name_at(xm, ym);
            Ok(format!("({xm:.2}, {ym:.2}) m · {zone}"))
        })
    }

    /// Simulate 1–4 queued walk-by paths passed via `p.input`:
    /// line 1: `"W,H"`, each subsequent line: `"speed,delay,lighter;x0,y0;x1,y1;..."`.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_simulate_multi_walkby() -> u32 {
        run(|p| {
            let bytes = std::mem::take(&mut p.input);
            if bytes.len() > 256 * 1024 {
                return Err(CoreError::Format("input exceeds 256 KiB limit".to_owned()));
            }
            let raw = String::from_utf8(bytes)
                .map_err(|_| CoreError::Format("paths are not UTF-8".to_owned()))?;
            let mut lines = raw.lines().map(str::trim).filter(|l| !l.is_empty());
            let dims = lines
                .next()
                .ok_or_else(|| CoreError::Format("missing canvas dimensions".to_owned()))?;
            let mut dit = dims.split(',');
            let width: u32 = dit
                .next()
                .and_then(|s| s.trim().parse().ok())
                .ok_or_else(|| CoreError::Format("bad canvas width".to_owned()))?;
            let height: u32 = dit
                .next()
                .and_then(|s| s.trim().parse().ok())
                .ok_or_else(|| CoreError::Format("bad canvas height".to_owned()))?;
            let h = home(p)?;
            let b = home_map_plot_bounds(&h.floorplan, width, height);
            let mut paths = Vec::new();
            for line in lines {
                let mut segs = line.split(';').filter(|s| !s.trim().is_empty());
                let meta = segs
                    .next()
                    .ok_or_else(|| CoreError::Format("missing path metadata".to_owned()))?;
                let mut mit = meta.split(',');
                let speed_mps: f32 = mit
                    .next()
                    .and_then(|s| s.trim().parse().ok())
                    .unwrap_or(1.4);
                let start_delay_s: f32 = mit
                    .next()
                    .and_then(|s| s.trim().parse().ok())
                    .unwrap_or(0.0);
                let lighter_profile = mit.next().is_some_and(|s| s.trim() == "1");
                let mut waypoints = Vec::new();
                for pair in segs {
                    if waypoints.len() >= 64 {
                        return Err(CoreError::Format(
                            "a walk-by path can have at most 64 waypoints".to_owned(),
                        ));
                    }
                    let mut pit = pair.split(',');
                    let px: f32 = pit
                        .next()
                        .and_then(|s| s.trim().parse().ok())
                        .ok_or_else(|| CoreError::Format("bad waypoint x".to_owned()))?;
                    let py: f32 = pit
                        .next()
                        .and_then(|s| s.trim().parse().ok())
                        .ok_or_else(|| CoreError::Format("bad waypoint y".to_owned()))?;
                    if let Some(xy) = b.to_room_xy(px, py) {
                        waypoints.push(xy);
                    }
                }
                if waypoints.len() >= 2 {
                    paths.push(CustomWalkPath {
                        waypoints,
                        speed_mps,
                        start_delay_s,
                        lighter_profile,
                    });
                }
            }
            let sc = simulate_multi_walkby(&h.floorplan, &paths)?;
            let csv = export_multi_walkby_csv(&h.floorplan, &paths)?;
            let first_ms = sc.frames.first().and_then(|f| f.log_ts_ms).unwrap_or(0);
            let last_ms = sc
                .frames
                .last()
                .and_then(|f| f.log_ts_ms)
                .unwrap_or(first_ms + 1_000)
                .max(first_ms + 1_000);
            let n_frames = sc.frames.len();
            h.frames = sc.frames;
            h.offline_nodes = sc.offline_nodes;
            h.activity = sc.activity;
            h.total_links = sc.total_links;
            h.source = SourceKind::Synthetic;
            h.span_ms = (first_ms, last_ms);
            h.at_ms = first_ms + (last_ms - first_ms) / 3;
            h.case = None;
            h.last_sim_csv = Some(csv);
            Ok(format!(
                "simulated {n_frames} synthetic frames across {} path(s)",
                paths.len()
            ))
        })
    }

    /// Run a scaled 2-shadow sample walk-by across the active floorplan.
    #[unsafe(no_mangle)]
    pub extern "C" fn seefi_home_load_sample_walkby() -> u32 {
        run(|p| {
            let h = home(p)?;
            let paths = sample_dual_walkby_for_floorplan(&h.floorplan);
            let sc = simulate_multi_walkby(&h.floorplan, &paths)?;
            let csv = export_multi_walkby_csv(&h.floorplan, &paths)?;
            let first_ms = sc.frames.first().and_then(|f| f.log_ts_ms).unwrap_or(0);
            let last_ms = sc
                .frames
                .last()
                .and_then(|f| f.log_ts_ms)
                .unwrap_or(first_ms + 1_000)
                .max(first_ms + 1_000);
            h.frames = sc.frames;
            h.offline_nodes = sc.offline_nodes;
            h.activity = sc.activity;
            h.total_links = sc.total_links;
            h.source = SourceKind::Synthetic;
            h.span_ms = (first_ms, last_ms);
            h.at_ms = first_ms + (last_ms - first_ms) / 3;
            h.case = None;
            h.last_sim_csv = Some(csv);
            Ok(format!(
                "simulated 2-shadow walk-by scaled to {:.1} x {:.1} m",
                h.floorplan.room.width_m, h.floorplan.room.depth_m
            ))
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn file(name: &str, bytes: &[u8]) -> PickedFile {
        PickedFile {
            name: name.to_owned(),
            bytes: bytes.to_vec(),
        }
    }

    #[test]
    fn both_sweep_tools_are_told_apart() {
        let hackrf = "2026-01-01, 12:00:00.000000, 2400000000, 2405000000, 1000000.00, 20, -70, -71, -72, -73, -74\n\
                      2026-01-01, 12:00:00.100000, 2400000000, 2405000000, 1000000.00, 20, -70, -71, -72, -73, -74\n";
        let rtl = "2026-01-01, 12:00:00, 100000000, 100500000, 100000.00, 20, -30, -31, -32, -33, -34\n\
                   2026-01-01, 12:00:10, 100000000, 100500000, 100000.00, 20, -30, -31, -32, -33, -34\n";
        let low = |csv: &str| {
            let v = Viewer::open(&[file("scan.csv", csv.as_bytes())]).unwrap();
            v.full.low().as_hz()
        };
        let strong = Viewer::open(&[file("scan.csv", rtl.as_bytes())]).unwrap();
        assert!(strong.scale.max_db > -30.0 && strong.scale.locked);
        // Importers move the edges by up to one bin.
        assert!((2_400..=2_401).contains(&(low(hackrf) / 1_000_000)));
        assert!((99..=100).contains(&(low(rtl) / 1_000_000)));
    }

    #[test]
    fn missing_partners_and_unknown_files_are_explained() {
        let error = |files: &[PickedFile]| Viewer::open(files).err().unwrap().to_string();
        assert!(error(&[file("a.sigmf-meta", b"{}")]).contains(".sigmf-data"));
        assert!(error(&[file("a.seefi-bin", b"")]).contains(".seefi-meta.json"));
        assert!(error(&[file("photo.jpg", &[0xFF, 0xD8, 0xFF])]).contains("not a text file"));
        assert!(error(&[]).contains("one recording"));
        assert!(error(&[file("notes.txt", b"hello")]).contains("does not look like"));
    }

    /// Plays the case through the picture: finds a pixel for each suspect and taps it.
    #[test]
    fn the_case_can_be_solved_by_tapping() {
        use seefi_core::case_file::Need;
        let (mut v, mut case) = Viewer::case().unwrap();
        let (width, height) = (520, 700);
        let mut taps = 0;
        for _ in 0..13 {
            let scene = case.scene();
            v.seek(scene.until_ms);
            match scene.need {
                Need::Button(b) => assert_eq!(case.press(b), None),
                Need::Tap(who) => {
                    let hits = (0..height)
                        .step_by(4)
                        .flat_map(|y| (0..width).step_by(4).map(move |x| (x, y)))
                        .filter(|&(x, y)| {
                            v.spot((f64::from(x), f64::from(y)), width, height)
                                .is_some_and(|(hz, ms)| case.who(hz, ms) == who)
                        })
                        .count();
                    // Big enough to hit with a finger.
                    assert!(hits >= 100, "{who:?} has {hits} spots");
                    assert_eq!(case.tap(who), None);
                    taps += 1;
                }
            }
        }
        assert_eq!(taps, 5);
        assert_eq!(v.spot((5.0, 300.0), width, height), None);
        assert_eq!(v.spot((300.0, 20.0), width, height), None);
    }

    #[test]
    fn zoom_pan_and_seek_stay_inside_the_recording() {
        let mut v = Viewer::example().unwrap();
        let full = v.view;
        v.zoom(0.5, 0.25);
        assert_eq!(v.view.1 - v.view.0, (full.1 - full.0) / 2);
        v.pan(-10.0);
        assert_eq!(v.view.0, full.0);
        v.pan(10.0);
        assert_eq!(v.view.1, full.1);
        v.zoom(0.0, 0.5);
        assert_eq!(v.view.1 - v.view.0, 16 * 78_125);
        assert!(v.draw(View::Waterfall, 360, 640, false).is_ok());
        v.orbit(50.0, 5.0, 2.0);
        let usual = Viewer::example().unwrap().camera.yaw_deg;
        assert_ne!(v.camera.yaw_deg, usual);
        v.reset();
        assert_eq!(v.view, full);
        assert_eq!(v.camera.yaw_deg, usual);
        v.seek(u64::MAX);
        assert_eq!(v.at_ms, v.span_ms.1);
        v.seek(0);
        assert!(v.draw(View::Landscape, 360, 640, true).is_ok());
    }
}
