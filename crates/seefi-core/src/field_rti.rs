//! Test of the RTI solver on measurements of real people, recorded and published by others.
//!
//! Reads the UWB RTI Experimental Dataset (Park and Jang, 2026, CC BY 4.0,
//! <https://doi.org/10.5281/zenodo.22887255>): four transmitters and four receivers around a
//! 3 m square, an empty-room calibration, and six scenes of one to three people standing at
//! surveyed positions. The solver runs with SeeFi's default physics settings, which were fixed
//! before this data was read.

use std::fmt::Write as _;

use crate::error::CoreError;
use crate::provenance::SourceKind;
use crate::rti::{RtiHotspot, RtiNode, RtiRoomGeometry, RtiSolver};

/// Side of the square imaging area, in meters.
const SIDE_M: f32 = 3.0;
/// Transmitters on one side and receivers on the other.
const PER_SIDE: usize = 4;
/// Frames of simultaneous readings, one value in dBm per transmitter-receiver link.
pub type LinkFrames = Vec<Vec<f32>>;

fn bad(what: impl Into<String>) -> CoreError {
    CoreError::Format(what.into())
}

/// Parse a packet table: a header, then `packet_idx` and one dBm value per link.
pub fn parse_link_frames(text: &str) -> Result<LinkFrames, CoreError> {
    let frames = text
        .lines()
        .skip(1)
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            line.split(',')
                .skip(1)
                .map(|v| v.trim().parse::<f32>().ok().filter(|v| v.is_finite()))
                .collect::<Option<Vec<_>>>()
                .filter(|v| v.len() == PER_SIDE * PER_SIDE)
                .ok_or_else(|| bad(format!("expected 16 link values in '{line}'")))
        })
        .collect::<Result<LinkFrames, _>>()?;
    if frames.len() < 2 {
        return Err(bad("a packet table needs at least two frames"));
    }
    Ok(frames)
}

/// One scene and the surveyed positions of the people in it.
#[derive(Debug, Clone, PartialEq)]
pub struct Scene {
    /// Scene name in the dataset.
    pub id: String,
    /// True positions in dataset coordinates, in meters.
    pub targets: Vec<(f64, f64)>,
}

/// Parse `target_positions.csv`: `experiment_id,target_index,x_m,y_m,...`.
pub fn parse_scenes(text: &str) -> Result<Vec<Scene>, CoreError> {
    let mut scenes: Vec<Scene> = Vec::new();
    for line in text.lines().skip(1).filter(|l| !l.trim().is_empty()) {
        let cols: Vec<&str> = line.split(',').map(str::trim).collect();
        let (Some(id), Some(x), Some(y)) = (
            cols.first(),
            cols.get(2).and_then(|v| v.parse().ok()),
            cols.get(3).and_then(|v| v.parse().ok()),
        ) else {
            return Err(bad(format!("bad target row '{line}'")));
        };
        match scenes.last_mut().filter(|s| s.id == *id) {
            Some(s) => s.targets.push((x, y)),
            None => scenes.push(Scene {
                id: (*id).to_owned(),
                targets: vec![(x, y)],
            }),
        }
    }
    Ok(scenes)
}

/// Solver settings under test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldConfig {
    /// Consecutive frames averaged into one reading.
    pub average: usize,
    /// Use the noise measured in the empty room, as live operation does.
    pub noise_aware: bool,
}

/// Results for one scene.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneResult {
    /// Scene name.
    pub id: String,
    /// People in the scene.
    pub people: usize,
    /// Images reconstructed.
    pub images: usize,
    /// Error of every located person, in meters.
    pub errors_m: Vec<f64>,
    /// Located people whose true position lay inside the reported ring.
    pub in_ring: usize,
    /// People with no hotspot to match, over all images.
    pub missed: usize,
    /// Hotspots beyond the number of people, over all images.
    pub extra: usize,
}

/// Results for the whole dataset.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldReport {
    /// One entry per scene.
    pub scenes: Vec<SceneResult>,
    /// Images of the empty room that contained a hotspot, and how many were tested.
    pub empty_alarms: (usize, usize),
    /// Median single-frame noise across links, in dB.
    pub noise_db: f64,
}

/// Runs scenes against one empty-room calibration.
pub struct FieldRti {
    solver: RtiSolver,
    /// Solver link for each dataset column.
    columns: Vec<usize>,
    baseline: Vec<f32>,
    std_db: Vec<f32>,
    calibration: LinkFrames,
    cfg: FieldConfig,
}

fn mean_of(frames: &[Vec<f32>], link: usize) -> f32 {
    frames.iter().map(|f| f[link]).sum::<f32>() / frames.len() as f32
}

