//! Live multi-node ESP32 Radio Tomographic Imaging (RTI) mesh stream ingestor.
//!
//! Parses streaming CSV or NDJSON link RSSI telemetry emitted by a TDMA ESP-NOW / Wi-Fi
//! transceiver ring (`ts_ms,tx_id,rx_id,rssi_dbm` or `{"ts_ms":..,"tx":..,"rx":..,"rssi_dbm":..}`),
//! learns each link's quiet-room trimmed-median baseline online, masks stale/dropped links via
//! `RtiSolver::reconstruct_masked` (preventing Monograph #11 MNAR target erasure), and supports
//! custom room/node topologies via a zero-dependency JSON parser.

use std::io::{BufRead, Read};

use std::collections::VecDeque;

use crate::error::CoreError;
use crate::people::PersonFinder;
use crate::provenance::SourceKind;
use crate::rti::{
    RtiNode, RtiReconstruction, RtiRoomGeometry, RtiSolver, canonical_rti_scatterers,
};

/// Below this fraction of links online, the mesh covers too little of the room to report on it
/// (Monograph #11, Table 6, Stage 4).
pub const MIN_ONLINE_LINK_FRACTION: f64 = 0.70;

/// One link RSSI measurement emitted by a TDMA RTI mesh node.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RtiLinkPacket {
    /// Monotonic gateway timestamp in milliseconds.
    pub ts_ms: u64,
    /// Transmitting node ID.
    pub tx_id: usize,
    /// Receiving node ID.
    pub rx_id: usize,
    /// Measured received signal strength in dBm (uncalibrated relative RSSI from ESP32 PHY).
    pub rssi_dbm: f32,
}

/// Custom room geometry and perimeter node coordinates parsed from JSON.
#[derive(Debug, Clone, PartialEq)]
pub struct RoomTopology {
    /// Room dimensions and interior drywall partition geometry.
    pub room: RtiRoomGeometry,
    /// Configured transceiver node positions.
    pub nodes: Vec<RtiNode>,
}

/// A step back of more than this is a gateway restart or a garbled line, not a late report.
const MAX_LATE_MS: u64 = 1_000;
/// A step forward of more than this is a long outage or a garbled line.
const MAX_SILENCE_MS: u64 = 60_000;
/// How close two packets must be to agree that the clock really moved.
const CLOCK_AGREEMENT_MS: u64 = 10_000;
/// Milliseconds beyond this (285,000 years) are garbage.
const MAX_CLOCK_MS: u64 = 1 << 53;
/// Largest room side and coordinate in a room file.
const MAX_ROOM_M: f32 = 50.0;
/// Most nodes in a room file. Work grows with the sixth power of the node count.
const MAX_NODES: usize = 32;
/// Longest accepted telemetry line. Real ones are under 100 bytes.
const MAX_LINE_BYTES: u64 = 4_096;

/// Turns the gateway's `millis()` into a timeline that never jumps back.
///
/// The gateway restarts from zero after a power cut, and a serial line can garble one number.
/// Either would leave the room frozen on old data. So one packet with a large step is ignored
/// until a second one agrees with it.
#[derive(Debug, Clone, Default)]
struct GatewayClock {
    offset_ms: u64,
    now_ms: Option<u64>,
    /// Raw time of a packet that jumped and waits for a second one.
    jumped_to: Option<u64>,
    resets: u64,
}

impl GatewayClock {
    fn place(&mut self, raw_ms: u64) -> Option<u64> {
        if raw_ms > MAX_CLOCK_MS {
            return None;
        }
        let Some(now) = self.now_ms else {
            self.now_ms = Some(raw_ms);
            return Some(raw_ms);
        };
        let mut ts = raw_ms + self.offset_ms;
        let back = ts + MAX_LATE_MS < now;
        if back || ts > now + MAX_SILENCE_MS {
            let Some(first) = self
                .jumped_to
                .filter(|j| j.abs_diff(raw_ms) <= CLOCK_AGREEMENT_MS)
            else {
                self.jumped_to = Some(raw_ms);
                return None;
            };
            if back {
                // The restart happened at the latest when the first of the two packets left.
                self.offset_ms = now.saturating_sub(first);
                ts = raw_ms + self.offset_ms;
                self.resets += 1;
            }
        }
        self.jumped_to = None;
        self.now_ms = Some(now.max(ts));
        Some(ts)
    }
}

/// Streaming baseline & masked tomographic reconstruction state for a live RTI mesh.
#[derive(Debug, Clone)]
pub struct RtiMeshTracker {
    /// Underlying exact Tikhonov-MAP RTI solver.
    pub solver: RtiSolver,
    /// Places the markers. Without it they come from the peaks of the image.
    finder: Option<PersonFinder>,
    /// Minimum calibration samples per link before live tracking activates.
    pub cal_samples_target: usize,
    /// Link staleness timeout in milliseconds (stale links become `None`, never `0.0`).
    pub stale_timeout_ms: u64,
    /// Trailing window averaged per link. Longer windows cut noise but blur a moving target.
    pub average_ms: u64,
    cal_buffers: Vec<Vec<f32>>,
    baseline_dbm: Vec<Option<f32>>,
    /// Single-report noise measured during calibration.
    noise_std_db: Vec<f32>,
    /// Error that averaging cannot be trusted to remove.
    noise_floor_db: Vec<f32>,
    /// Reports from the last `average_ms`, oldest first.
    recent: Vec<VecDeque<(u64, f32)>>,
    last_seen_ms: Vec<u64>,
    clock: GatewayClock,
    packets_applied: usize,
    pub(crate) unknown_link_packets: usize,
}

