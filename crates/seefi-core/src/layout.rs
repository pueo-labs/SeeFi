//! Predicts what a radio tomography layout can see before anyone builds it.
//!
//! A person is placed on every point of a grid. For each point many readings are simulated, sent
//! through SeeFi's own solver, and the strongest hotspot is compared with the true position.
//!
//! The simulated person does **not** use the solver's radio model, which would only make the
//! solver agree with itself. Loss follows the curve that Kaltiokallio, Yiğitler and Jäntti fitted
//! to 2.4 GHz measurements (2014, <https://arxiv.org/abs/1402.7019>, equation 29):
//! `16.77 dB × exp(-excess path / 0.026 m)`. Real links stray far from any such curve, so each
//! simulated reading adds the residual spread from their table IV.
//!
//! The result is a prediction, not a measurement. docs/field-evidence.md compares it with one.

use crate::error::CoreError;
use crate::rti::{RtiNode, RtiRoomGeometry, RtiSolver};

/// Loss with a person on the direct path, in dB.
const PEAK_LOSS_DB: f32 = 16.77;
/// Excess path over which the loss falls to 37%, in meters.
const LOSS_DECAY_M: f32 = 0.026;
/// Spread of real links around the curve, in dB, up to each excess path in meters. The spreads
/// were measured for shadowing and for reflection. Where one ends and the other begins is
/// SeeFi's reading of the paper's figures.
const SPREAD_DB: [(f32, f32); 2] = [(0.06, 5.223), (0.15, 1.666)];
/// A person counts as found when the strongest hotspot is this close.
pub const FOUND_M: f32 = 0.5;
/// Share of readings that must find the person for a spot to be clear, and to be partly covered.
pub const CLEAR: f32 = 0.9;
/// See [`CLEAR`].
pub const PARTIAL: f32 = 0.5;
/// Distance between tested positions.
const CELL_M: f32 = 0.25;
/// Rooms over 12 m get larger cells, so that a plan still finishes.
const MAX_CELLS_PER_SIDE: usize = 48;
/// Readings simulated per position.
const DRAWS: usize = 40;

/// Repeatable random numbers with a normal distribution.
#[derive(Debug, Clone)]
pub(crate) struct Normal(pub u64);

impl Normal {
    /// Uniform between 0 and 1.
    pub fn uniform(&mut self) -> f64 {
        // SplitMix64
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
    }

    pub fn next(&mut self) -> f32 {
        let (a, b) = (self.uniform().max(1e-12), self.uniform());
        ((-2.0 * a.ln()).sqrt() * (std::f64::consts::TAU * b).cos()) as f32
    }
}

/// Loss one person causes on a link, and how far a real link typically strays from it, in dB.
pub(crate) fn person_loss(a: &RtiNode, b: &RtiNode, (x, y): (f32, f32)) -> (f32, f32) {
    let leg = |n: &RtiNode| (n.x_m - x).hypot(n.y_m - y);
    let excess = leg(a) + leg(b) - (a.x_m - b.x_m).hypot(a.y_m - b.y_m);
    let spread = SPREAD_DB.iter().find(|(limit, _)| excess < *limit);
    (
        PEAK_LOSS_DB * (-excess / LOSS_DECAY_M).exp(),
        spread.map_or(0.0, |s| s.1),
    )
}

/// Predicted coverage of a room.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutPlan {
    /// Room the plan is for.
    pub room: RtiRoomGeometry,
    /// Node positions.
    pub nodes: Vec<RtiNode>,
    /// Positions tested along X and Y.
    pub size: (usize, usize),
    /// Share of readings that find a person at each position, row by row from the smallest Y.
    pub found: Vec<f32>,
}

/// Predict coverage. `noise_db` is the noise of one reading per link.
pub fn plan_layout(
    room: RtiRoomGeometry,
    nodes: &[RtiNode],
    noise_db: f32,
) -> Result<LayoutPlan, CoreError> {
    plan_layout_with_draws(room, nodes, noise_db, DRAWS)
}

