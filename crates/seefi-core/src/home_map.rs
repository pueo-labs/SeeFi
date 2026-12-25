//! Everyday home floorplan model, named zones, activity-log extractor, and 2D studio renderer.
//!
//! Turns raw Radio Tomographic Imaging (RTI) fields and node layouts into a picture a person at
//! home can read immediately — with optional transparent RGBA compositing over a user's own
//! uploaded building diagram.
//!
//! Epistemic & privacy invariants:
//! - Every moving marker is described physically (attenuation depth in dB, speed in m/s,
//!   uncalibrated uncertainty ring). It never claims species, identity, or human silhouettes.
//! - Outside-ring areas (such as a front porch) are drawn as hatched blind spots.
//! - Quiet periods never claim the home is empty.

use std::fmt::Write as _;

use crate::error::CoreError;
use crate::json::Json;
use crate::layout::{CLEAR, LayoutPlan, PARTIAL};
use crate::palette::{PaletteKind, PaletteLut, Rgb8, tokens};
use crate::provenance::SourceKind;
use crate::render::FrameBuffer;
use crate::rti::{RtiNode, RtiReconstruction, RtiRoomGeometry};

/// Hard safety limits matching `rti_ingest.rs` so untrusted floorplan files cannot stall or OOM.
pub const MAX_FLOORPLAN_SIDE_M: f32 = 50.0;
/// Maximum number of perimeter nodes in a floorplan.
pub const MAX_FLOORPLAN_NODES: usize = 32;
/// Maximum number of named zones in a floorplan.
pub const MAX_FLOORPLAN_ZONES: usize = 32;
/// Maximum number of wall segments in a floorplan.
pub const MAX_FLOORPLAN_WALLS: usize = 64;
/// Maximum allowed render dimension (width or height) in pixels.
pub const MAX_HOME_RENDER_DIM: u32 = 4_096;

/// A named rectangular zone inside (or outside) the sensor ring.
#[derive(Debug, Clone, PartialEq)]
pub struct HomeZone {
    /// Human-readable zone name (e.g., `"Front Window"`, `"Kitchen"`).
    pub name: String,
    /// Minimum X coordinate in meters (room-centered frame).
    pub x_min: f32,
    /// Minimum Y coordinate in meters.
    pub y_min: f32,
    /// Maximum X coordinate in meters.
    pub x_max: f32,
    /// Maximum Y coordinate in meters.
    pub y_max: f32,
    /// `true` for areas outside the sensor ring where radio tomography is blind.
    pub outside_ring: bool,
}

impl HomeZone {
    /// Return whether `(x_m, y_m)` falls inside this zone's bounding rectangle.
    #[must_use]
    pub fn contains(&self, x_m: f32, y_m: f32) -> bool {
        x_m >= self.x_min && x_m <= self.x_max && y_m >= self.y_min && y_m <= self.y_max
    }

    /// Return the geometric center `(cx, cy)` in meters.
    #[must_use]
    pub fn center(&self) -> (f32, f32) {
        (
            0.5 * (self.x_min + self.x_max),
            0.5 * (self.y_min + self.y_max),
        )
    }
}

/// An interior or exterior wall segment drawn on the floorplan.
#[derive(Debug, Clone, PartialEq)]
pub struct HomeWall {
    /// Start X in meters.
    pub x1: f32,
    /// Start Y in meters.
    pub y1: f32,
    /// End X in meters.
    pub x2: f32,
    /// End Y in meters.
    pub y2: f32,
    /// Optional short label (e.g., `"Drywall"`, `"Front Wall"`).
    pub label: String,
}

/// Complete floorplan topology extending `room.json` with optional walls and named zones.
#[derive(Debug, Clone, PartialEq)]
pub struct HomeFloorplan {
    /// Floorplan title.
    pub name: String,
    /// Underlying RTI room dimensions and optional partition wall.
    pub room: RtiRoomGeometry,
    /// Sensor node locations (IDs + meter coordinates).
    pub nodes: Vec<RtiNode>,
    /// Interior walls and doorways drawn for orientation.
    pub walls: Vec<HomeWall>,
    /// Named zones used by the map labels and activity-log extractor.
    pub zones: Vec<HomeZone>,
}

/// Built-in starter floorplans so homeowners can explore before uploading their own diagram.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomePreset {
    /// Single-story 8 × 6 m home with Porch blind spot, Front Window, Living Room, Hallway, Kitchen, Bedroom.
    RanchHome,
    /// Compact 6 × 5 m apartment with Living Area, Kitchenette, Entry, and Bedroom.
    Apartment,
    /// Default 6 × 5 m two-room test lab matching `RtiRoomGeometry::default()`.
    LabRoom,
}

impl HomePreset {
    /// Parse a CLI or browser preset identifier.
    #[must_use]
    pub fn from_id(s: &str) -> Option<Self> {
        match s {
            "ranch-home" | "ranch" | "home" => Some(Self::RanchHome),
            "apartment" | "apt" => Some(Self::Apartment),
            "lab-room" | "lab" => Some(Self::LabRoom),
            _ => None,
        }
    }

    /// Stable identifier string.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::RanchHome => "ranch-home",
            Self::Apartment => "apartment",
            Self::LabRoom => "lab-room",
        }
    }

    /// Build the starter [`HomeFloorplan`] with evenly placed perimeter nodes.
    #[must_use]
    pub fn floorplan(self) -> HomeFloorplan {
        match self {
            Self::RanchHome => {
                let room = RtiRoomGeometry {
                    width_m: 8.0,
                    depth_m: 6.0,
                    height_m: 2.8,
                    partition_y_m: 0.2,
                    partition_x_span: (-4.0, 0.8),
                    partition_loss_db: 3.2,
                    sensor_z_m: 1.15,
                };
                // 12 perimeter nodes placed along the exterior walls of the 8 x 6 m house.
                let pts = [
                    (-3.9, -2.9),
                    (-1.3, -2.9),
                    (1.3, -2.9),
                    (3.9, -2.9),
                    (3.9, -0.9),
                    (3.9, 1.0),
                    (3.9, 2.9),
                    (1.3, 2.9),
                    (-1.3, 2.9),
                    (-3.9, 2.9),
                    (-3.9, 1.0),
                    (-3.9, -0.9),
                ];
                let nodes = pts
                    .iter()
                    .enumerate()
                    .map(|(id, &(x_m, y_m))| RtiNode {
                        id,
                        x_m,
                        y_m,
                        z_m: 1.15,
                    })
                    .collect();
                let walls = vec![
                    HomeWall {
                        x1: -4.0,
                        y1: 0.2,
                        x2: -0.9,
                        y2: 0.2,
                        label: "Drywall".to_owned(),
                    },
                    HomeWall {
                        x1: 0.3,
                        y1: 0.2,
                        x2: 1.6,
                        y2: 0.2,
                        label: "Doorway".to_owned(),
                    },
                    HomeWall {
                        x1: 1.6,
                        y1: -3.0,
                        x2: 1.6,
                        y2: -0.6,
                        label: "Half wall".to_owned(),
                    },
                    HomeWall {
                        x1: -1.1,
                        y1: 0.2,
                        x2: -1.1,
                        y2: 3.0,
                        label: "Bedroom wall".to_owned(),
                    },
                ];
                let zones = vec![
                    HomeZone {
                        name: "Porch (outside ring)".to_owned(),
                        x_min: -1.8,
                        y_min: 3.0,
                        x_max: 2.0,
                        y_max: 4.1,
                        outside_ring: true,
                    },
                    HomeZone {
                        name: "Front Window".to_owned(),
                        x_min: -1.0,
                        y_min: 1.5,
                        x_max: 1.9,
                        y_max: 3.0,
                        outside_ring: false,
                    },
                    HomeZone {
                        name: "Bedroom".to_owned(),
                        x_min: -4.0,
                        y_min: 0.2,
                        x_max: -1.1,
                        y_max: 3.0,
                        outside_ring: false,
                    },
                    HomeZone {
                        name: "Kitchen".to_owned(),
                        x_min: 1.6,
                        y_min: -3.0,
                        x_max: 4.0,
                        y_max: 0.2,
                        outside_ring: false,
                    },
                    HomeZone {
                        name: "Hallway".to_owned(),
                        x_min: -1.0,
                        y_min: -0.6,
                        x_max: 1.6,
                        y_max: 1.5,
                        outside_ring: false,
                    },
                    HomeZone {
                        name: "Living Room".to_owned(),
                        x_min: -4.0,
                        y_min: -3.0,
                        x_max: -0.9,
                        y_max: 0.2,
                        outside_ring: false,
                    },
                    HomeZone {
                        name: "Dining".to_owned(),
                        x_min: 1.9,
                        y_min: 0.2,
                        x_max: 4.0,
                        y_max: 3.0,
                        outside_ring: false,
                    },
                ];
                HomeFloorplan {
                    name: "Ranch Home (8 x 6 m)".to_owned(),
                    room,
                    nodes,
                    walls,
                    zones,
                }
            }
            Self::Apartment => {
                let room = RtiRoomGeometry {
                    width_m: 6.0,
                    depth_m: 5.0,
                    height_m: 2.6,
                    partition_y_m: 0.3,
                    partition_x_span: (-3.0, 1.4),
                    partition_loss_db: 2.8,
                    sensor_z_m: 1.15,
                };
                let pts = [
                    (-2.9, -2.4),
                    (-0.9, -2.4),
                    (1.0, -2.4),
                    (2.9, -2.4),
                    (2.9, -0.8),
                    (2.9, 0.8),
                    (2.9, 2.4),
                    (1.0, 2.4),
                    (-0.9, 2.4),
                    (-2.9, 2.4),
                    (-2.9, 0.8),
                    (-2.9, -0.8),
                ];
                let nodes = pts
                    .iter()
                    .enumerate()
                    .map(|(id, &(x_m, y_m))| RtiNode {
                        id,
                        x_m,
                        y_m,
                        z_m: 1.15,
                    })
                    .collect();
                HomeFloorplan {
                    name: "Apartment (6 x 5 m)".to_owned(),
                    room,
                    nodes,
                    walls: vec![HomeWall {
                        x1: -3.0,
                        y1: 0.3,
                        x2: 1.2,
                        y2: 0.3,
                        label: "Wall".to_owned(),
                    }],
                    zones: vec![
                        HomeZone {
                            name: "Living Area".to_owned(),
                            x_min: -3.0,
                            y_min: -2.5,
                            x_max: 1.0,
                            y_max: 0.3,
                            outside_ring: false,
                        },
                        HomeZone {
                            name: "Kitchenette".to_owned(),
                            x_min: 1.0,
                            y_min: -2.5,
                            x_max: 3.0,
                            y_max: 0.3,
                            outside_ring: false,
                        },
                        HomeZone {
                            name: "Bedroom".to_owned(),
                            x_min: -3.0,
                            y_min: 0.3,
                            x_max: 1.2,
                            y_max: 2.5,
                            outside_ring: false,
                        },
                        HomeZone {
                            name: "Entry".to_owned(),
                            x_min: 1.2,
                            y_min: 0.3,
                            x_max: 3.0,
                            y_max: 2.5,
                            outside_ring: false,
                        },
                        HomeZone {
                            name: "Stairwell (outside ring)".to_owned(),
                            x_min: 1.2,
                            y_min: 2.5,
                            x_max: 3.0,
                            y_max: 3.4,
                            outside_ring: true,
                        },
                    ],
                }
            }
            Self::LabRoom => {
                let room = RtiRoomGeometry::default();
                let nodes = crate::rti::RtiSolver::build_default(room)
                    .map(|s| s.nodes)
                    .unwrap_or_default();
                HomeFloorplan {
                    name: "Lab Room (6 x 5 m)".to_owned(),
                    room,
                    nodes,
                    walls: vec![HomeWall {
                        x1: room.partition_x_span.0,
                        y1: room.partition_y_m,
                        x2: room.partition_x_span.1,
                        y2: room.partition_y_m,
                        label: "Drywall".to_owned(),
                    }],
                    zones: vec![
                        HomeZone {
                            name: "Front Zone".to_owned(),
                            x_min: -3.0,
                            y_min: -2.5,
                            x_max: 3.0,
                            y_max: room.partition_y_m,
                            outside_ring: false,
                        },
                        HomeZone {
                            name: "Behind Wall".to_owned(),
                            x_min: -3.0,
                            y_min: room.partition_y_m,
                            x_max: 3.0,
                            y_max: 2.5,
                            outside_ring: false,
                        },
                    ],
                }
            }
        }
    }
}