/// Summary receipt returned by streaming `ingest_rti_mesh_stream`.
#[derive(Debug, Clone)]
pub struct RtiStreamSummary {
    /// Provenance badge (`Live`, `Replay`, or `Synthetic`).
    pub source: SourceKind,
    /// Total valid link packets parsed.
    pub packets_parsed: usize,
    /// Malformed or out-of-range lines skipped cleanly.
    pub malformed_lines: usize,
    /// Packets referencing node pairs absent from the configured topology.
    pub unknown_link_packets: usize,
    /// Number of links whose quiet-room trimmed-median baseline converged.
    pub calibrated_links: usize,
    /// Total undirected links in the configured mesh.
    pub total_links: usize,
    /// Number of complete RTI frames reconstructed.
    pub frames_reconstructed: usize,
    /// Most recent reconstructed tomographic field (if calibration completed).
    pub last_reconstruction: Option<RtiReconstruction>,
}

impl RtiMeshTracker {
    /// Construct a new live RTI mesh tracker around `solver`.
    #[must_use]
    pub fn new(solver: RtiSolver, cal_samples_target: usize, stale_timeout_ms: u64) -> Self {
        let m = solver.links.len();
        Self {
            finder: solver.person_finder().ok(),
            solver,
            cal_samples_target: cal_samples_target.max(1),
            stale_timeout_ms: stale_timeout_ms.max(250),
            average_ms: 1_000,
            cal_buffers: vec![Vec::new(); m],
            baseline_dbm: vec![None; m],
            noise_std_db: vec![0.0; m],
            noise_floor_db: vec![RSSI_STEP_STD_DB; m],
            recent: vec![VecDeque::new(); m],
            last_seen_ms: vec![0; m],
            clock: GatewayClock::default(),
            packets_applied: 0,
            unknown_link_packets: 0,
        }
    }

    /// Push one parsed link RSSI packet into the online baseline / live state.
    ///
    /// Returns `Some(link_idx)` when matched to a configured link, or `None` if the node pair
    /// is not in the solver topology. A packet whose time jumps far away is also `None`, until a
    /// second packet confirms that the gateway restarted or was silent for long.
    pub fn push_packet(&mut self, mut pkt: RtiLinkPacket) -> Option<usize> {
        pkt.ts_ms = self.place(pkt.ts_ms)?;
        self.apply(pkt)
    }

    /// Times the gateway clock restarted.
    #[must_use]
    pub const fn clock_resets(&self) -> u64 {
        self.clock.resets
    }

    /// Put a gateway time on the tracker's timeline, or `None` if it cannot be trusted yet.
    pub(crate) fn place(&mut self, raw_ms: u64) -> Option<u64> {
        self.clock.place(raw_ms)
    }

    /// Apply a packet whose time came from [`Self::place`].
    pub(crate) fn apply(&mut self, pkt: RtiLinkPacket) -> Option<usize> {
        if !pkt.rssi_dbm.is_finite() || pkt.rssi_dbm < -120.0 || pkt.rssi_dbm > 20.0 {
            return None;
        }
        let li = self.solver.find_link_by_node_ids(pkt.tx_id, pkt.rx_id);
        let Some(li) = li else {
            self.unknown_link_packets += 1;
            return None;
        };

        // Ignore out-of-order delayed packets that would rewind link state
        if !self.recent[li].is_empty() && pkt.ts_ms < self.last_seen_ms[li] {
            return None;
        }

        self.packets_applied += 1;
        self.last_seen_ms[li] = pkt.ts_ms;
        let recent = &mut self.recent[li];
        recent.push_back((pkt.ts_ms, pkt.rssi_dbm));
        while recent
            .front()
            .is_some_and(|&(t, _)| t + self.average_ms < pkt.ts_ms)
        {
            recent.pop_front();
        }

        if self.baseline_dbm[li].is_none() {
            let buf = &mut self.cal_buffers[li];
            buf.push(pkt.rssi_dbm);
            if buf.len() >= self.cal_samples_target {
                self.baseline_dbm[li] = Some(trimmed_median(buf));
                self.noise_floor_db[li] = if buf.iter().all(|v| v.fract() == 0.0) {
                    RSSI_STEP_STD_DB
                } else {
                    MIN_NOISE_DB
                };
                self.noise_std_db[li] = sample_std(buf);
            }
        } else if let Some(base) = self.baseline_dbm[li] {
            // Very slow drift tracking strictly on calm unperturbed links (|delta| < 0.75 dB)
            let delta = base - pkt.rssi_dbm;
            if delta.abs() < 0.75 {
                self.baseline_dbm[li] = Some(base * 0.995 + pkt.rssi_dbm * 0.005);
            }
        }
        Some(li)
    }