impl FieldRti {
    /// Build the solver for the published geometry.
    pub fn new(calibration: LinkFrames, cfg: FieldConfig) -> Result<Self, CoreError> {
        if cfg.average == 0 {
            return Err(bad("average must be at least one frame"));
        }
        let room = RtiRoomGeometry {
            width_m: SIDE_M,
            depth_m: SIDE_M,
            partition_y_m: SIDE_M,
            partition_loss_db: 0.0,
            ..RtiRoomGeometry::default()
        };
        let nodes = (0..2 * PER_SIDE)
            .map(|id| RtiNode {
                id,
                x_m: (id % PER_SIDE) as f32 - SIDE_M / 2.0,
                y_m: if id < PER_SIDE { -0.5 } else { 0.5 } * SIDE_M,
                z_m: room.sensor_z_m,
            })
            .collect();
        // 10 cm pixels; path width, smoothness and regularization are SeeFi's defaults.
        let solver = RtiSolver::build(room, nodes, 30, 30, 0.14, 0.85, 0.22)?;
        let links = PER_SIDE * PER_SIDE;
        let columns = (0..links)
            .map(|c| {
                solver
                    .find_link_by_node_ids(c / PER_SIDE, PER_SIDE + c % PER_SIDE)
                    .ok_or_else(|| bad("published geometry is missing a link"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let baseline: Vec<f32> = (0..links).map(|l| mean_of(&calibration, l)).collect();
        let n = (calibration.len() - 1) as f32;
        let std_db = (0..links)
            .map(|l| {
                let ss: f32 = calibration
                    .iter()
                    .map(|f| (f[l] - baseline[l]).powi(2))
                    .sum();
                (ss / n).sqrt()
            })
            .collect();
        Ok(Self {
            solver,
            columns,
            baseline,
            std_db,
            calibration,
            cfg,
        })
    }

    fn image(&self, frames: &[Vec<f32>]) -> Result<Vec<RtiHotspot>, CoreError> {
        let mut observed = vec![None; self.solver.links.len()];
        let mut noise = vec![0.0; self.solver.links.len()];
        for (c, &li) in self.columns.iter().enumerate() {
            observed[li] = Some(self.baseline[c] - mean_of(frames, c));
            noise[li] = self.std_db[c] / (frames.len() as f32).sqrt();
        }
        let recon = if self.cfg.noise_aware {
            self.solver
                .reconstruct_with_noise(SourceKind::Replay, &observed, &noise)?
        } else {
            self.solver
                .reconstruct_masked(SourceKind::Replay, &observed)?
        };
        Ok(recon.hotspots)
    }

    /// Locate the people in one scene and compare with the survey.
    pub fn run(&self, scene: &Scene, frames: &LinkFrames) -> Result<SceneResult, CoreError> {
        let mut r = SceneResult {
            id: scene.id.clone(),
            people: scene.targets.len(),
            images: 0,
            errors_m: Vec::new(),
            in_ring: 0,
            missed: 0,
            extra: 0,
        };
        for block in frames.chunks_exact(self.cfg.average) {
            let spots = self.image(block)?;
            r.images += 1;
            // Hotspots arrive strongest first; use at most one per person.
            let used = &spots[..spots.len().min(r.people)];
            r.missed += r.people - used.len();
            r.extra += spots.len() - used.len();
            for (error_m, ring_m) in best_match(used, &scene.targets) {
                r.in_ring += usize::from(error_m <= ring_m);
                r.errors_m.push(error_m);
            }
        }
        Ok(r)
    }

    /// Combine scene results and check the empty room for false hotspots.
    pub fn report(&self, scenes: Vec<SceneResult>) -> Result<FieldReport, CoreError> {
        let (mut alarms, mut tested) = (0, 0);
        for block in self.calibration.chunks_exact(self.cfg.average) {
            tested += 1;
            alarms += usize::from(!self.image(block)?.is_empty());
        }
        let mut std = self.std_db.clone();
        std.sort_by(f32::total_cmp);
        Ok(FieldReport {
            scenes,
            empty_alarms: (alarms, tested),
            noise_db: f64::from(std[std.len() / 2]),
        })
    }
}

/// Pair hotspots with people so that the total distance is smallest. Returns `(error, ring)`.
fn best_match(spots: &[RtiHotspot], targets: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let half = f64::from(SIDE_M) / 2.0;
    let Some((first, rest)) = spots.split_first() else {
        return Vec::new();
    };
    (0..targets.len())
        .map(|i| {
            let (x, y) = targets[i];
            let error = (f64::from(first.x_m) + half - x).hypot(f64::from(first.y_m) + half - y);
            let mut others = targets.to_vec();
            others.remove(i);
            let mut pairs = vec![(error, f64::from(first.uncertainty_radius_m))];
            pairs.extend(best_match(rest, &others));
            pairs
        })
        .min_by(|a, b| {
            let total = |p: &[(f64, f64)]| p.iter().map(|e| e.0).sum::<f64>();
            total(a).total_cmp(&total(b))
        })
        .unwrap_or_default()
}

fn rmse(errors: &[f64]) -> f64 {
    (errors.iter().map(|e| e * e).sum::<f64>() / errors.len().max(1) as f64).sqrt()
}

impl FieldReport {
    /// Root-mean-square error over every located person, in meters.
    #[must_use]
    pub fn rmse_m(&self) -> f64 {
        let all: Vec<f64> = self
            .scenes
            .iter()
            .flat_map(|s| s.errors_m.clone())
            .collect();
        rmse(&all)
    }

    /// Share of people located, over all images.
    #[must_use]
    pub fn located(&self) -> f64 {
        let found: usize = self.scenes.iter().map(|s| s.errors_m.len()).sum();
        let missed: usize = self.scenes.iter().map(|s| s.missed).sum();
        found as f64 / (found + missed).max(1) as f64
    }

    /// Share of located people inside the reported ring.
    #[must_use]
    pub fn ring_coverage(&self) -> f64 {
        let found: usize = self.scenes.iter().map(|s| s.errors_m.len()).sum();
        let inside: usize = self.scenes.iter().map(|s| s.in_ring).sum();
        inside as f64 / found.max(1) as f64
    }

    /// Format as text.
    #[must_use]
    pub fn format_text(&self) -> String {
        let mut s =
            String::from("  SCENE               PEOPLE  LOCATED   RMSE   IN RING  EXTRA/IMAGE\n");
        for r in &self.scenes {
            let found = r.errors_m.len();
            let _ = writeln!(
                s,
                "  {:<18}  {:>6}  {:>6.1}%  {:>5}  {:>7}  {:>11.2}",
                r.id,
                r.people,
                100.0 * found as f64 / (found + r.missed).max(1) as f64,
                if found == 0 {
                    "n/a".to_owned()
                } else {
                    format!("{:.2}", rmse(&r.errors_m))
                },
                if found == 0 {
                    "n/a".to_owned()
                } else {
                    format!("{:.0}%", 100.0 * r.in_ring as f64 / found as f64)
                },
                r.extra as f64 / r.images.max(1) as f64
            );
        }
        let _ = writeln!(
            s,
            "  all scenes: {:.1}% located, RMSE {:.2} m, {:.0}% in ring",
            self.located() * 100.0,
            self.rmse_m(),
            self.ring_coverage() * 100.0
        );
        let _ = writeln!(
            s,
            "  empty room: {} of {} images show a hotspot; link noise {:.2} dB per frame",
            self.empty_alarms.0, self.empty_alarms.1, self.noise_db
        );
        s
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    /// Whole-frame readings with alternating noise; `loss` attenuates chosen links.
    fn frames(n: usize, loss: impl Fn(usize, usize) -> f32) -> LinkFrames {
        let mut text = String::from("packet_idx,rest\n");
        for i in 0..n {
            let _ = write!(text, "{i}");
            for tx in 0..4 {
                for rx in 0..4 {
                    let noise = if (i + tx + rx) % 2 == 0 { 0.4 } else { -0.4 };
                    let _ = write!(text, ",{}", -70.0 + noise - loss(tx, rx));
                }
            }
            text.push('\n');
        }
        parse_link_frames(&text).unwrap()
    }

    #[test]
    fn a_person_crossing_two_links_is_placed_at_their_intersection() {
        let scene = &parse_scenes("id,i,x,y\none,1,1.5,1.5,1,40\n").unwrap()[0];
        // Links 0-3, 1-2, 2-1 and 3-0 all pass through the center.
        let through = frames(40, |tx, rx| if tx + rx == 3 { 8.0 } else { 0.0 });
        let cfg = FieldConfig {
            average: 20,
            noise_aware: true,
        };
        let field = FieldRti::new(frames(100, |_, _| 0.0), cfg).unwrap();
        let r = field.run(scene, &through).unwrap();
        assert_eq!((r.images, r.missed), (2, 0));
        assert!(r.errors_m.iter().all(|e| *e < 0.3), "{:?}", r.errors_m);
        let empty = field.run(scene, &frames(40, |_, _| 0.0)).unwrap();
        assert_eq!((empty.missed, empty.extra), (2, 0));
        let report = field.report(vec![r, empty]).unwrap();
        assert_eq!(report.empty_alarms, (0, 5));
        assert!((report.located() - 0.5).abs() < 1e-9);
        assert!(report.format_text().contains("50.0% located"));
    }

    #[test]
    fn scenes_group_people_and_malformed_tables_are_refused() {
        let s = parse_scenes("h\na,1,1,2,1,9\na,2,2,1,1,9\nb,1,0,0,1,9\n").unwrap();
        assert_eq!((s.len(), s[0].targets.len()), (2, 2));
        assert!(parse_scenes("h\na,1,x,2\n").is_err());
        assert!(parse_link_frames("h\n1,-70,-71\n").is_err());
    }
}