impl HomeFloorplan {
    /// Return the name of the first zone containing `(x_m, y_m)`, preferring interior zones.
    #[must_use]
    pub fn zone_name_at(&self, x_m: f32, y_m: f32) -> String {
        self.zones
            .iter()
            .filter(|z| !z.outside_ring)
            .find(|z| z.contains(x_m, y_m))
            .or_else(|| self.zones.iter().find(|z| z.contains(x_m, y_m)))
            .map_or_else(|| "Open Floor".to_owned(), |z| z.name.clone())
    }
}

/// Parse a `room.json` or extended `HomeFloorplan` JSON file (strictly bounded).
pub fn parse_home_floorplan_json(text: &str) -> Result<HomeFloorplan, CoreError> {
    let j = Json::parse(text)?;
    let def = RtiRoomGeometry::default();
    let num_or = |k: &str, d: f32| j.get(k).and_then(Json::num).map_or(d, |v| v as f32);
    let width_m = num_or("width_m", def.width_m);
    let depth_m = num_or("depth_m", def.depth_m);
    let height_m = num_or("height_m", def.height_m);
    let partition_y_m = num_or("partition_y_m", def.partition_y_m);
    let px_min = num_or("partition_x_min", def.partition_x_span.0);
    let px_max = num_or("partition_x_max", def.partition_x_span.1);
    let partition_loss_db = num_or("partition_loss_db", def.partition_loss_db);
    let sensor_z_m = num_or("sensor_z_m", def.sensor_z_m);

    if [
        width_m,
        depth_m,
        height_m,
        partition_y_m,
        px_min,
        px_max,
        partition_loss_db,
        sensor_z_m,
    ]
    .iter()
    .any(|v| !v.is_finite() || v.abs() > MAX_FLOORPLAN_SIDE_M)
        || width_m < 1.5
        || depth_m < 1.5
        || height_m < 1.5
    {
        return Err(CoreError::Format(format!(
            "floorplan dimensions must be finite, >= 1.5 m, and <= {MAX_FLOORPLAN_SIDE_M} m"
        )));
    }

    let nodes_arr = j
        .get("nodes")
        .and_then(Json::arr)
        .ok_or_else(|| CoreError::Format("floorplan JSON missing \"nodes\" array".to_owned()))?;
    if nodes_arr.len() < 4 || nodes_arr.len() > MAX_FLOORPLAN_NODES {
        return Err(CoreError::Format(format!(
            "floorplan requires 4..={MAX_FLOORPLAN_NODES} nodes (got {})",
            nodes_arr.len()
        )));
    }
    let mut nodes = Vec::with_capacity(nodes_arr.len());
    for item in nodes_arr {
        let id = item
            .get("id")
            .and_then(Json::num)
            .ok_or_else(|| CoreError::Format("node missing numeric \"id\"".to_owned()))?;
        let x_m = item
            .get("x_m")
            .and_then(Json::num)
            .ok_or_else(|| CoreError::Format("node missing numeric \"x_m\"".to_owned()))?;
        let y_m = item
            .get("y_m")
            .and_then(Json::num)
            .ok_or_else(|| CoreError::Format("node missing numeric \"y_m\"".to_owned()))?;
        let z_m = item
            .get("z_m")
            .and_then(Json::num)
            .unwrap_or(f64::from(sensor_z_m));
        if !id.is_finite() || !(0.0..=10_000.0).contains(&id) {
            return Err(CoreError::Format(
                "node \"id\" must be finite and within 0..=10000".to_owned(),
            ));
        }
        let nid = id.round() as usize;
        if nodes.iter().any(|n: &RtiNode| n.id == nid) {
            return Err(CoreError::Format(format!("duplicate node id {nid}")));
        }
        if ![x_m, y_m, z_m]
            .iter()
            .all(|v| v.is_finite() && v.abs() <= f64::from(MAX_FLOORPLAN_SIDE_M))
        {
            return Err(CoreError::Format(format!(
                "node coordinates must stay within {MAX_FLOORPLAN_SIDE_M} m"
            )));
        }
        nodes.push(RtiNode {
            id: nid,
            x_m: x_m as f32,
            y_m: y_m as f32,
            z_m: z_m as f32,
        });
    }

    let mut walls = Vec::new();
    if let Some(arr) = j.get("walls").and_then(Json::arr) {
        if arr.len() > MAX_FLOORPLAN_WALLS {
            return Err(CoreError::Format(format!(
                "floorplan supports at most {MAX_FLOORPLAN_WALLS} walls"
            )));
        }
        for w in arr {
            let x1 = w.get("x1").and_then(Json::num).unwrap_or(0.0) as f32;
            let y1 = w.get("y1").and_then(Json::num).unwrap_or(0.0) as f32;
            let x2 = w.get("x2").and_then(Json::num).unwrap_or(0.0) as f32;
            let y2 = w.get("y2").and_then(Json::num).unwrap_or(0.0) as f32;
            if [x1, y1, x2, y2]
                .iter()
                .all(|v| v.is_finite() && v.abs() <= MAX_FLOORPLAN_SIDE_M)
            {
                let label = w
                    .get("label")
                    .and_then(Json::str)
                    .unwrap_or("")
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(24)
                    .collect();
                walls.push(HomeWall {
                    x1,
                    y1,
                    x2,
                    y2,
                    label,
                });
            }
        }
    }

    let mut zones = Vec::new();
    if let Some(arr) = j.get("zones").and_then(Json::arr) {
        if arr.len() > MAX_FLOORPLAN_ZONES {
            return Err(CoreError::Format(format!(
                "floorplan supports at most {MAX_FLOORPLAN_ZONES} zones"
            )));
        }
        for z in arr {
            let name: String = z
                .get("name")
                .and_then(Json::str)
                .unwrap_or("Zone")
                .chars()
                .filter(|c| !c.is_control())
                .take(36)
                .collect();
            let x0 = z.get("x_min").and_then(Json::num).unwrap_or(0.0) as f32;
            let y0 = z.get("y_min").and_then(Json::num).unwrap_or(0.0) as f32;
            let x1 = z.get("x_max").and_then(Json::num).unwrap_or(0.0) as f32;
            let y1 = z.get("y_max").and_then(Json::num).unwrap_or(0.0) as f32;
            let outside_ring = matches!(z.get("outside_ring"), Some(Json::Bool(true)));
            if [x0, y0, x1, y1]
                .iter()
                .all(|v| v.is_finite() && v.abs() <= MAX_FLOORPLAN_SIDE_M)
            {
                zones.push(HomeZone {
                    name,
                    x_min: x0.min(x1),
                    y_min: y0.min(y1),
                    x_max: x0.max(x1),
                    y_max: y0.max(y1),
                    outside_ring,
                });
            }
        }
    }

    let name: String = j
        .get("name")
        .and_then(Json::str)
        .unwrap_or("Custom Home")
        .chars()
        .filter(|c| !c.is_control())
        .take(48)
        .collect();

    Ok(HomeFloorplan {
        name,
        room: RtiRoomGeometry {
            width_m,
            depth_m,
            height_m,
            partition_y_m,
            partition_x_span: (px_min.min(px_max), px_min.max(px_max)),
            partition_loss_db,
            sensor_z_m,
        },
        nodes,
        walls,
        zones,
    })
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Serialize a [`HomeFloorplan`] to backwards-compatible `room.json` format.
#[must_use]
pub fn home_floorplan_to_json(fp: &HomeFloorplan) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "{{");
    let _ = writeln!(s, "  \"name\": \"{}\",", json_escape(&fp.name));
    let _ = writeln!(
        s,
        "  \"width_m\": {:.2}, \"depth_m\": {:.2}, \"height_m\": {:.2},",
        fp.room.width_m, fp.room.depth_m, fp.room.height_m
    );
    let _ = writeln!(
        s,
        "  \"partition_y_m\": {:.2}, \"partition_x_min\": {:.2}, \"partition_x_max\": {:.2},",
        fp.room.partition_y_m, fp.room.partition_x_span.0, fp.room.partition_x_span.1
    );
    let _ = writeln!(
        s,
        "  \"partition_loss_db\": {:.2}, \"sensor_z_m\": {:.2},",
        fp.room.partition_loss_db, fp.room.sensor_z_m
    );
    let _ = writeln!(s, "  \"nodes\": [");
    for (i, n) in fp.nodes.iter().enumerate() {
        let comma = if i + 1 < fp.nodes.len() { "," } else { "" };
        let _ = writeln!(
            s,
            "    {{\"id\": {}, \"x_m\": {:.2}, \"y_m\": {:.2}, \"z_m\": {:.2}}}{comma}",
            n.id, n.x_m, n.y_m, n.z_m
        );
    }
    let _ = writeln!(s, "  ],");
    let _ = writeln!(s, "  \"walls\": [");
    for (i, w) in fp.walls.iter().enumerate() {
        let comma = if i + 1 < fp.walls.len() { "," } else { "" };
        let _ = writeln!(
            s,
            "    {{\"x1\": {:.2}, \"y1\": {:.2}, \"x2\": {:.2}, \"y2\": {:.2}, \"label\": \"{}\"}}{comma}",
            w.x1,
            w.y1,
            w.x2,
            w.y2,
            json_escape(&w.label)
        );
    }
    let _ = writeln!(s, "  ],");
    let _ = writeln!(s, "  \"zones\": [");
    for (i, z) in fp.zones.iter().enumerate() {
        let comma = if i + 1 < fp.zones.len() { "," } else { "" };
        let _ = writeln!(
            s,
            "    {{\"name\": \"{}\", \"x_min\": {:.2}, \"y_min\": {:.2}, \"x_max\": {:.2}, \"y_max\": {:.2}, \"outside_ring\": {}}}{comma}",
            json_escape(&z.name),
            z.x_min,
            z.y_min,
            z.x_max,
            z.y_max,
            z.outside_ring
        );
    }
    let _ = writeln!(s, "  ]");
    let _ = writeln!(s, "}}");
    s
}