/// Predict coverage using a caller-selected number of Monte Carlo draws per cell.
///
/// Interactive callers (such as the offline browser viewer) may use fewer draws (e.g., `10`–`12`)
/// for responsive previews; [`plan_layout`] uses the full `40` draws.
pub fn plan_layout_with_draws(
    room: RtiRoomGeometry,
    nodes: &[RtiNode],
    noise_db: f32,
    draws: usize,
) -> Result<LayoutPlan, CoreError> {
    let draws = draws.clamp(1, 200);
    if !noise_db.is_finite() || noise_db <= 0.0 {
        return Err(CoreError::Format("noise must be above 0 dB".to_owned()));
    }
    let solver = RtiSolver::build(room, nodes.to_vec(), 36, 30, 0.14, 0.85, 0.22)?;
    // The simulator elsewhere gives links through a wall 35% more noise; stay consistent.
    let noise: Vec<f32> = solver
        .links
        .iter()
        .map(|l| noise_db * if l.crosses_wall { 1.35 } else { 1.0 })
        .collect();
    let operator = solver.noise_operator(&noise)?;
    let cells = |side: f32| ((side / CELL_M).round() as usize).clamp(1, MAX_CELLS_PER_SIDE);
    let (nx, ny) = (cells(room.width_m), cells(room.depth_m));
    let mut found = Vec::with_capacity(nx * ny);
    for i in 0..nx * ny {
        let at = |i: usize, n: usize, side: f32| ((i as f32 + 0.5) / n as f32 - 0.5) * side;
        let person = (at(i % nx, nx, room.width_m), at(i / nx, ny, room.depth_m));
        let loss: Vec<(f32, f32)> = solver
            .links
            .iter()
            .map(|l| person_loss(&nodes[l.a], &nodes[l.b], person))
            .collect();
        // The same random numbers for every layout make two plans comparable.
        let mut normal = Normal(0x1A70_0000 + i as u64);
        let mut hits = 0u32;
        for _ in 0..draws {
            let reading: Vec<f32> = loss
                .iter()
                .zip(&noise)
                .map(|((loss, spread), noise)| {
                    loss + spread * normal.next() + noise * normal.next()
                })
                .collect();
            let spot = solver.strongest_hotspot(&operator, &reading);
            hits +=
                u32::from(spot.is_some_and(|(x, y)| (x - person.0).hypot(y - person.1) <= FOUND_M));
        }
        found.push(hits as f32 / draws as f32);
    }
    Ok(LayoutPlan {
        room,
        nodes: nodes.to_vec(),
        size: (nx, ny),
        found,
    })
}

/// Try one extra node every half meter along the walls. Returns the best place and its plan.
pub fn suggest_node(plan: &LayoutPlan, noise_db: f32) -> Result<(RtiNode, LayoutPlan), CoreError> {
    let (hx, hy) = (plan.room.width_m / 2.0, plan.room.depth_m / 2.0);
    let along = |half: f32| {
        let n = (half * 4.0).round().max(1.0) as usize;
        (0..n).map(move |i| ((i as f32 + 0.5) / n as f32 * 2.0 - 1.0) * half)
    };
    let id = plan.nodes.iter().map(|n| n.id + 1).max().unwrap_or(0);
    let places: Vec<RtiNode> = along(hx)
        .flat_map(|x| [(x, -hy), (x, hy)])
        .chain(along(hy).flat_map(|y| [(-hx, y), (hx, y)]))
        .filter(|(x, y)| {
            plan.nodes
                .iter()
                .all(|n| (n.x_m - x).hypot(n.y_m - y) > 0.3)
        })
        .map(|(x_m, y_m)| RtiNode {
            id,
            x_m,
            y_m,
            z_m: plan.room.sensor_z_m,
        })
        .collect();
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
    let mut tried: Vec<(usize, LayoutPlan)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|t| {
                let places = &places;
                scope.spawn(move || {
                    (t..places.len())
                        .step_by(threads)
                        .map(|i| {
                            let mut nodes = plan.nodes.clone();
                            nodes.push(places[i]);
                            Ok((i, plan_layout(plan.room, &nodes, noise_db)?))
                        })
                        .collect::<Result<Vec<_>, CoreError>>()
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|w| {
                w.join()
                    .map_err(|_| CoreError::Render("layout worker stopped".to_owned()))?
            })
            .collect::<Result<Vec<_>, _>>()
    })?
    .into_iter()
    .flatten()
    .collect();
    // Best first; the earlier place wins a tie, whatever the number of threads.
    tried.sort_by(|a, b| {
        b.1.mean_found()
            .total_cmp(&a.1.mean_found())
            .then(a.0.cmp(&b.0))
    });
    let (i, best) = tried
        .into_iter()
        .next()
        .ok_or_else(|| CoreError::Format("no free place left along the walls".to_owned()))?;
    Ok((places[i], best))
}