    /// Number of links that have completed quiet-room baseline calibration.
    #[must_use]
    pub fn calibrated_links(&self) -> usize {
        self.baseline_dbm.iter().filter(|b| b.is_some()).count()
    }

    /// `true` once at least half of all mesh links have a valid baseline.
    #[must_use]
    pub fn is_calibrated(&self) -> bool {
        let min_req = (self.solver.links.len() / 2).max(4);
        self.calibrated_links() >= min_req
    }

    /// Reconstruct the current tomographic frame using exact masked dual GP inversion.
    ///
    /// Any link lacking a baseline or older than `stale_timeout_ms` than the newest report
    /// is passed as `None` (never zero-filled!), inflating posterior uncertainty instead of
    /// erasing targets. Each link is averaged over `average_ms`, and the noise measured during
    /// calibration sets the link weights and the detection threshold. The markers come from
    /// [`crate::people`], which tells several people apart better than peaks of the image do.
    pub fn reconstruct_now(
        &self,
        source: SourceKind,
    ) -> Result<Option<RtiReconstruction>, CoreError> {
        if !self.is_calibrated() {
            return Ok(None);
        }
        let m = self.solver.links.len();
        let mut observed: Vec<Option<f32>> = vec![None; m];
        // A few quiet samples can look noiseless by luck, so no link beats the typical one.
        let mut typical: Vec<f32> = (0..m)
            .filter(|&li| self.baseline_dbm[li].is_some())
            .map(|li| self.noise_std_db[li])
            .collect();
        typical.sort_by(f32::total_cmp);
        let typical = typical[typical.len() / 2];
        let mut noise = vec![0.0; m];
        let now_ms = self.clock.now_ms.unwrap_or(0);
        for (li, slot) in observed.iter_mut().enumerate().take(m) {
            let recent = &self.recent[li];
            let (Some(base), false) = (self.baseline_dbm[li], recent.is_empty()) else {
                continue;
            };
            let age = now_ms.saturating_sub(self.last_seen_ms[li]);
            if age > self.stale_timeout_ms {
                continue;
            }
            // Positive attenuation delta = received power dropped relative to empty-room baseline
            let n = recent.len() as f32;
            *slot = Some(base - recent.iter().map(|&(_, v)| v).sum::<f32>() / n);
            noise[li] =
                (self.noise_std_db[li].max(typical) / n.sqrt()).max(self.noise_floor_db[li]);
        }
        let mut recon = self
            .solver
            .reconstruct_with_noise(source, &observed, &noise)?;
        recon.log_ts_ms = self.clock.now_ms;
        if let Some(finder) = &self.finder {
            let people = finder.find(&observed, &noise)?;
            recon.hotspots = people.iter().map(|p| self.solver.marker(p)).collect();
        }
        Ok(Some(recon))
    }
}

/// Feed every packet of a telemetry stream to `push` until it returns `false`. Returns how many
/// lines were malformed.
///
/// A serial line can deliver any byte, so text that is not UTF-8 and lines without an end count
/// as malformed instead of ending the stream.
pub fn for_each_rti_packet(
    mut reader: impl BufRead,
    mut push: impl FnMut(RtiLinkPacket) -> Result<bool, CoreError>,
) -> Result<usize, CoreError> {
    let mut malformed = 0;
    let mut line = Vec::new();
    let mut too_long = false;
    loop {
        line.clear();
        let n = reader
            .by_ref()
            .take(MAX_LINE_BYTES)
            .read_until(b'\n', &mut line)
            .map_err(|e| CoreError::Render(format!("RTI stream I/O error: {e}")))?;
        if n == 0 {
            return Ok(malformed);
        }
        let cut = n as u64 == MAX_LINE_BYTES && !line.ends_with(b"\n");
        // Neither a cut line nor the rest of it is a report.
        if std::mem::replace(&mut too_long, cut) || cut {
            malformed += usize::from(!cut);
            continue;
        }
        match parse_rti_mesh_line(&String::from_utf8_lossy(&line)) {
            Ok(Some(pkt)) => {
                if !push(pkt)? {
                    return Ok(malformed);
                }
            }
            Ok(None) => {}
            Err(_) => malformed += 1,
        }
    }
}