/// One honest, plain-English physical event derived from tracked RTI hotspots.
#[derive(Debug, Clone, PartialEq)]
pub enum ActivityEvent {
    /// A new attenuation shadow appeared in a zone.
    ZoneEntered {
        /// Timestamp in milliseconds.
        ts_ms: u64,
        /// Ephemeral track identifier (not an identity).
        track_id: u32,
        /// Zone name.
        zone: String,
        /// Peak attenuation depth in dB.
        peak_db: f32,
        /// Uncalibrated uncertainty radius in meters.
        uncertainty_m: f32,
    },
    /// A tracked shadow moved from one zone to another.
    ZoneCrossed {
        /// Time the shadow left the previous zone (ms).
        start_ms: u64,
        /// Time the shadow entered the new zone (ms).
        end_ms: u64,
        /// Ephemeral track identifier.
        track_id: u32,
        /// Previous zone name.
        from_zone: String,
        /// New zone name.
        to_zone: String,
        /// Estimated speed between zone sightings (m/s).
        speed_mps: f32,
        /// Peak attenuation depth in dB.
        peak_db: f32,
        /// Uncalibrated uncertainty radius in meters.
        uncertainty_m: f32,
    },
    /// A tracked shadow stayed inside one zone for an extended span.
    ZoneLingered {
        /// Linger start time (ms).
        start_ms: u64,
        /// Linger end time (ms).
        end_ms: u64,
        /// Ephemeral track identifier.
        track_id: u32,
        /// Zone name.
        zone: String,
        /// Duration in seconds.
        duration_s: f32,
        /// Average peak attenuation depth in dB.
        peak_db: f32,
    },
    /// Enough mesh links went silent to degrade room coverage.
    CoverageDegraded {
        /// Timestamp in milliseconds.
        ts_ms: u64,
        /// Online links contributing to this frame.
        active_links: usize,
        /// Total configured links in the mesh.
        total_links: usize,
    },
}

impl ActivityEvent {
    /// Timestamp suitable for jumping the playhead when clicked.
    #[must_use]
    pub const fn jump_ms(&self) -> u64 {
        match self {
            Self::ZoneEntered { ts_ms, .. } | Self::CoverageDegraded { ts_ms, .. } => *ts_ms,
            Self::ZoneCrossed { end_ms, .. } => *end_ms,
            Self::ZoneLingered { start_ms, .. } => *start_ms,
        }
    }

    /// Plain-English description without claiming species or identity.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::ZoneEntered {
                track_id,
                zone,
                peak_db,
                uncertainty_m,
                ..
            } => format!(
                "Shadow #{track_id} appeared in {zone} ({}, +/-{uncertainty_m:.2} m uncal)",
                shadow_descriptor(*peak_db, None)
            ),
            Self::ZoneCrossed {
                track_id,
                from_zone,
                to_zone,
                speed_mps,
                peak_db,
                ..
            } => format!(
                "Shadow #{track_id}: {from_zone} -> {to_zone} ({})",
                shadow_descriptor(*peak_db, Some(*speed_mps))
            ),
            Self::ZoneLingered {
                track_id,
                zone,
                duration_s,
                peak_db,
                ..
            } => format!(
                "Shadow #{track_id} lingered in {zone} for {duration_s:.1} s ({peak_db:.1} dB)"
            ),
            Self::CoverageDegraded {
                active_links,
                total_links,
                ..
            } => format!(
                "Coverage degraded: {active_links}/{total_links} links online (missing links, not a person)"
            ),
        }
    }
}

/// Honest physical descriptor for a radio attenuation shadow (never claims species or identity).
#[must_use]
pub fn shadow_descriptor(peak_db: f32, speed_mps: Option<f32>) -> String {
    let weight = if peak_db < 2.6 {
        "lighter"
    } else if peak_db < 3.6 {
        "medium"
    } else {
        "heavier"
    };
    match speed_mps {
        Some(v) if v >= 1.25 => format!("{weight}, fast shadow ({peak_db:.1} dB, {v:.1} m/s)"),
        Some(v) if v >= 0.4 => format!("{weight} shadow ({peak_db:.1} dB, {v:.1} m/s)"),
        Some(v) => format!("{weight}, slow shadow ({peak_db:.1} dB, {v:.1} m/s)"),
        None => format!("{weight} shadow ({peak_db:.1} dB)"),
    }
}

/// One position breadcrumb along a tracked shadow's path.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackPoint {
    /// Timestamp in milliseconds.
    pub ts_ms: u64,
    /// X coordinate in meters.
    pub x_m: f32,
    /// Y coordinate in meters.
    pub y_m: f32,
    /// Reconstructed attenuation peak in dB.
    pub peak_db: f32,
}

/// Tracked attenuation trail extracted across frames.
#[derive(Debug, Clone, PartialEq)]
pub struct ActivityTrack {
    /// Ephemeral track identifier.
    pub id: u32,
    /// Time-ordered positions.
    pub points: Vec<TrackPoint>,
}

/// Extracted zone events and shadow trails for a sequence of reconstructed frames.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ActivityTimeline {
    /// Timestamped plain-English events.
    pub events: Vec<ActivityEvent>,
    /// Per-track trails used to draw fading breadcrumbs.
    pub tracks: Vec<ActivityTrack>,
}

struct LiveTrack {
    id: u32,
    last_ts_ms: u64,
    last_x: f32,
    last_y: f32,
    zone: String,
    zone_enter_ms: u64,
    zone_peak_sum: f32,
    zone_peak_count: u32,
    linger_emitted: bool,
    points: Vec<TrackPoint>,
}

/// Extract honest zone crossings, lingers, coverage drops, and motion trails from RTI frames.
#[must_use]
pub fn extract_activity_timeline(
    fp: &HomeFloorplan,
    frames: &[RtiReconstruction],
    total_links: usize,
) -> ActivityTimeline {
    const MAX_MATCH_DIST_M: f32 = 2.0;
    const MAX_TRACK_IDLE_MS: u64 = 6_000;
    const LINGER_THRESHOLD_MS: u64 = 5_000;

    let mut events = Vec::new();
    let mut finished_tracks: Vec<ActivityTrack> = Vec::new();
    let mut active: Vec<LiveTrack> = Vec::new();
    let mut next_id = 1u32;
    let mut ever_healthy = false;
    let mut was_degraded = false;
    let degraded_limit = ((total_links as f32) * 0.90).floor() as usize;

    for (idx, frame) in frames.iter().enumerate() {
        let ts_ms = frame.log_ts_ms.unwrap_or((idx as u64) * 500);
        if total_links > 0 && frame.online_links >= degraded_limit {
            ever_healthy = true;
        }
        let degraded = ever_healthy && total_links > 0 && frame.online_links < degraded_limit;
        if degraded && !was_degraded {
            events.push(ActivityEvent::CoverageDegraded {
                ts_ms,
                active_links: frame.online_links,
                total_links,
            });
        }
        was_degraded = degraded;

        // Retire idle tracks.
        let mut keep = Vec::with_capacity(active.len());
        for t in active {
            if ts_ms.saturating_sub(t.last_ts_ms) > MAX_TRACK_IDLE_MS {
                finished_tracks.push(ActivityTrack {
                    id: t.id,
                    points: t.points,
                });
            } else {
                keep.push(t);
            }
        }
        active = keep;

        let mut matched_tracks = vec![false; active.len()];
        for hs in &frame.hotspots {
            let mut best: Option<(usize, f32)> = None;
            for (ti, t) in active.iter().enumerate() {
                if matched_tracks[ti] {
                    continue;
                }
                let d = (hs.x_m - t.last_x).hypot(hs.y_m - t.last_y);
                if d <= MAX_MATCH_DIST_M && best.is_none_or(|(_, bd)| d < bd) {
                    best = Some((ti, d));
                }
            }
            let zone = fp.zone_name_at(hs.x_m, hs.y_m);
            if let Some((ti, dist)) = best {
                matched_tracks[ti] = true;
                let t = &mut active[ti];
                let dt_s = (ts_ms.saturating_sub(t.last_ts_ms) as f32 / 1_000.0).max(0.25);
                let speed_mps = (dist / dt_s).clamp(0.0, 6.0);
                if zone != t.zone {
                    events.push(ActivityEvent::ZoneCrossed {
                        start_ms: t.last_ts_ms,
                        end_ms: ts_ms,
                        track_id: t.id,
                        from_zone: t.zone.clone(),
                        to_zone: zone.clone(),
                        speed_mps,
                        peak_db: hs.peak_attenuation,
                        uncertainty_m: hs.uncertainty_radius_m,
                    });
                    t.zone = zone;
                    t.zone_enter_ms = ts_ms;
                    t.zone_peak_sum = hs.peak_attenuation;
                    t.zone_peak_count = 1;
                    t.linger_emitted = false;
                } else {
                    t.zone_peak_sum += hs.peak_attenuation;
                    t.zone_peak_count += 1;
                    let held_ms = ts_ms.saturating_sub(t.zone_enter_ms);
                    if !t.linger_emitted && held_ms >= LINGER_THRESHOLD_MS {
                        t.linger_emitted = true;
                        events.push(ActivityEvent::ZoneLingered {
                            start_ms: t.zone_enter_ms,
                            end_ms: ts_ms,
                            track_id: t.id,
                            zone: t.zone.clone(),
                            duration_s: held_ms as f32 / 1_000.0,
                            peak_db: t.zone_peak_sum / (t.zone_peak_count.max(1) as f32),
                        });
                    }
                }
                t.last_ts_ms = ts_ms;
                t.last_x = hs.x_m;
                t.last_y = hs.y_m;
                t.points.push(TrackPoint {
                    ts_ms,
                    x_m: hs.x_m,
                    y_m: hs.y_m,
                    peak_db: hs.peak_attenuation,
                });
            } else {
                let id = next_id;
                next_id += 1;
                events.push(ActivityEvent::ZoneEntered {
                    ts_ms,
                    track_id: id,
                    zone: zone.clone(),
                    peak_db: hs.peak_attenuation,
                    uncertainty_m: hs.uncertainty_radius_m,
                });
                active.push(LiveTrack {
                    id,
                    last_ts_ms: ts_ms,
                    last_x: hs.x_m,
                    last_y: hs.y_m,
                    zone,
                    zone_enter_ms: ts_ms,
                    zone_peak_sum: hs.peak_attenuation,
                    zone_peak_count: 1,
                    linger_emitted: false,
                    points: vec![TrackPoint {
                        ts_ms,
                        x_m: hs.x_m,
                        y_m: hs.y_m,
                        peak_db: hs.peak_attenuation,
                    }],
                });
                matched_tracks.push(true);
            }
        }
    }

    for t in active {
        finished_tracks.push(ActivityTrack {
            id: t.id,
            points: t.points,
        });
    }
    finished_tracks.sort_by_key(|t| t.id);
    events.sort_by_key(ActivityEvent::jump_ms);

    ActivityTimeline {
        events,
        tracks: finished_tracks,
    }
}