/// Place `count` (clamped to `4..=32`) sensor nodes evenly by arc length around a rectangular room perimeter.
#[must_use]
pub fn auto_ring_nodes(room: RtiRoomGeometry, count: usize) -> Vec<RtiNode> {
    let n = count.clamp(4, 32);
    let inset = 0.10_f32;
    let hx = (room.width_m * 0.5 - inset).max(0.5);
    let hy = (room.depth_m * 0.5 - inset).max(0.5);
    let w = 2.0 * hx;
    let d = 2.0 * hy;
    let perim = 2.0 * (w + d);
    (0..n)
        .map(|i| {
            let mut s = (i as f32 / n as f32) * perim;
            let (x_m, y_m) = if s < w {
                (-hx + s, -hy)
            } else {
                s -= w;
                if s < d {
                    (hx, -hy + s)
                } else {
                    s -= d;
                    if s < w {
                        (hx - s, hy)
                    } else {
                        s -= w;
                        (-hx, hy - s.min(d))
                    }
                }
            };
            RtiNode {
                id: i,
                x_m,
                y_m,
                z_m: room.sensor_z_m,
            }
        })
        .collect()
}

/// Single-threaded, WASM-safe perimeter search for one extra node maximizing mean coverage.
pub fn suggest_node_sequential(
    plan: &LayoutPlan,
    noise_db: f32,
    draws: usize,
    step_m: f32,
) -> Result<(RtiNode, LayoutPlan), CoreError> {
    let step = step_m.clamp(0.5, 2.0);
    let (hx, hy) = (plan.room.width_m / 2.0, plan.room.depth_m / 2.0);
    let along = |half: f32| {
        let n = ((half * 2.0) / step).round().max(1.0) as usize;
        (0..n).map(move |i| ((i as f32 + 0.5) / n as f32 * 2.0 - 1.0) * half)
    };
    let id = plan.nodes.iter().map(|n| n.id + 1).max().unwrap_or(0);
    let places: Vec<RtiNode> = along(hx)
        .flat_map(|x| [(x, -hy), (x, hy)])
        .chain(along(hy).flat_map(|y| [(-hx, y), (hx, y)]))
        .filter(|(x, y)| {
            plan.nodes
                .iter()
                .all(|n| (n.x_m - x).hypot(n.y_m - y) > 0.35)
        })
        .map(|(x_m, y_m)| RtiNode {
            id,
            x_m,
            y_m,
            z_m: plan.room.sensor_z_m,
        })
        .collect();
    let mut best: Option<(RtiNode, LayoutPlan)> = None;
    for candidate in places {
        let mut nodes = plan.nodes.clone();
        nodes.push(candidate);
        let tried = plan_layout_with_draws(plan.room, &nodes, noise_db, draws)?;
        if best
            .as_ref()
            .is_none_or(|(_, bp)| tried.mean_found() > bp.mean_found())
        {
            best = Some((candidate, tried));
        }
    }
    best.ok_or_else(|| CoreError::Format("no free place left along the walls".to_owned()))
}

impl LayoutPlan {
    /// Chance to find a person, averaged over the room.
    #[must_use]
    pub fn mean_found(&self) -> f32 {
        self.found.iter().sum::<f32>() / self.found.len() as f32
    }

    /// Share of the room that is clear, partly covered, and blind.
    #[must_use]
    pub fn shares(&self) -> [f32; 3] {
        let mut n = [0u32; 3];
        for f in &self.found {
            n[level(*f)] += 1;
        }
        n.map(|n| n as f32 / self.found.len() as f32)
    }

    /// Text map, seen from above with the largest Y at the top.
    #[must_use]
    pub fn map(&self) -> String {
        let (nx, ny) = self.size;
        // One extra row and column on each side for nodes on the walls.
        let mut rows = vec![vec![' '; nx + 2]; ny + 2];
        for (i, f) in self.found.iter().enumerate() {
            rows[i / nx + 1][i % nx + 1] = ['#', '+', '.'][level(*f)];
        }
        let place = |v: f32, side: f32, n: usize| {
            (((v / side + 0.5) * n as f32).floor() + 1.0).clamp(0.0, n as f32 + 1.0) as usize
        };
        for n in &self.nodes {
            let on_wall = |v: f32, side: f32, cells: usize| {
                if v <= -side / 2.0 + 0.05 {
                    0
                } else if v >= side / 2.0 - 0.05 {
                    cells + 1
                } else {
                    place(v, side, cells)
                }
            };
            let row = on_wall(n.y_m, self.room.depth_m, ny);
            rows[row][on_wall(n.x_m, self.room.width_m, nx)] = 'N';
        }
        let mut s = String::new();
        for row in rows.iter().rev() {
            s.push_str("  ");
            // Two characters per cell, because letters are about twice as tall as wide.
            row.iter().for_each(|c| {
                s.push(*c);
                s.push(if *c == 'N' { ' ' } else { *c });
            });
            s.truncate(s.trim_end().len());
            s.push('\n');
        }
        s
    }
}