/// Parse one streaming RTI mesh telemetry line (CSV or NDJSON).
///
/// Accepted formats:
/// - `ts_ms,tx_id,rx_id,rssi_dbm`
/// - `RTI,ts_ms,tx_id,rx_id,rssi_dbm`
/// - `{"ts_ms":1200,"tx":0,"rx":5,"rssi_dbm":-62.4}` (also accepts `"tx_id"`, `"rx_id"`, `"rssi"`)
///
/// Blank lines, `#` comments, and CSV header rows return `Ok(None)`.
pub fn parse_rti_mesh_line(line: &str) -> Result<Option<RtiLinkPacket>, CoreError> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return Ok(None);
    }
    if trimmed.starts_with('{') {
        return parse_rti_ndjson_line(trimmed).map(Some);
    }

    let parts: Vec<&str> = trimmed.split(',').map(str::trim).collect();
    if parts.first().is_some_and(|h| {
        h.eq_ignore_ascii_case("ts_ms")
            || h.eq_ignore_ascii_case("timestamp_ms")
            || h.eq_ignore_ascii_case("type")
    }) {
        return Ok(None);
    }

    let offset = if parts
        .first()
        .is_some_and(|p| p.eq_ignore_ascii_case("RTI") || p.eq_ignore_ascii_case("RTI_LINK"))
    {
        1
    } else {
        0
    };
    if parts.len() < offset + 4 {
        return Err(CoreError::Render(format!(
            "expected at least 4 CSV fields (ts_ms,tx_id,rx_id,rssi_dbm), got '{}'",
            trimmed
        )));
    }

    let ts_ms = parts[offset]
        .parse::<u64>()
        .map_err(|_| CoreError::Render(format!("invalid ts_ms '{}'", parts[offset])))?;
    let tx_id = parts[offset + 1]
        .parse::<usize>()
        .map_err(|_| CoreError::Render(format!("invalid tx_id '{}'", parts[offset + 1])))?;
    let rx_id = parts[offset + 2]
        .parse::<usize>()
        .map_err(|_| CoreError::Render(format!("invalid rx_id '{}'", parts[offset + 2])))?;
    let rssi_dbm = parts[offset + 3]
        .parse::<f32>()
        .map_err(|_| CoreError::Render(format!("invalid rssi_dbm '{}'", parts[offset + 3])))?;

    validate_packet(RtiLinkPacket {
        ts_ms,
        tx_id,
        rx_id,
        rssi_dbm,
    })
    .map(Some)
}

fn parse_rti_ndjson_line(line: &str) -> Result<RtiLinkPacket, CoreError> {
    let ts_ms = extract_json_f64(line, "ts_ms")
        .or_else(|| extract_json_f64(line, "timestamp_ms"))
        .ok_or_else(|| CoreError::Render("NDJSON RTI packet missing ts_ms".to_owned()))?;
    let tx_id = extract_json_f64(line, "tx_id")
        .or_else(|| extract_json_f64(line, "tx"))
        .ok_or_else(|| CoreError::Render("NDJSON RTI packet missing tx/tx_id".to_owned()))?;
    let rx_id = extract_json_f64(line, "rx_id")
        .or_else(|| extract_json_f64(line, "rx"))
        .ok_or_else(|| CoreError::Render("NDJSON RTI packet missing rx/rx_id".to_owned()))?;
    let rssi_dbm = extract_json_f64(line, "rssi_dbm")
        .or_else(|| extract_json_f64(line, "rssi"))
        .ok_or_else(|| CoreError::Render("NDJSON RTI packet missing rssi_dbm".to_owned()))?;

    if ts_ms < 0.0 || tx_id < 0.0 || rx_id < 0.0 {
        return Err(CoreError::Render(
            "NDJSON RTI packet has negative timestamp or node ID".to_owned(),
        ));
    }

    validate_packet(RtiLinkPacket {
        ts_ms: ts_ms.round() as u64,
        tx_id: tx_id.round() as usize,
        rx_id: rx_id.round() as usize,
        rssi_dbm: rssi_dbm as f32,
    })
}

fn validate_packet(pkt: RtiLinkPacket) -> Result<RtiLinkPacket, CoreError> {
    if !pkt.rssi_dbm.is_finite() || pkt.rssi_dbm < -120.0 || pkt.rssi_dbm > 20.0 {
        return Err(CoreError::Render(format!(
            "RTI RSSI {:.2} dBm outside physical bounds [-120, +20] dBm",
            pkt.rssi_dbm
        )));
    }
    if pkt.tx_id == pkt.rx_id {
        return Err(CoreError::Render(format!(
            "RTI packet self-loop tx_id == rx_id == {}",
            pkt.tx_id
        )));
    }
    Ok(pkt)
}