/// Incremental frame-by-frame activity & trail tracker for live or replayed 2D floorplans.
pub struct IncrementalActivityTracker {
    total_links: usize,
    ever_healthy: bool,
    was_degraded: bool,
    next_id: u32,
    active: Vec<LiveTrack>,
    finished_tracks: Vec<ActivityTrack>,
    recent_events: Vec<ActivityEvent>,
    combined_tracks: Vec<ActivityTrack>,
}

impl IncrementalActivityTracker {
    /// Create a new incremental tracker for a mesh with `total_links` configured links.
    #[must_use]
    pub fn new(total_links: usize) -> Self {
        Self {
            total_links,
            ever_healthy: false,
            was_degraded: false,
            next_id: 1,
            active: Vec::new(),
            finished_tracks: Vec::new(),
            recent_events: Vec::new(),
            combined_tracks: Vec::new(),
        }
    }

    /// Clear all active tracks and event history.
    pub fn clear(&mut self) {
        self.ever_healthy = false;
        self.was_degraded = false;
        self.next_id = 1;
        self.active.clear();
        self.finished_tracks.clear();
        self.recent_events.clear();
        self.combined_tracks.clear();
    }

    /// Reset link count and clear history when switching floorplans.
    pub fn reset_for_links(&mut self, total_links: usize) {
        self.total_links = total_links;
        self.clear();
    }

    fn push_event(&mut self, ev: ActivityEvent) {
        const MAX_EVENTS: usize = 24;
        self.recent_events.push(ev);
        if self.recent_events.len() > MAX_EVENTS {
            let extra = self.recent_events.len() - MAX_EVENTS;
            self.recent_events.drain(0..extra);
        }
    }

    /// Ingest one reconstructed frame and update fading trails + recent plain-English events.
    pub fn push_frame(&mut self, fp: &HomeFloorplan, frame: &RtiReconstruction) {
        const MAX_MATCH_DIST_M: f32 = 2.0;
        const MAX_TRACK_IDLE_MS: u64 = 6_000;
        const LINGER_THRESHOLD_MS: u64 = 5_000;
        const MAX_FINISHED_TRACKS: usize = 12;

        let ts_ms = frame.log_ts_ms.unwrap_or(0);
        let degraded_limit = ((self.total_links as f32) * 0.90).floor() as usize;
        if self.total_links > 0 && frame.online_links >= degraded_limit {
            self.ever_healthy = true;
        }
        let degraded =
            self.ever_healthy && self.total_links > 0 && frame.online_links < degraded_limit;
        if degraded && !self.was_degraded {
            self.push_event(ActivityEvent::CoverageDegraded {
                ts_ms,
                active_links: frame.online_links,
                total_links: self.total_links,
            });
        }
        self.was_degraded = degraded;

        let prev = std::mem::take(&mut self.active);
        for t in prev {
            if ts_ms.saturating_sub(t.last_ts_ms) > MAX_TRACK_IDLE_MS {
                self.finished_tracks.push(ActivityTrack {
                    id: t.id,
                    points: t.points,
                });
            } else {
                self.active.push(t);
            }
        }
        if self.finished_tracks.len() > MAX_FINISHED_TRACKS {
            let extra = self.finished_tracks.len() - MAX_FINISHED_TRACKS;
            self.finished_tracks.drain(0..extra);
        }

        let mut matched_tracks = vec![false; self.active.len()];
        let mut new_events = Vec::new();
        for hs in &frame.hotspots {
            let mut best: Option<(usize, f32)> = None;
            for (ti, t) in self.active.iter().enumerate() {
                if matched_tracks[ti] {
                    continue;
                }
                let d = (hs.x_m - t.last_x).hypot(hs.y_m - t.last_y);
                if d <= MAX_MATCH_DIST_M && best.is_none_or(|(_, bd)| d < bd) {
                    best = Some((ti, d));
                }
            }
            let zone = fp.zone_name_at(hs.x_m, hs.y_m);
            if let Some((ti, dist)) = best {
                matched_tracks[ti] = true;
                let t = &mut self.active[ti];
                let dt_s = (ts_ms.saturating_sub(t.last_ts_ms) as f32 / 1_000.0).max(0.25);
                let speed_mps = (dist / dt_s).clamp(0.0, 6.0);
                if zone != t.zone {
                    new_events.push(ActivityEvent::ZoneCrossed {
                        start_ms: t.last_ts_ms,
                        end_ms: ts_ms,
                        track_id: t.id,
                        from_zone: t.zone.clone(),
                        to_zone: zone.clone(),
                        speed_mps,
                        peak_db: hs.peak_attenuation,
                        uncertainty_m: hs.uncertainty_radius_m,
                    });
                    t.zone = zone;
                    t.zone_enter_ms = ts_ms;
                    t.zone_peak_sum = hs.peak_attenuation;
                    t.zone_peak_count = 1;
                    t.linger_emitted = false;
                } else {
                    t.zone_peak_sum += hs.peak_attenuation;
                    t.zone_peak_count += 1;
                    let held_ms = ts_ms.saturating_sub(t.zone_enter_ms);
                    if !t.linger_emitted && held_ms >= LINGER_THRESHOLD_MS {
                        t.linger_emitted = true;
                        new_events.push(ActivityEvent::ZoneLingered {
                            start_ms: t.zone_enter_ms,
                            end_ms: ts_ms,
                            track_id: t.id,
                            zone: t.zone.clone(),
                            duration_s: held_ms as f32 / 1_000.0,
                            peak_db: t.zone_peak_sum / (t.zone_peak_count.max(1) as f32),
                        });
                    }
                }
                t.last_ts_ms = ts_ms;
                t.last_x = hs.x_m;
                t.last_y = hs.y_m;
                t.points.push(TrackPoint {
                    ts_ms,
                    x_m: hs.x_m,
                    y_m: hs.y_m,
                    peak_db: hs.peak_attenuation,
                });
                if t.points.len() > 64 {
                    t.points.remove(0);
                }
            } else {
                let id = self.next_id;
                self.next_id += 1;
                new_events.push(ActivityEvent::ZoneEntered {
                    ts_ms,
                    track_id: id,
                    zone: zone.clone(),
                    peak_db: hs.peak_attenuation,
                    uncertainty_m: hs.uncertainty_radius_m,
                });
                self.active.push(LiveTrack {
                    id,
                    last_ts_ms: ts_ms,
                    last_x: hs.x_m,
                    last_y: hs.y_m,
                    zone,
                    zone_enter_ms: ts_ms,
                    zone_peak_sum: hs.peak_attenuation,
                    zone_peak_count: 1,
                    linger_emitted: false,
                    points: vec![TrackPoint {
                        ts_ms,
                        x_m: hs.x_m,
                        y_m: hs.y_m,
                        peak_db: hs.peak_attenuation,
                    }],
                });
                matched_tracks.push(true);
            }
        }
        for ev in new_events {
            self.push_event(ev);
        }

        self.combined_tracks.clear();
        for t in &self.finished_tracks {
            self.combined_tracks.push(t.clone());
        }
        for t in &self.active {
            self.combined_tracks.push(ActivityTrack {
                id: t.id,
                points: t.points.clone(),
            });
        }
    }

    /// Return active and recently completed trails.
    #[must_use]
    pub fn tracks(&self) -> &[ActivityTrack] {
        &self.combined_tracks
    }

    /// Return the most recent chronological events (up to 24).
    #[must_use]
    pub fn recent_events(&self) -> &[ActivityEvent] {
        &self.recent_events
    }
}

/// Build a summary reconstruction holding per-cell and per-link peak attenuation across `frames`.
#[must_use]
pub fn cumulative_peak_field(frames: &[RtiReconstruction]) -> Option<RtiReconstruction> {
    let first = frames.first()?;
    let n_cells = first.nx * first.ny;
    let mut field = vec![0.0_f32; n_cells];
    let mut std_min = vec![f32::INFINITY; n_cells];
    let n_links = frames
        .iter()
        .map(|f| f.link_deltas_db.len())
        .max()
        .unwrap_or(0);
    let mut link_deltas = vec![0.0_f32; n_links];
    let mut max_online = 0usize;
    let mut last_ts = None;
    let mut peak_hs: Option<crate::rti::RtiHotspot> = None;

    for f in frames {
        if f.field.len() == n_cells {
            for (dst, &v) in field.iter_mut().zip(&f.field) {
                if v > *dst {
                    *dst = v;
                }
            }
        }
        if f.posterior_std.len() == n_cells {
            for (dst, &v) in std_min.iter_mut().zip(&f.posterior_std) {
                if v < *dst {
                    *dst = v;
                }
            }
        }
        for (dst, &v) in link_deltas.iter_mut().zip(&f.link_deltas_db) {
            if v > *dst {
                *dst = v;
            }
        }
        max_online = max_online.max(f.online_links);
        last_ts = f.log_ts_ms.or(last_ts);
        for hs in &f.hotspots {
            if peak_hs
                .as_ref()
                .is_none_or(|p| hs.peak_attenuation > p.peak_attenuation)
            {
                peak_hs = Some(*hs);
            }
        }
    }
    for s in &mut std_min {
        if !s.is_finite() {
            *s = 0.25;
        }
    }
    let max_value = field.iter().copied().fold(0.0_f32, f32::max).max(1.5);
    Some(RtiReconstruction {
        source: first.source,
        nx: first.nx,
        ny: first.ny,
        field,
        posterior_std: std_min,
        link_deltas_db: link_deltas,
        hotspots: peak_hs.into_iter().collect(),
        max_value,
        alert_threshold: first.alert_threshold,
        online_links: max_online,
        log_ts_ms: last_ts,
    })
}

/// Format an [`ActivityTimeline`] as a clean plain-text log for the terminal.
#[must_use]
pub fn format_activity_log(timeline: &ActivityTimeline) -> String {
    if timeline.events.is_empty() {
        return "No zone events detected. A quiet log never proves the home is empty.\n".to_owned();
    }
    let mut out = String::new();
    for ev in &timeline.events {
        let ms = ev.jump_ms();
        let _ = writeln!(
            out,
            "T+{:02}:{:02}.{}  {}",
            ms / 60_000,
            (ms % 60_000) / 1_000,
            (ms % 1_000) / 100,
            crate::error::printable(&ev.describe())
        );
    }
    out.push_str("Note: shadows show RF attenuation only, never identity or species. No motion != empty room.\n");
    out
}

/// Serialize an [`ActivityTimeline`]'s events to JSON (consumed by the browser viewer).
#[must_use]
pub fn activity_events_to_json(timeline: &ActivityTimeline) -> String {
    let mut s = String::from("[");
    for (i, ev) in timeline.events.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        let kind = match ev {
            ActivityEvent::ZoneEntered { .. } => "enter",
            ActivityEvent::ZoneCrossed { .. } => "cross",
            ActivityEvent::ZoneLingered { .. } => "linger",
            ActivityEvent::CoverageDegraded { .. } => "degraded",
        };
        let ms = ev.jump_ms();
        let _ = write!(
            s,
            "{{\"ts_ms\":{ms},\"kind\":\"{kind}\",\"text\":\"{}\"}}",
            json_escape(&ev.describe())
        );
    }
    s.push(']');
    s
}