fn level(found: f32) -> usize {
    if found >= CLEAR {
        0
    } else if found >= PARTIAL {
        1
    } else {
        2
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn default_nodes(keep: impl Fn(usize) -> bool) -> (RtiRoomGeometry, Vec<RtiNode>) {
        let s = RtiSolver::build_default(RtiRoomGeometry::default()).unwrap();
        let nodes = s.nodes.into_iter().filter(|n| keep(n.id)).collect();
        (s.room, nodes)
    }

    #[test]
    fn nodes_on_one_side_leave_the_other_side_blind() {
        // Only the front wall and the nodes next to it.
        let (room, nodes) = default_nodes(|id| id < 5 || id == 11);
        let plan = plan_layout(room, &nodes, 0.5).unwrap();
        let (nx, ny) = plan.size;
        assert_eq!((nx, ny), (24, 20));
        let mean = |rows: std::ops::Range<usize>| {
            let cells = &plan.found[rows.start * nx..rows.end * nx];
            cells.iter().sum::<f32>() / cells.len() as f32
        };
        assert!(mean(1..6) > 0.4, "front {}", mean(1..6));
        assert!(mean(12..20) < 0.05, "back {}", mean(12..20));
        assert_eq!(plan, plan_layout(room, &nodes, 0.5).unwrap());
        assert!(plan_layout(room, &nodes, 0.0).is_err());
    }

    #[test]
    fn more_nodes_and_less_noise_help() {
        let (room, few) = default_nodes(|id| id < 5 || id == 11);
        let (_, all) = default_nodes(|_| true);
        let few_plan = plan_layout(room, &few, 0.5).unwrap();
        let all_plan = plan_layout(room, &all, 0.5).unwrap();
        assert!(all_plan.mean_found() > few_plan.mean_found() + 0.2);
        let noisy = plan_layout(room, &all, 4.0).unwrap();
        assert!(noisy.mean_found() < all_plan.mean_found());
        let shares = few_plan.shares();
        assert!((shares.iter().sum::<f32>() - 1.0).abs() < 1e-5);
        assert_eq!(few_plan.map().lines().count(), 22);
        assert_eq!(few_plan.map().matches('N').count(), few.len());
    }

    #[test]
    fn the_suggested_node_goes_to_the_blind_side() {
        // A small room keeps the search short.
        let room = RtiRoomGeometry {
            width_m: 2.5,
            depth_m: 2.0,
            partition_y_m: 1.0,
            ..RtiRoomGeometry::default()
        };
        let nodes: Vec<RtiNode> = [(-1.2, -1.0), (-0.4, -1.0), (0.4, -1.0), (1.2, -1.0)]
            .into_iter()
            .enumerate()
            .map(|(id, (x_m, y_m))| RtiNode {
                id,
                x_m,
                y_m,
                z_m: 1.0,
            })
            .collect();
        let plan = plan_layout(room, &nodes, 0.5).unwrap();
        let (node, better) = suggest_node(&plan, 0.5).unwrap();
        assert!(node.y_m > 0.0, "{node:?}");
        assert_eq!(node.id, 4);
        assert!(better.mean_found() > plan.mean_found());
    }

    #[test]
    fn loss_is_strongest_on_the_direct_path() {
        let node = |x_m: f32| RtiNode {
            id: 0,
            x_m,
            y_m: 0.0,
            z_m: 1.0,
        };
        let (a, b) = (node(-2.0), node(2.0));
        assert_eq!(person_loss(&a, &b, (0.0, 0.0)), (16.77, 5.223));
        assert!(person_loss(&a, &b, (0.0, 0.3)).0 < 5.0);
        assert_eq!(person_loss(&a, &b, (0.0, 1.5)).1, 0.0);
    }

    #[test]
    fn auto_ring_and_sequential_suggest_work_without_threads() {
        let room = RtiRoomGeometry {
            width_m: 4.0,
            depth_m: 3.0,
            partition_y_m: 1.5,
            ..RtiRoomGeometry::default()
        };
        let ring = auto_ring_nodes(room, 8);
        assert_eq!(ring.len(), 8);
        assert!(
            ring.iter()
                .all(|n| n.x_m.abs() <= 2.0 && n.y_m.abs() <= 1.5)
        );
        let one_side: Vec<RtiNode> = [(-1.8, -1.4), (-0.6, -1.4), (0.6, -1.4), (1.8, -1.4)]
            .into_iter()
            .enumerate()
            .map(|(id, (x_m, y_m))| RtiNode {
                id,
                x_m,
                y_m,
                z_m: 1.0,
            })
            .collect();
        let plan = plan_layout_with_draws(room, &one_side, 0.5, 4).unwrap();
        let (node, better) = suggest_node_sequential(&plan, 0.5, 4, 1.0).unwrap();
        assert!(node.y_m > 0.0, "{node:?}");
        assert!(better.mean_found() > plan.mean_found());
    }
}