/// Zero-dependency parser for a custom user room & perimeter node topology JSON file.
///
/// Example schema:
/// ```json
/// {
///   "width_m": 6.0, "depth_m": 5.0, "height_m": 2.8,
///   "partition_y_m": 0.15, "partition_x_min": -3.0, "partition_x_max": 2.05,
///   "partition_loss_db": 3.2, "sensor_z_m": 1.15,
///   "nodes": [
///     {"id": 0, "x_m": -2.85, "y_m": -2.35, "z_m": 1.15},
///     {"id": 1, "x_m": 2.85, "y_m": -2.35, "z_m": 1.15}
///   ]
/// }
/// ```
pub fn parse_room_topology_json(text: &str) -> Result<RoomTopology, CoreError> {
    let def = RtiRoomGeometry::default();
    let width_m = extract_json_f64(text, "width_m").unwrap_or(f64::from(def.width_m)) as f32;
    let depth_m = extract_json_f64(text, "depth_m").unwrap_or(f64::from(def.depth_m)) as f32;
    let height_m = extract_json_f64(text, "height_m").unwrap_or(f64::from(def.height_m)) as f32;
    let partition_y_m =
        extract_json_f64(text, "partition_y_m").unwrap_or(f64::from(def.partition_y_m)) as f32;
    let px_min = extract_json_f64(text, "partition_x_min")
        .unwrap_or(f64::from(def.partition_x_span.0)) as f32;
    let px_max = extract_json_f64(text, "partition_x_max")
        .unwrap_or(f64::from(def.partition_x_span.1)) as f32;
    let partition_loss_db = extract_json_f64(text, "partition_loss_db")
        .unwrap_or(f64::from(def.partition_loss_db)) as f32;
    let sensor_z_m =
        extract_json_f64(text, "sensor_z_m").unwrap_or(f64::from(def.sensor_z_m)) as f32;

    if !width_m.is_finite()
        || !depth_m.is_finite()
        || !height_m.is_finite()
        || !partition_y_m.is_finite()
        || !px_min.is_finite()
        || !px_max.is_finite()
        || !partition_loss_db.is_finite()
        || !sensor_z_m.is_finite()
        || width_m < 1.5
        || depth_m < 1.5
        || height_m < 1.5
    {
        return Err(CoreError::Render(
            "room dimensions must be finite and at least 1.5 m per axis".to_owned(),
        ));
    }

    let far = |v: f32| v.abs() > MAX_ROOM_M;
    if [
        width_m,
        depth_m,
        height_m,
        partition_y_m,
        px_min,
        px_max,
        sensor_z_m,
    ]
    .into_iter()
    .any(far)
    {
        return Err(CoreError::Render(format!(
            "room sizes and positions must stay within {MAX_ROOM_M} m"
        )));
    }

    let room = RtiRoomGeometry {
        width_m,
        depth_m,
        height_m,
        partition_y_m,
        partition_x_span: (px_min.min(px_max), px_min.max(px_max)),
        partition_loss_db,
        sensor_z_m,
    };

    // Locate `"nodes"` array slice and extract each `{ ... }` node object
    let Some(nodes_key_pos) = text.find("\"nodes\"") else {
        return Err(CoreError::Render(
            "room topology JSON missing \"nodes\" array".to_owned(),
        ));
    };
    let rest = &text[nodes_key_pos..];
    let Some(arr_start) = rest.find('[') else {
        return Err(CoreError::Render(
            "room topology JSON \"nodes\" is not an array".to_owned(),
        ));
    };
    let arr_slice = &rest[arr_start + 1..];
    let Some(arr_end) = arr_slice.find(']') else {
        return Err(CoreError::Render(
            "room topology JSON unterminated \"nodes\" array".to_owned(),
        ));
    };
    let body = &arr_slice[..arr_end];

    let mut nodes = Vec::new();
    let mut cursor = 0usize;
    while let Some(obj_s) = body[cursor..].find('{') {
        let start = cursor + obj_s;
        let Some(obj_e) = body[start..].find('}') else {
            return Err(CoreError::Render(
                "room topology JSON unterminated node object".to_owned(),
            ));
        };
        let obj = &body[start..=start + obj_e];
        let id = extract_json_f64(obj, "id")
            .ok_or_else(|| CoreError::Render("node object missing \"id\"".to_owned()))?;
        let x_m = extract_json_f64(obj, "x_m")
            .ok_or_else(|| CoreError::Render("node object missing \"x_m\"".to_owned()))?;
        let y_m = extract_json_f64(obj, "y_m")
            .ok_or_else(|| CoreError::Render("node object missing \"y_m\"".to_owned()))?;
        let z_m = extract_json_f64(obj, "z_m").unwrap_or(f64::from(sensor_z_m));

        // Not-a-number fails this comparison too.
        if ![x_m, y_m, z_m]
            .iter()
            .all(|v| v.abs() <= f64::from(MAX_ROOM_M))
        {
            return Err(CoreError::Render(format!(
                "node positions must stay within {MAX_ROOM_M} m"
            )));
        }
        if nodes.len() == MAX_NODES {
            return Err(CoreError::Render(format!(
                "a room can have at most {MAX_NODES} nodes"
            )));
        }
        nodes.push(RtiNode {
            id: id.max(0.0).round() as usize,
            x_m: x_m as f32,
            y_m: y_m as f32,
            z_m: z_m as f32,
        });
        cursor = start + obj_e + 1;
    }

    if nodes.len() < 4 {
        return Err(CoreError::Render(format!(
            "room topology requires >= 4 nodes, parsed {}",
            nodes.len()
        )));
    }

    Ok(RoomTopology { room, nodes })
}