/// Per-zone activity summary computed from an extracted [`ActivityTimeline`].
#[derive(Debug, Clone, PartialEq)]
pub struct ZoneActivitySummary {
    /// Zone name.
    pub zone: String,
    /// `true` when this zone sits outside the sensor ring (blind spot).
    pub outside_ring: bool,
    /// Count of entries and crossings into this zone.
    pub visits: usize,
    /// Summed linger duration in seconds.
    pub total_dwell_s: f32,
    /// Maximum attenuation depth observed in this zone (dB).
    pub peak_db: f32,
}

/// Aggregate per-zone visit counts, dwell durations, and peak attenuation depths.
#[must_use]
pub fn summarize_zone_activity(
    fp: &HomeFloorplan,
    timeline: &ActivityTimeline,
) -> Vec<ZoneActivitySummary> {
    let mut rows: Vec<ZoneActivitySummary> = fp
        .zones
        .iter()
        .map(|z| ZoneActivitySummary {
            zone: z.name.clone(),
            outside_ring: z.outside_ring,
            visits: 0,
            total_dwell_s: 0.0,
            peak_db: 0.0,
        })
        .collect();
    let touch =
        |rows: &mut Vec<ZoneActivitySummary>, name: &str, visits: usize, dwell: f32, db: f32| {
            if let Some(r) = rows.iter_mut().find(|r| r.zone == name) {
                r.visits += visits;
                r.total_dwell_s += dwell;
                if db > r.peak_db {
                    r.peak_db = db;
                }
            }
        };
    for ev in &timeline.events {
        match ev {
            ActivityEvent::ZoneEntered { zone, peak_db, .. } => {
                touch(&mut rows, zone, 1, 0.0, *peak_db);
            }
            ActivityEvent::ZoneCrossed {
                to_zone, peak_db, ..
            } => {
                touch(&mut rows, to_zone, 1, 0.0, *peak_db);
            }
            ActivityEvent::ZoneLingered {
                zone,
                duration_s,
                peak_db,
                ..
            } => {
                touch(&mut rows, zone, 0, *duration_s, *peak_db);
            }
            ActivityEvent::CoverageDegraded { .. } => {}
        }
    }
    for tr in &timeline.tracks {
        for pt in &tr.points {
            let z = fp.zone_name_at(pt.x_m, pt.y_m);
            touch(&mut rows, &z, 0, 0.0, pt.peak_db);
        }
    }
    rows
}

/// Format a plain-English room-by-room activity summary table.
#[must_use]
pub fn format_zone_summary(summary: &[ZoneActivitySummary]) -> String {
    let mut out = String::from("ROOM ACTIVITY SUMMARY\n");
    for r in summary {
        let safe_zone = crate::error::printable(&r.zone);
        if r.outside_ring {
            let _ = writeln!(out, "  {safe_zone:<22} outside sensor ring (blind)");
        } else if r.visits == 0 {
            let _ = writeln!(
                out,
                "  {safe_zone:<22} no motion detected (does not prove empty)"
            );
        } else {
            let _ = writeln!(
                out,
                "  {safe_zone:<22} {:>2} visit(s), {:>4.1} s linger, peak {:.1} dB",
                r.visits, r.total_dwell_s, r.peak_db
            );
        }
    }
    out
}

/// Serialize a [`ZoneActivitySummary`] list to JSON.
#[must_use]
pub fn zone_summary_to_json(summary: &[ZoneActivitySummary]) -> String {
    let mut s = String::from("[");
    for (i, r) in summary.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        let _ = write!(
            s,
            "{{\"zone\":\"{}\",\"outside_ring\":{},\"visits\":{},\"dwell_s\":{:.1},\"peak_db\":{:.1}}}",
            json_escape(&r.zone),
            r.outside_ring,
            r.visits,
            r.total_dwell_s,
            r.peak_db
        );
    }
    s.push(']');
    s
}

/// Pixel-to-meter bounds of the equal-aspect floorplan plot inside `(width, height)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HomeMapBounds {
    /// Plot left pixel.
    pub x: i32,
    /// Plot top pixel.
    pub y: i32,
    /// Plot width in pixels.
    pub w: i32,
    /// Plot height in pixels.
    pub h: i32,
    /// World center X (meters).
    pub mid_wx: f32,
    /// World center Y (meters).
    pub mid_wy: f32,
    /// Pixels per meter (equal along X and Y).
    pub scale: f32,
}

impl HomeMapBounds {
    /// Convert room meters `(x_m, y_m)` to framebuffer pixel coordinates `(px, py)`.
    #[must_use]
    pub fn to_px(&self, x_m: f32, y_m: f32) -> (f32, f32) {
        let mid_px = self.x as f32 + 0.5 * self.w as f32;
        let mid_py = self.y as f32 + 0.5 * self.h as f32;
        (
            mid_px + (x_m - self.mid_wx) * self.scale,
            mid_py - (y_m - self.mid_wy) * self.scale,
        )
    }

    /// Convert framebuffer pixel coordinates `(px, py)` back to room meters `(x_m, y_m)`.
    #[must_use]
    pub fn to_room_xy(&self, px: f32, py: f32) -> Option<(f32, f32)> {
        if !px.is_finite() || !py.is_finite() {
            return None;
        }
        if px < self.x as f32
            || px > (self.x + self.w) as f32
            || py < self.y as f32
            || py > (self.y + self.h) as f32
            || self.scale <= 0.0
        {
            return None;
        }
        let mid_px = self.x as f32 + 0.5 * self.w as f32;
        let mid_py = self.y as f32 + 0.5 * self.h as f32;
        Some((
            self.mid_wx + (px - mid_px) / self.scale,
            self.mid_wy - (py - mid_py) / self.scale,
        ))
    }
}

/// Compute equal-aspect plot bounds covering the room plus any `outside_ring` zones.
#[must_use]
pub fn home_map_plot_bounds(fp: &HomeFloorplan, width: u32, height: u32) -> HomeMapBounds {
    let mut min_x = -fp.room.width_m * 0.5;
    let mut max_x = fp.room.width_m * 0.5;
    let mut min_y = -fp.room.depth_m * 0.5;
    let mut max_y = fp.room.depth_m * 0.5;
    for z in &fp.zones {
        min_x = min_x.min(z.x_min);
        max_x = max_x.max(z.x_max);
        min_y = min_y.min(z.y_min);
        max_y = max_y.max(z.y_max);
    }
    let pad = 0.55_f32;
    min_x -= pad;
    max_x += pad;
    min_y -= pad;
    max_y += pad;

    let x = 20_i32;
    let y = 44_i32;
    let w = (width as i32 - 40).max(80);
    let h = (height as i32 - 78).max(80);
    let scale = (w as f32 / (max_x - min_x).max(1.0))
        .min(h as f32 / (max_y - min_y).max(1.0))
        .max(1.0);
    HomeMapBounds {
        x,
        y,
        w,
        h,
        mid_wx: 0.5 * (min_x + max_x),
        mid_wy: 0.5 * (min_y + max_y),
        scale,
    }
}

/// Rendering options for [`render_home_map`] and [`render_home_map_rgba`].
#[derive(Debug, Clone, Copy)]
pub struct HomeMapRenderConfig<'a> {
    /// Viewport width in pixels (`>= 320`).
    pub width: u32,
    /// Viewport height in pixels (`>= 240`).
    pub height: u32,
    /// Active colormap.
    pub palette: PaletteKind,
    /// Provenance badge (`Synthetic`, `Replay`, or `Live`).
    pub source: SourceKind,
    /// Optional current recording timestamp in milliseconds.
    pub at_ms: Option<u64>,
    /// Optional current RTI reconstruction frame to draw as a heatmap & markers.
    pub recon: Option<&'a RtiReconstruction>,
    /// Optional coverage prediction overlay (`plan_layout`).
    pub coverage: Option<&'a LayoutPlan>,
    /// Optional extracted tracks for fading breadcrumb trails.
    pub tracks: &'a [ActivityTrack],
    /// Optional set of node IDs considered offline (dimmed/crossed on the map).
    pub offline_node_ids: &'a [usize],
    /// Total links in the mesh (for the HUD link counter).
    pub total_links: usize,
    /// When `true`, leaves the interior room background transparent so an uploaded diagram shows through.
    pub transparent_room_bg: bool,
    /// Optional selected node ID highlighted in edit mode.
    pub selected_node_id: Option<usize>,
    /// Draw RF mesh links between nodes (perturbed links highlight in amber/accent).
    pub show_links: bool,
    /// Draw full track history without the live 14 s fading cutoff (for summary PNGs).
    pub show_all_trails: bool,
}

/// Render the 2D studio floorplan into an opaque RGB [`FrameBuffer`] (for PNG export and desktop UI).
pub fn render_home_map(
    fp: &HomeFloorplan,
    cfg: HomeMapRenderConfig<'_>,
) -> Result<FrameBuffer, CoreError> {
    if cfg.width < 320
        || cfg.height < 240
        || cfg.width > MAX_HOME_RENDER_DIM
        || cfg.height > MAX_HOME_RENDER_DIM
    {
        return Err(CoreError::Render(format!(
            "home map viewport must be within 320x240..={MAX_HOME_RENDER_DIM}x{MAX_HOME_RENDER_DIM} pixels"
        )));
    }
    let mut fb = FrameBuffer::new(cfg.width, cfg.height, tokens::CHASSIS);
    draw_home_map_onto(&mut fb, fp, cfg, cfg.width);
    Ok(fb)
}

/// Render a wide summary PNG showing cumulative peak attenuation, full trails, RF beams,
/// and a right-hand chronological Activity Log sidebar (when `width >= 1000`).
#[allow(clippy::too_many_arguments)]
pub fn render_home_summary_png(
    fp: &HomeFloorplan,
    frames: &[RtiReconstruction],
    timeline: &ActivityTimeline,
    total_links: usize,
    width: u32,
    height: u32,
    palette: PaletteKind,
    source: SourceKind,
) -> Result<Vec<u8>, CoreError> {
    if width < 640 || height < 420 || width > MAX_HOME_RENDER_DIM || height > MAX_HOME_RENDER_DIM {
        return Err(CoreError::Render(format!(
            "home summary viewport must be within 640x420..={MAX_HOME_RENDER_DIM}x{MAX_HOME_RENDER_DIM} pixels"
        )));
    }
    let peak = cumulative_peak_field(frames);
    let mut fb = FrameBuffer::new(width, height, tokens::CHASSIS);
    let sidebar_w = if width >= 1000 { 340u32 } else { 0u32 };
    let map_w = width - sidebar_w;
    let first_ms = frames.first().and_then(|r| r.log_ts_ms).unwrap_or(0);
    let last_ms = frames.last().and_then(|r| r.log_ts_ms).unwrap_or(first_ms);

    draw_home_map_onto(
        &mut fb,
        fp,
        HomeMapRenderConfig {
            width: map_w,
            height,
            palette,
            source,
            at_ms: Some(last_ms),
            recon: peak.as_ref(),
            coverage: None,
            tracks: &timeline.tracks,
            offline_node_ids: &[],
            total_links,
            transparent_room_bg: false,
            selected_node_id: None,
            show_links: true,
            show_all_trails: true,
        },
        width,
    );

    if sidebar_w > 0 {
        let sx = map_w as i32;
        let sw = sidebar_w as i32;
        let border = Rgb8::new(0x36, 0x45, 0x5A);
        let panel_bg = Rgb8::new(0x0E, 0x13, 0x1B);
        let accent = match palette {
            PaletteKind::RadioLight => tokens::AMBER_ACCENT,
            PaletteKind::Mono => tokens::TEXT_PRIMARY,
        };
        let cyan = match palette {
            PaletteKind::RadioLight => Rgb8::new(0x46, 0xC8, 0xE2),
            PaletteKind::Mono => Rgb8::new(0xD0, 0xD0, 0xD0),
        };
        let red = Rgb8::new(0xE0, 0x6A, 0x6A);

        fb.fill_rect(sx, 39, sw, height as i32 - 67, panel_bg);
        fb.vline(sx, 39, height as i32 - 29, border);
        fb.draw_text_aa(
            (sx + 14) as f32,
            52.0,
            &format!(
                "ACTIVITY LOG ({} EVENTS · {} FRAMES)",
                timeline.events.len(),
                frames.len()
            ),
            8.8,
            1.08,
            tokens::TEXT_PRIMARY,
            0.96,
        );
        let span_s = last_ms.saturating_sub(first_ms) as f32 / 1_000.0;
        fb.draw_text_aa(
            (sx + 14) as f32,
            68.0,
            &format!("CUMULATIVE PEAK FIELD · {span_s:.1} s SPAN"),
            7.8,
            1.04,
            tokens::TEXT_MUTED,
            0.88,
        );
        fb.hline(sx + 12, sx + sw - 12, 82, Rgb8::new(0x25, 0x31, 0x42));

        let mut cy = 92.0_f32;
        let mut active_rooms: Vec<ZoneActivitySummary> = summarize_zone_activity(fp, timeline)
            .into_iter()
            .filter(|r| !r.outside_ring && r.visits > 0)
            .collect();
        active_rooms.sort_by(|a, b| {
            b.visits
                .cmp(&a.visits)
                .then(b.total_dwell_s.total_cmp(&a.total_dwell_s))
        });
        if !active_rooms.is_empty() {
            fb.draw_text_aa(
                (sx + 14) as f32,
                cy,
                "ROOMS",
                7.2,
                1.04,
                tokens::TEXT_MUTED,
                0.88,
            );
            cy += 11.0;
            let mut px = (sx + 14) as f32;
            for r in active_rooms.into_iter().take(3) {
                let short: String = r.zone.chars().take(12).collect();
                let label = format!("{short} {}x", r.visits);
                let pw = (label.len() as i32 * 5 + 12).min(108);
                if px as i32 + pw > sx + sw - 10 {
                    break;
                }
                fb.fill_rounded_rect_aa(
                    px as i32,
                    cy as i32 - 2,
                    pw,
                    16,
                    3.0,
                    Rgb8::new(0x18, 0x24, 0x32),
                    0.95,
                    Some((cyan, 0.55)),
                );
                fb.draw_text_aa(px + 6.0, cy + 2.0, &label, 7.0, 1.0, cyan, 0.96);
                px += pw as f32 + 5.0;
            }
            cy += 21.0;
            fb.hline(
                sx + 12,
                sx + sw - 12,
                cy as i32 - 4,
                Rgb8::new(0x25, 0x31, 0x42),
            );
            cy += 4.0;
        }
        let max_y = height as f32 - 42.0;
        if timeline.events.is_empty() {
            fb.draw_text_aa(
                (sx + 14) as f32,
                cy,
                "No zone events detected.",
                8.4,
                1.05,
                tokens::TEXT_MUTED,
                0.9,
            );
            fb.draw_text_aa(
                (sx + 14) as f32,
                cy + 14.0,
                "Quiet log != empty room.",
                8.0,
                1.02,
                tokens::TEXT_MUTED,
                0.85,
            );
        } else {
            for ev in &timeline.events {
                if cy > max_y - 26.0 {
                    fb.draw_text_aa(
                        (sx + 14) as f32,
                        cy,
                        "...more events omitted",
                        7.8,
                        1.0,
                        tokens::TEXT_MUTED,
                        0.85,
                    );
                    break;
                }
                let col = match ev {
                    ActivityEvent::ZoneEntered { .. } | ActivityEvent::ZoneCrossed { .. } => cyan,
                    ActivityEvent::ZoneLingered { .. } => accent,
                    ActivityEvent::CoverageDegraded { .. } => red,
                };
                let ms = ev.jump_ms();
                let ts = format!(
                    "T+{:02}:{:02}.{}",
                    ms / 60_000,
                    (ms % 60_000) / 1_000,
                    (ms % 1_000) / 100
                );
                fb.fill_circle_aa((sx + 18) as f32, cy + 4.0, 2.8, col, 0.94);
                fb.draw_text_aa((sx + 26) as f32, cy, &ts, 8.0, 1.05, col, 0.96);
                cy += 12.5;
                for line in wrap_ascii(&ev.describe(), 36).into_iter().take(3) {
                    if cy > max_y {
                        break;
                    }
                    fb.draw_text_aa(
                        (sx + 26) as f32,
                        cy,
                        &line,
                        7.8,
                        1.02,
                        tokens::TEXT_PRIMARY,
                        0.88,
                    );
                    cy += 11.0;
                }
                cy += 6.0;
            }
        }
    }

    Ok(fb.to_png_bytes())
}