/// Stream and reconstruct live/replayed RTI mesh telemetry from any `BufRead` source.
pub fn ingest_rti_mesh_stream<R: BufRead>(
    reader: R,
    solver: RtiSolver,
    source: SourceKind,
    max_packets: Option<usize>,
    cal_samples_per_link: usize,
    stale_timeout_ms: u64,
) -> Result<RtiStreamSummary, CoreError> {
    let total_links = solver.links.len();
    let mut tracker = RtiMeshTracker::new(solver, cal_samples_per_link, stale_timeout_ms);
    let mut packets_parsed = 0usize;
    let mut frames_reconstructed = 0usize;
    let mut last_reconstruction = None;
    let mut since_last_frame = 0usize;

    let malformed_lines = for_each_rti_packet(reader, |pkt| {
        packets_parsed += 1;
        if tracker.push_packet(pkt).is_some() {
            since_last_frame += 1;
            if tracker.is_calibrated() && since_last_frame >= total_links.max(1) {
                if let Some(recon) = tracker.reconstruct_now(source)? {
                    frames_reconstructed += 1;
                    last_reconstruction = Some(recon);
                }
                since_last_frame = 0;
            }
        }
        Ok(max_packets.is_none_or(|limit| packets_parsed < limit))
    })?;

    // Final flush frame if packets arrived since the last full epoch reconstruction
    if tracker.is_calibrated()
        && (since_last_frame > 0 || last_reconstruction.is_none())
        && let Some(recon) = tracker.reconstruct_now(source)?
    {
        frames_reconstructed += 1;
        last_reconstruction = Some(recon);
    }

    Ok(RtiStreamSummary {
        source,
        packets_parsed,
        malformed_lines,
        unknown_link_packets: tracker.unknown_link_packets,
        calibrated_links: tracker.calibrated_links(),
        total_links,
        frames_reconstructed,
        last_reconstruction,
    })
}

/// Generate a deterministic synthetic 12-node ESP32 TDMA mesh stream for offline verification.
///
/// Emits:
/// - 5 quiet-room baseline TDMA epochs (`ts = 1000..1800 ms`) across all 66 links (CSV + NDJSON mix)
/// - 4 occupied through-wall TDMA epochs (`ts = 2000..2600 ms`, plus final epoch at `ts = 6000 ms`
///   where `drop_fraction` of links stop transmitting so staleness masking is exercised live!).
pub fn generate_mock_rti_mesh_lines(drop_fraction: f32) -> Result<Vec<String>, CoreError> {
    let solver = RtiSolver::build_default(RtiRoomGeometry::default())?;
    let mut lines = Vec::new();
    lines.push("# SeeFi deterministic 12-node ESP32 TDMA RTI mesh fixture".to_owned());
    lines.push("ts_ms,tx_id,rx_id,rssi_dbm".to_owned());

    // Realistic static link baselines (-52 to -74 dBm, extra -3.2 dB on wall-crossing links)
    let base_rssi: Vec<f32> = solver
        .links
        .iter()
        .map(|l| {
            let fs = -44.0 - 20.0 * l.length_m.max(0.5).log10();
            if l.crosses_wall {
                fs - solver.room.partition_loss_db
            } else {
                fs
            }
        })
        .collect();

    // 1. Quiet-room baseline calibration phase (5 epochs, t = 1000..1800 ms)
    for epoch in 0..5usize {
        let ts = 1000 + (epoch as u64) * 200;
        let noise = solver.simulate_link_deltas(&[], 0.14, 0xA000 + epoch as u64);
        for (li, link) in solver.links.iter().enumerate() {
            let rssi = base_rssi[li] - noise[li];
            let a = solver.nodes[link.a].id;
            let b = solver.nodes[link.b].id;
            if epoch == 4 && li % 2 == 0 {
                // Mix NDJSON format to verify dual-format parsing
                lines.push(format!(
                    "{{\"ts_ms\":{ts},\"tx\":{a},\"rx\":{b},\"rssi_dbm\":{rssi:.2}}}"
                ));
            } else {
                lines.push(format!("{ts},{a},{b},{rssi:.2}"));
            }
        }
    }

    // 2. Live occupied through-wall phase (canonical dual targets at t = 0.0 s)
    //    Jump to ts = 5600 ms on the final epoch and drop deterministic subset of links so
    //    earlier packets age out past stale_timeout_ms = 2500 ms -> triggers exact A_OO masking!
    //    The drawn fixture costs a link only about 2 dB. People in published recordings cost
    //    around 5 dB or more on meshes of this size (docs/field-evidence.md, section 7).
    let mut targets = canonical_rti_scatterers(0.0);
    for t in &mut targets {
        t.attenuation_db_per_m *= 2.5;
    }
    let deltas = solver.simulate_link_deltas(&targets, 0.14, 0x5EEF_1010);
    let drop_stride = if drop_fraction > 0.01 {
        ((1.0 / drop_fraction.clamp(0.05, 0.5)).round() as usize).max(2)
    } else {
        usize::MAX
    };

    for (step, &ts) in [2200_u64, 5600_u64].iter().enumerate() {
        for (li, link) in solver.links.iter().enumerate() {
            if step == 1 && drop_stride < usize::MAX && li % drop_stride == 0 {
                // Simulate link dropout / node packet loss during live through-wall epoch
                continue;
            }
            let rssi = base_rssi[li] - deltas[li];
            let a = solver.nodes[link.a].id;
            let b = solver.nodes[link.b].id;
            lines.push(format!("{ts},{a},{b},{rssi:.2}"));
        }
    }

    Ok(lines)
}