fn wrap_ascii(text: &str, max_chars: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        if !cur.is_empty() && cur.len() + 1 + word.len() > max_chars {
            lines.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(word);
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

/// Render the 2D studio floorplan into an RGBA buffer (with transparent room interior when
/// `cfg.transparent_room_bg` is `true`, so an uploaded floorplan diagram shines through in the browser).
pub fn render_home_map_rgba(
    fp: &HomeFloorplan,
    cfg: HomeMapRenderConfig<'_>,
) -> Result<Vec<u8>, CoreError> {
    if cfg.width < 320
        || cfg.height < 240
        || cfg.width > MAX_HOME_RENDER_DIM
        || cfg.height > MAX_HOME_RENDER_DIM
    {
        return Err(CoreError::Render(format!(
            "home map viewport must be within 320x240..={MAX_HOME_RENDER_DIM}x{MAX_HOME_RENDER_DIM} pixels"
        )));
    }
    let mut fb = FrameBuffer::new(cfg.width, cfg.height, Rgb8::new(0x0B, 0x0F, 0x16));
    let marker_bg = Rgb8::new(0x0B, 0x0F, 0x16);
    draw_home_map_onto(&mut fb, fp, cfg, cfg.width);

    let b = home_map_plot_bounds(fp, cfg.width, cfg.height);
    let w = cfg.width as usize;
    let h = cfg.height as usize;
    let mut rgba = Vec::with_capacity(w * h * 4);
    for py in 0..h {
        let in_plot_y = py as i32 >= b.y && (py as i32) < b.y + b.h;
        for px in 0..w {
            let idx = (py * w + px) * 3;
            let (r, g, bl) = (fb.rgb[idx], fb.rgb[idx + 1], fb.rgb[idx + 2]);
            let in_plot = in_plot_y && px as i32 >= b.x && (px as i32) < b.x + b.w;
            let is_empty_bg = cfg.transparent_room_bg
                && in_plot
                && r == marker_bg.r
                && g == marker_bg.g
                && bl == marker_bg.b;
            let a = if is_empty_bg { 0u8 } else { 255u8 };
            rgba.extend_from_slice(&[r, g, bl, a]);
        }
    }
    Ok(rgba)
}

fn draw_home_map_onto(
    fb: &mut FrameBuffer,
    fp: &HomeFloorplan,
    cfg: HomeMapRenderConfig<'_>,
    chrome_width: u32,
) {
    let lut = PaletteLut::cached(cfg.palette);
    let accent = match cfg.palette {
        PaletteKind::RadioLight => tokens::AMBER_ACCENT,
        PaletteKind::Mono => tokens::TEXT_PRIMARY,
    };
    let cyan = match cfg.palette {
        PaletteKind::RadioLight => Rgb8::new(0x46, 0xC8, 0xE2),
        PaletteKind::Mono => Rgb8::new(0xD0, 0xD0, 0xD0),
    };
    let online_col = match cfg.palette {
        PaletteKind::RadioLight => Rgb8::new(0x4D, 0xD0, 0x8A),
        PaletteKind::Mono => Rgb8::new(0xE0, 0xE0, 0xE0),
    };
    let border_col = Rgb8::new(0x36, 0x45, 0x5A);
    let grid_col = Rgb8::new(0x1E, 0x27, 0x34);
    let wall_col = Rgb8::new(0xC8, 0xC2, 0xB4);

    let b = home_map_plot_bounds(fp, cfg.width, cfg.height);
    let bg_col = if cfg.transparent_room_bg {
        Rgb8::new(0x0B, 0x0F, 0x16)
    } else {
        Rgb8::new(0x0C, 0x11, 0x19)
    };
    fb.fill_rect(b.x, b.y, b.w, b.h, bg_col);
    fb.stroke_rect(b.x - 1, b.y - 1, b.w + 2, b.h + 2, border_col);

    // 1. Subtle 1-meter grid inside plot (skipped on transparent overlay to keep user image crisp)
    let hx = fp.room.width_m * 0.5;
    let hy = fp.room.depth_m * 0.5;
    if !cfg.transparent_room_bg {
        let gx0 = (-hx).floor() as i32;
        let gx1 = hx.ceil() as i32;
        for gx in gx0..=gx1 {
            let (px, _) = b.to_px(gx as f32, 0.0);
            let pi = px.round() as i32;
            if pi > b.x && pi < b.x + b.w {
                fb.vline(pi, b.y, b.y + b.h - 1, grid_col);
            }
        }
        let gy0 = (-hy).floor() as i32;
        let gy1 = hy.ceil() as i32;
        for gy in gy0..=gy1 {
            let (_, py) = b.to_px(0.0, gy as f32);
            let pi = py.round() as i32;
            if pi > b.y && pi < b.y + b.h {
                fb.hline(b.x, b.x + b.w - 1, pi, grid_col);
            }
        }
    }

    // 2. Optional layout coverage heatmap layer
    if let Some(plan) = cfg.coverage {
        let (cnx, cny) = plan.size;
        let cw = fp.room.width_m / cnx.max(1) as f32;
        let ch = fp.room.depth_m / cny.max(1) as f32;
        for iy in 0..cny {
            let wy0 = -hy + iy as f32 * ch;
            let wy1 = wy0 + ch;
            for ix in 0..cnx {
                let wx0 = -hx + ix as f32 * cw;
                let wx1 = wx0 + cw;
                let cov = plan.found[iy * cnx + ix];
                let (col, alpha) = if cov >= CLEAR {
                    (Rgb8::new(0x2D, 0x8A, 0x62), 0.34)
                } else if cov >= PARTIAL {
                    (Rgb8::new(0xC2, 0x9B, 0x38), 0.30)
                } else {
                    (Rgb8::new(0x8C, 0x38, 0x38), 0.30)
                };
                let (p0x, p0y) = b.to_px(wx0, wy1);
                let (p1x, p1y) = b.to_px(wx1, wy0);
                fb.fill_rect_alpha(
                    p0x.round() as i32,
                    p0y.round() as i32,
                    (p1x - p0x).round().max(1.0) as i32,
                    (p1y - p0y).round().max(1.0) as i32,
                    col,
                    alpha,
                );
            }
        }
    }

    // 3. Optional RTI attenuation field overlay
    if let Some(recon) = cfg.recon {
        let norm_max = recon.max_value.max(1.5);
        let cw = fp.room.width_m / recon.nx.max(1) as f32;
        let ch = fp.room.depth_m / recon.ny.max(1) as f32;
        for iy in 0..recon.ny {
            let wy0 = -hy + iy as f32 * ch;
            let wy1 = wy0 + ch;
            for ix in 0..recon.nx {
                let v = (recon.field[iy * recon.nx + ix] / norm_max).clamp(0.0, 1.0);
                if v < 0.14 {
                    continue;
                }
                let wx0 = -hx + ix as f32 * cw;
                let wx1 = wx0 + cw;
                let (p0x, p0y) = b.to_px(wx0, wy1);
                let (p1x, p1y) = b.to_px(wx1, wy0);
                fb.fill_rect_alpha(
                    p0x.round() as i32,
                    p0y.round() as i32,
                    (p1x - p0x).round().max(1.0) as i32,
                    (p1y - p0y).round().max(1.0) as i32,
                    lut.sample(v),
                    (v * 0.72).min(0.76),
                );
            }
        }
    }

    // 3b. Optional RF mesh link beams (faint calm links + glowing amber perturbed beams)
    if cfg.show_links && fp.nodes.len() >= 2 {
        let mut link_idx = 0usize;
        for i in 0..fp.nodes.len() {
            for j in (i + 1)..fp.nodes.len() {
                let na = &fp.nodes[i];
                let nb = &fp.nodes[j];
                let idx = link_idx;
                link_idx += 1;
                if cfg.offline_node_ids.contains(&na.id) || cfg.offline_node_ids.contains(&nb.id) {
                    continue;
                }
                let delta_db = cfg
                    .recon
                    .and_then(|r| r.link_deltas_db.get(idx).copied())
                    .unwrap_or(0.0);
                let (x0, y0) = b.to_px(na.x_m, na.y_m);
                let (x1, y1) = b.to_px(nb.x_m, nb.y_m);
                let threshold_db = if cfg.show_all_trails { 2.4 } else { 0.75 };
                if delta_db > threshold_db {
                    let t = ((delta_db - threshold_db) / 3.0).clamp(0.0, 1.0);
                    let w = if cfg.show_all_trails {
                        0.85 + t * 1.15
                    } else {
                        1.15 + t * 1.35
                    };
                    let a = if cfg.show_all_trails {
                        0.18 + t * 0.46
                    } else {
                        0.30 + t * 0.52
                    };
                    fb.draw_line_aa(x0, y0, x1, y1, w, accent, a);
                } else {
                    let alpha = if cfg.transparent_room_bg {
                        0.12
                    } else if cfg.show_all_trails {
                        0.13
                    } else {
                        0.22
                    };
                    fb.draw_line_aa(x0, y0, x1, y1, 0.70, Rgb8::new(0x28, 0x38, 0x4A), alpha);
                }
            }
        }
    }

    // 4. Named zones & hatched blind spots outside the ring
    for z in &fp.zones {
        let (p0x, p0y) = b.to_px(z.x_min, z.y_max);
        let (p1x, p1y) = b.to_px(z.x_max, z.y_min);
        let (x0, y0) = (p0x.round() as i32, p0y.round() as i32);
        let (rw, rh) = (
            (p1x - p0x).round().max(1.0) as i32,
            (p1y - p0y).round().max(1.0) as i32,
        );
        if z.outside_ring {
            fb.fill_rect_alpha(x0, y0, rw, rh, Rgb8::new(0x1E, 0x22, 0x2A), 0.55);
            // Exact rectangle-clipped diagonal hatch across the entire blind zone.
            let mut sx = -rh;
            while sx < rw {
                let t_min = 0.max(-sx);
                let t_max = (rh - 1).min((rw - 1) - sx);
                if t_min < t_max {
                    fb.draw_line_aa(
                        (x0 + sx + t_min) as f32,
                        (y0 + t_min) as f32,
                        (x0 + sx + t_max) as f32,
                        (y0 + t_max) as f32,
                        1.0,
                        Rgb8::new(0x5A, 0x64, 0x76),
                        0.60,
                    );
                }
                sx += 10;
            }
        }
        fb.stroke_rect(
            x0,
            y0,
            rw,
            rh,
            if z.outside_ring {
                Rgb8::new(0x6E, 0x76, 0x86)
            } else {
                Rgb8::new(0x2F, 0x3C, 0x4E)
            },
        );
        let (cx, cy) = z.center();
        let (lx, ly) = b.to_px(cx, cy);
        let label_col = if z.outside_ring {
            Rgb8::new(0xC6, 0xBC, 0xA8)
        } else {
            Rgb8::new(0x9A, 0xA6, 0xB8)
        };
        let label = if z.outside_ring {
            z.name.to_uppercase()
        } else {
            z.name.clone()
        };
        let est_w = label.len() as f32 * 5.2;
        fb.draw_text_aa(
            (lx - est_w * 0.5).max(b.x as f32 + 4.0),
            (ly - 4.0).clamp(b.y as f32 + 4.0, (b.y + b.h - 14) as f32),
            &label,
            8.4,
            1.02,
            label_col,
            0.88,
        );
    }

    // 5. Outer room boundary and interior walls
    let (rx0, ry0) = b.to_px(-hx, hy);
    let (rx1, ry1) = b.to_px(hx, -hy);
    fb.stroke_rect(
        rx0.round() as i32,
        ry0.round() as i32,
        (rx1 - rx0).round().max(1.0) as i32,
        (ry1 - ry0).round().max(1.0) as i32,
        wall_col,
    );
    for w in &fp.walls {
        let (x0, y0) = b.to_px(w.x1, w.y1);
        let (x1, y1) = b.to_px(w.x2, w.y2);
        fb.draw_line_aa(x0, y0, x1, y1, 2.6, wall_col, 0.92);
    }

    // 6. Motion trail breadcrumbs (all history for summary PNGs, fading 14 s window live)
    let now_ms = cfg.at_ms.unwrap_or(u64::MAX);
    for track in cfg.tracks {
        let trail: Vec<&TrackPoint> = if cfg.show_all_trails {
            track.points.iter().collect()
        } else {
            track
                .points
                .iter()
                .filter(|p| p.ts_ms <= now_ms && now_ms.saturating_sub(p.ts_ms) <= 14_000)
                .collect()
        };
        let n_pts = trail.len().max(1) as f32;
        for (idx, pair) in trail.windows(2).enumerate() {
            let alpha = if cfg.show_all_trails {
                0.30 + 0.60 * ((idx + 1) as f32 / n_pts)
            } else {
                let age = now_ms.saturating_sub(pair[1].ts_ms) as f32 / 14_000.0;
                (1.0 - age).clamp(0.18, 0.85)
            };
            let (x0, y0) = b.to_px(pair[0].x_m, pair[0].y_m);
            let (x1, y1) = b.to_px(pair[1].x_m, pair[1].y_m);
            fb.draw_line_aa(
                x0,
                y0,
                x1,
                y1,
                if cfg.show_all_trails { 2.2 } else { 1.8 },
                cyan,
                alpha,
            );
        }
        for (idx, p) in trail.iter().enumerate() {
            let alpha = if cfg.show_all_trails {
                0.35 + 0.60 * ((idx + 1) as f32 / n_pts)
            } else {
                let age = now_ms.saturating_sub(p.ts_ms) as f32 / 14_000.0;
                (1.0 - age).clamp(0.22, 0.90)
            };
            let (px, py) = b.to_px(p.x_m, p.y_m);
            let r = if cfg.show_all_trails && (idx == 0 || idx + 1 == trail.len()) {
                4.0
            } else {
                2.5
            };
            fb.fill_circle_aa(px, py, r, cyan, alpha);
        }
    }

    // 7. Active hotspots with uncalibrated uncertainty rings
    if let Some(recon) = cfg.recon {
        for (idx, hs) in recon.hotspots.iter().enumerate() {
            let (px, py) = b.to_px(hs.x_m, hs.y_m);
            let r_px = (hs.uncertainty_radius_m * b.scale).clamp(10.0, 120.0);
            fb.draw_circle_ring_aa(px, py, r_px, 1.6, accent, 0.94);
            fb.fill_circle_aa(px, py, 5.5, accent, 0.98);
            let tag = format!("#{} {:.1}dB (UNCAL)", idx + 1, hs.peak_attenuation);
            let tx = (px + 10.0).min((b.x + b.w - 110) as f32);
            let ty = (py - 16.0).max(b.y as f32 + 4.0);
            fb.fill_rounded_rect_aa(
                tx as i32 - 3,
                ty as i32 - 2,
                (tag.len() as i32 * 6) + 8,
                14,
                3.0,
                Rgb8::new(0x0B, 0x11, 0x1A),
                0.82,
                Some((accent, 0.65)),
            );
            fb.draw_text_aa(tx + 1.0, ty + 1.0, &tag, 7.8, 1.02, accent, 0.98);
        }
    }

    // 8. Sensor nodes (green online vs dimmed/crossed offline)
    for n in &fp.nodes {
        let (px, py) = b.to_px(n.x_m, n.y_m);
        let offline = cfg.offline_node_ids.contains(&n.id);
        let selected = cfg.selected_node_id == Some(n.id);
        if selected {
            fb.draw_circle_ring_aa(px, py, 10.5, 1.8, accent, 0.95);
        }
        if offline {
            let dim = Rgb8::new(0xA8, 0x4E, 0x4E);
            fb.draw_circle_ring_aa(px, py, 6.0, 1.5, dim, 0.92);
            fb.draw_line_aa(px - 5.0, py - 5.0, px + 5.0, py + 5.0, 1.5, dim, 0.95);
            fb.draw_line_aa(px - 5.0, py + 5.0, px + 5.0, py - 5.0, 1.5, dim, 0.95);
        } else {
            fb.fill_circle_aa(px, py, 5.0, online_col, 0.96);
            fb.draw_circle_ring_aa(px, py, 6.0, 1.0, Rgb8::new(0x0B, 0x0F, 0x16), 0.85);
        }
        let label = format!("N{}", n.id);
        let dx = if n.x_m > hx - 0.35 {
            9.0
        } else if n.x_m < -hx + 0.35 {
            -23.0
        } else {
            -7.0
        };
        let dy = if n.y_m > hy - 0.35 {
            -16.0
        } else if n.y_m < -hy + 0.35 {
            10.0
        } else {
            -4.0
        };
        let lx = (px + dx).clamp(b.x as f32 + 3.0, (b.x + b.w - 22) as f32);
        let ly = (py + dy).clamp(b.y as f32 + 3.0, (b.y + b.h - 24) as f32);
        fb.draw_text_aa(
            lx,
            ly,
            &label,
            7.8,
            1.0,
            if offline {
                Rgb8::new(0xD8, 0x86, 0x86)
            } else {
                tokens::TEXT_PRIMARY
            },
            0.94,
        );
    }

    // 8b. 1-meter scale bar (bottom-left) and compact legend (bottom-right)
    let bar_px = b.scale.clamp(24.0, 140.0);
    let meters = bar_px / b.scale.max(1.0);
    let sbx = (b.x + 12) as f32;
    let sby = (b.y + b.h - 11) as f32;
    fb.draw_line_aa(sbx, sby, sbx + bar_px, sby, 1.5, wall_col, 0.9);
    fb.draw_line_aa(sbx, sby - 4.0, sbx, sby + 2.0, 1.2, wall_col, 0.9);
    fb.draw_line_aa(
        sbx + bar_px,
        sby - 4.0,
        sbx + bar_px,
        sby + 2.0,
        1.2,
        wall_col,
        0.9,
    );
    fb.draw_text_aa(
        sbx + bar_px + 6.0,
        sby - 5.0,
        &format!("{meters:.1} m"),
        7.5,
        1.0,
        tokens::TEXT_MUTED,
        0.92,
    );
    if b.w >= 460 {
        let items: [(Rgb8, &str); 5] = [
            (online_col, "ONLINE"),
            (Rgb8::new(0xA8, 0x4E, 0x4E), "OFFLINE"),
            (Rgb8::new(0x6E, 0x76, 0x86), "BLIND"),
            (accent, "BEAM"),
            (cyan, "TRAIL"),
        ];
        let mut lx = (b.x + b.w - 305) as f32;
        let ly = (b.y + b.h - 15) as f32;
        for (col, name) in items {
            fb.fill_circle_aa(lx, ly + 3.0, 3.0, col, 0.92);
            fb.draw_text_aa(lx + 6.0, ly - 1.0, name, 7.2, 1.0, tokens::TEXT_MUTED, 0.9);
            lx += name.len() as f32 * 5.2 + 24.0;
        }
    }

    // 9. Studio header & footer chrome
    fb.fill_rect(0, 0, chrome_width as i32, 38, tokens::BAR_BG);
    fb.hline(0, chrome_width as i32 - 1, 38, border_col);
    let badge = cfg.source.badge();
    let badge_w = (badge.len() as i32 * 7 + 16).max(66);
    fb.fill_rounded_rect_aa(
        12,
        9,
        badge_w,
        20,
        4.0,
        Rgb8::new(0x28, 0x22, 0x17),
        0.95,
        Some((accent, 0.85)),
    );
    fb.draw_text_aa(20.0, 14.5, badge, 8.6, 1.15, accent, 0.98);
    let clock = cfg.at_ms.map_or_else(
        || "PLANNING".to_owned(),
        |ms| {
            format!(
                "T+{:02}:{:02}.{}",
                ms / 60_000,
                (ms % 60_000) / 1_000,
                (ms % 1_000) / 100
            )
        },
    );
    let online = cfg.recon.map_or(cfg.total_links, |r| r.online_links);
    let header = format!(
        "{}  ·  {}  ·  {}/{} LINKS",
        fp.name.to_uppercase(),
        clock,
        online,
        cfg.total_links
    );
    fb.draw_text_aa(
        (20 + badge_w) as f32,
        14.0,
        &header,
        9.4,
        1.1,
        tokens::TEXT_PRIMARY,
        0.95,
    );

    fb.fill_rect(
        0,
        cfg.height as i32 - 28,
        chrome_width as i32,
        28,
        tokens::BAR_BG,
    );
    fb.hline(
        0,
        chrome_width as i32 - 1,
        cfg.height as i32 - 28,
        border_col,
    );
    fb.draw_text_aa(
        14.0,
        cfg.height as f32 - 18.0,
        "RF ATTENUATION SHADOWS ONLY · UNCALIBRATED RINGS · NO MOTION != EMPTY ROOM",
        8.2,
        1.05,
        tokens::TEXT_MUTED,
        0.9,
    );
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::rti::RtiHotspot;

    #[test]
    fn floorplan_json_roundtrip_and_bounds() {
        let fp = HomePreset::RanchHome.floorplan();
        let json = home_floorplan_to_json(&fp);
        let parsed = parse_home_floorplan_json(&json).unwrap();
        assert_eq!(parsed.name, fp.name);
        assert_eq!(parsed.nodes.len(), fp.nodes.len());
        assert_eq!(parsed.zones.len(), fp.zones.len());
        assert_eq!(parsed.walls.len(), fp.walls.len());
        assert_eq!(parsed.zone_name_at(0.2, 2.2), "Front Window");
        assert_eq!(parsed.zone_name_at(0.2, 3.5), "Porch (outside ring)");

        // Bounds reject oversized rooms.
        assert!(parse_home_floorplan_json(&json.replace("8.00", "99.00")).is_err());

        // NaN pixel coordinates must return None (never Some((NaN, NaN))).
        let bounds = home_map_plot_bounds(&fp, 800, 600);
        assert_eq!(bounds.to_room_xy(f32::NAN, 100.0), None);
        assert_eq!(bounds.to_room_xy(100.0, f32::INFINITY), None);

        // Duplicate and negative node IDs must be rejected.
        let dup_json = json.replace("\"id\": 1,", "\"id\": 0,");
        assert!(parse_home_floorplan_json(&dup_json).is_err());
        let neg_json = json.replace("\"id\": 0,", "\"id\": -5,");
        assert!(parse_home_floorplan_json(&neg_json).is_err());

        // Control characters in room/zone names are stripped.
        let esc_json = json.replace("Front Window", "Front\\u001b[31m Window");
        let parsed_esc = parse_home_floorplan_json(&esc_json).unwrap();
        assert!(
            parsed_esc
                .zones
                .iter()
                .all(|z| !z.name.chars().any(char::is_control))
        );

        // Oversized render dimensions rejected before allocation.
        assert!(
            render_home_map(
                &fp,
                HomeMapRenderConfig {
                    width: MAX_HOME_RENDER_DIM + 1,
                    height: 600,
                    palette: PaletteKind::RadioLight,
                    source: SourceKind::Synthetic,
                    at_ms: None,
                    recon: None,
                    coverage: None,
                    tracks: &[],
                    offline_node_ids: &[],
                    total_links: 66,
                    transparent_room_bg: false,
                    selected_node_id: None,
                    show_links: true,
                    show_all_trails: false,
                },
            )
            .is_err()
        );
    }

    #[test]
    fn activity_timeline_extracts_crossing_linger_and_degraded_coverage() {
        let fp = HomePreset::RanchHome.floorplan();
        let hs = |x_m, y_m, peak| RtiHotspot {
            x_m,
            y_m,
            peak_attenuation: peak,
            uncertainty_radius_m: 0.45,
            behind_wall: y_m > 0.2,
        };
        let frame = |ms, hotspots: Vec<RtiHotspot>, online_links| RtiReconstruction {
            source: SourceKind::Synthetic,
            nx: 36,
            ny: 30,
            field: vec![0.0; 36 * 30],
            posterior_std: vec![0.1; 36 * 30],
            link_deltas_db: vec![0.0; 66],
            hotspots,
            max_value: 2.5,
            alert_threshold: 0.72,
            online_links,
            log_ts_ms: Some(ms),
        };
        let frames = vec![
            frame(1_000, vec![hs(-2.2, -1.5, 2.0)], 66),
            frame(2_500, vec![hs(0.2, 0.4, 2.1)], 66),
            frame(4_000, vec![hs(0.4, 2.1, 2.0)], 66),
            frame(10_000, vec![hs(0.5, 2.2, 2.2)], 66),
            frame(11_000, vec![hs(0.5, 2.2, 2.2)], 50),
        ];
        let tl = extract_activity_timeline(&fp, &frames, 66);
        assert!(
            tl.events
                .iter()
                .any(|e| matches!(e, ActivityEvent::ZoneEntered { .. }))
        );
        assert!(tl.events.iter().any(
            |e| matches!(e, ActivityEvent::ZoneCrossed { to_zone, .. } if to_zone == "Front Window")
        ));
        assert!(tl.events.iter().any(
            |e| matches!(e, ActivityEvent::ZoneLingered { zone, .. } if zone == "Front Window")
        ));
        assert!(
            tl.events
                .iter()
                .any(|e| matches!(e, ActivityEvent::CoverageDegraded { .. }))
        );
        let log = format_activity_log(&tl);
        assert!(
            log.contains("Front Window") && log.contains("never")
                || log.contains("No motion != empty room")
        );
        let json = activity_events_to_json(&tl);
        assert!(json.starts_with('[') && json.ends_with(']'));

        // Render both opaque RGB PNG and transparent-room RGBA overlay.
        let fb = render_home_map(
            &fp,
            HomeMapRenderConfig {
                width: 800,
                height: 600,
                palette: PaletteKind::RadioLight,
                source: SourceKind::Synthetic,
                at_ms: Some(4_000),
                recon: Some(&frames[2]),
                coverage: None,
                tracks: &tl.tracks,
                offline_node_ids: &[8],
                total_links: 66,
                transparent_room_bg: false,
                selected_node_id: Some(0),
                show_links: true,
                show_all_trails: false,
            },
        )
        .unwrap();
        assert_eq!(&fb.to_png_bytes()[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);

        let rgba = render_home_map_rgba(
            &fp,
            HomeMapRenderConfig {
                width: 800,
                height: 600,
                palette: PaletteKind::RadioLight,
                source: SourceKind::Synthetic,
                at_ms: Some(4_000),
                recon: None,
                coverage: None,
                tracks: &[],
                offline_node_ids: &[],
                total_links: 66,
                transparent_room_bg: true,
                selected_node_id: None,
                show_links: false,
                show_all_trails: false,
            },
        )
        .unwrap();
        assert_eq!(rgba.len(), 800 * 600 * 4);
        assert!(rgba.as_chunks::<4>().0.iter().any(|px| px[3] == 0));

        // Verify summary PNG with sidebar and IncrementalActivityTracker.
        let mut inc = IncrementalActivityTracker::new(66);
        for f in &frames {
            inc.push_frame(&fp, f);
        }
        assert!(!inc.recent_events().is_empty());
        assert!(!inc.tracks().is_empty());
        let summary_png = render_home_summary_png(
            &fp,
            &frames,
            &tl,
            66,
            1200,
            720,
            PaletteKind::RadioLight,
            SourceKind::Synthetic,
        )
        .unwrap();
        assert_eq!(&summary_png[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
    }
}