/// Standard deviation of rounding to whole dB, as ESP32 radios report: `1 / sqrt(12)`.
const RSSI_STEP_STD_DB: f32 = 0.288_675_13;
/// Noise floor for reports with finer resolution.
const MIN_NOISE_DB: f32 = 0.05;

fn sample_std(values: &[f32]) -> f32 {
    if values.len() < 2 {
        return 0.0;
    }
    let n = values.len() as f32;
    let mean = values.iter().sum::<f32>() / n;
    (values.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / (n - 1.0)).sqrt()
}

fn trimmed_median(values: &[f32]) -> f32 {
    if values.is_empty() {
        return -70.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f32::total_cmp);
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        sorted[mid]
    } else {
        0.5 * (sorted[mid - 1] + sorted[mid])
    }
}

fn extract_json_f64(text: &str, key: &str) -> Option<f64> {
    let needle = format!("\"{key}\"");
    let pos = text.find(&needle)?;
    let rest = &text[pos + needle.len()..];
    let colon = rest.find(':')?;
    let val_str = rest[colon + 1..].trim_start();
    let end = val_str
        .find(|c: char| !matches!(c, '0'..='9' | '-' | '+' | '.' | 'e' | 'E'))
        .unwrap_or(val_str.len());
    let parsed = val_str[..end].parse::<f64>().ok()?;
    parsed.is_finite().then_some(parsed)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn parses_csv_ndjson_and_custom_room_topology_json() {
        let p1 = parse_rti_mesh_line("1250, 0, 7, -61.4").unwrap().unwrap();
        assert_eq!(p1.ts_ms, 1250);
        assert_eq!(p1.tx_id, 0);
        assert_eq!(p1.rx_id, 7);
        assert!((p1.rssi_dbm - (-61.4)).abs() < 1e-4);

        let p2 = parse_rti_mesh_line("{\"ts_ms\":1300,\"tx\":2,\"rx\":9,\"rssi_dbm\":-58.25}")
            .unwrap()
            .unwrap();
        assert_eq!(p2.tx_id, 2);
        assert_eq!(p2.rx_id, 9);
        assert!((p2.rssi_dbm - (-58.25)).abs() < 1e-4);

        assert!(
            parse_rti_mesh_line("ts_ms,tx_id,rx_id,rssi_dbm")
                .unwrap()
                .is_none()
        );
        assert!(parse_rti_mesh_line("1000,1,1,-50.0").is_err());

        let json = r#"{
          "width_m": 5.5, "depth_m": 4.5, "height_m": 2.6,
          "partition_y_m": 0.0, "partition_x_min": -2.75, "partition_x_max": 1.8,
          "partition_loss_db": 3.5, "sensor_z_m": 1.2,
          "nodes": [
            {"id": 0, "x_m": -2.6, "y_m": -2.1, "z_m": 1.2},
            {"id": 1, "x_m": 2.6, "y_m": -2.1, "z_m": 1.2},
            {"id": 2, "x_m": 2.6, "y_m": 2.1, "z_m": 1.2},
            {"id": 3, "x_m": -2.6, "y_m": 2.1, "z_m": 1.2}
          ]
        }"#;
        let topo = parse_room_topology_json(json).unwrap();
        assert!((topo.room.width_m - 5.5).abs() < 1e-4);
        assert_eq!(topo.nodes.len(), 4);
        for (good, bad) in [
            ("\"width_m\": 5.5", "\"width_m\": 1e9"),
            ("\"partition_x_max\": 1.8", "\"partition_x_max\": 1e9"),
            ("\"x_m\": -2.6", "\"x_m\": 1e30"),
        ] {
            assert!(json.contains(good));
            assert!(parse_room_topology_json(&json.replace(good, bad)).is_err());
        }
        let many = "{\"id\": 9, \"x_m\": 1, \"y_m\": 1}, ".repeat(40);
        let crowded = json.replace("\"nodes\": [", &format!("\"nodes\": [{many}"));
        assert!(parse_room_topology_json(&crowded).is_err());
    }

    /// A calibrated tracker, and a function that sends one round of every link at `ts_ms`.
    fn running_mesh() -> (RtiMeshTracker, impl Fn(&mut RtiMeshTracker, u64)) {
        let solver = RtiSolver::build_default(RtiRoomGeometry::default()).unwrap();
        let ids: Vec<(usize, usize)> = solver
            .links
            .iter()
            .map(|l| (solver.nodes[l.a].id, solver.nodes[l.b].id))
            .collect();
        let round = move |t: &mut RtiMeshTracker, ts_ms: u64| {
            for &(tx_id, rx_id) in &ids {
                t.push_packet(RtiLinkPacket {
                    ts_ms,
                    tx_id,
                    rx_id,
                    rssi_dbm: -60.0,
                });
            }
        };
        let mut tracker = RtiMeshTracker::new(solver, 5, 2_500);
        for i in 0..10 {
            round(&mut tracker, 500_000 + i * 200);
        }
        (tracker, round)
    }

    fn online(t: &RtiMeshTracker) -> usize {
        t.reconstruct_now(SourceKind::Live)
            .unwrap()
            .unwrap()
            .online_links
    }

    #[test]
    fn a_gateway_restart_does_not_freeze_the_room() {
        let (mut t, round) = running_mesh();
        let before = t.packets_applied;
        for i in 0..5 {
            round(&mut t, 40 + i * 200);
        }
        assert_eq!(t.clock_resets(), 1);
        // Only the first packet after the restart is spent on noticing it.
        assert_eq!(t.packets_applied - before, 5 * 66 - 1);
        assert_eq!(online(&t), 66);
    }

    #[test]
    fn one_garbled_time_does_not_blind_the_mesh() {
        for garbled in [0, 900_000_000, MAX_CLOCK_MS, u64::MAX] {
            let (mut t, round) = running_mesh();
            t.push_packet(RtiLinkPacket {
                ts_ms: garbled,
                tx_id: 0,
                rx_id: 1,
                rssi_dbm: -60.0,
            });
            assert_eq!(online(&t), 66, "time {garbled}");
            round(&mut t, 502_000);
            assert_eq!((online(&t), t.clock_resets()), (66, 0), "time {garbled}");
        }
    }

    #[test]
    fn a_long_outage_is_accepted_and_marks_silent_links_stale() {
        let (mut t, _) = running_mesh();
        for ts_ms in [900_000, 900_020] {
            t.push_packet(RtiLinkPacket {
                ts_ms,
                tx_id: 0,
                rx_id: 1,
                rssi_dbm: -60.0,
            });
        }
        assert_eq!((online(&t), t.clock_resets()), (1, 0));
    }

    #[test]
    fn stray_bytes_and_endless_lines_do_not_end_the_stream() {
        let mut bytes = b"1,0,1,-60\n\xff\xfe,2,3\n".to_vec();
        bytes.extend(vec![b'7'; 3 * MAX_LINE_BYTES as usize]);
        bytes.extend(b",5,0,1,-61\n2,0,1,-62\n3,0,1,-63");
        let mut seen = Vec::new();
        let malformed = for_each_rti_packet(Cursor::new(bytes), |p| {
            seen.push(p.ts_ms);
            Ok(true)
        })
        .unwrap();
        assert_eq!((seen, malformed), (vec![1, 2, 3], 2));
    }

    #[test]
    fn masked_live_rti_stream_recovers_through_wall_targets_under_25_percent_link_dropout() {
        let lines = generate_mock_rti_mesh_lines(0.25).unwrap();
        let payload = lines.join("\n");
        let solver = RtiSolver::build_default(RtiRoomGeometry::default()).unwrap();
        let summary = ingest_rti_mesh_stream(
            Cursor::new(payload),
            solver.clone(),
            SourceKind::Live,
            None,
            5,
            2500,
        )
        .unwrap();

        assert_eq!(summary.malformed_lines, 0);
        assert_eq!(summary.calibrated_links, 66);
        let recon = summary
            .last_reconstruction
            .expect("expected final RTI frame");
        assert_eq!(recon.log_ts_ms, Some(5600));
        assert!(
            recon.online_links < 55 && recon.online_links >= 44,
            "expected ~25% dropped links, got online={}",
            recon.online_links
        );
        assert!(
            recon.hotspots.len() >= 2,
            "expected both targets recovered despite 25% link drop, got {}",
            recon.hotspots.len()
        );

        let targets = canonical_rti_scatterers(0.0);
        for t in &targets {
            let err = recon
                .hotspots
                .iter()
                .map(|h| (h.x_m - t.x_m).hypot(h.y_m - t.y_m))
                .fold(f32::INFINITY, f32::min);
            assert!(
                err < 0.45,
                "masked RTI error {err:.3} m too large under 25% link dropout"
            );
        }

        // Verify masked posterior std strictly inflated relative to full 66-link baseline!
        let full_recon = solver
            .reconstruct(SourceKind::Synthetic, &vec![0.0_f32; 66])
            .unwrap();
        let mean_std_masked: f32 =
            recon.posterior_std.iter().sum::<f32>() / (recon.posterior_std.len() as f32);
        let mean_std_full: f32 =
            full_recon.posterior_std.iter().sum::<f32>() / (full_recon.posterior_std.len() as f32);
        assert!(
            mean_std_masked > mean_std_full,
            "dropped links must inflate posterior uncertainty (masked={mean_std_masked:.4} vs full={mean_std_full:.4})"
        );
    }
}
