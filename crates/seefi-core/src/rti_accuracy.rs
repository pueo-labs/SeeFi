//! Position accuracy and uncertainty-ring calibration for an ESP32 RTI mesh (HQ-3, Monograph #11
//! Table 6, Stages 2 and 3).
//!
//! A target of known position is compared with the strongest hotspot at each ground-truth time.
//! Frames with no hotspot stay in the coverage denominator, so a blind mesh cannot look accurate.

use std::fmt::Write as _;

use crate::csi_eval::{ConfidenceInterval, clopper_pearson_ci95};
use crate::error::CoreError;
use crate::provenance::SourceKind;
use crate::rti::{RtiReconstruction, RtiSolver, SyntheticScatterer};
use crate::rti_ingest::{MIN_ONLINE_LINK_FRACTION, RtiLinkPacket, RtiMeshTracker};

/// Maximum open-room root-mean-square position error.
pub const MAX_OPEN_RMSE_M: f64 = 0.35;
/// Accepted share of true positions inside the reported 90% ring.
pub const RING_COVERAGE_BAND: (f64, f64) = (0.82, 0.96);
/// Fewest ground-truth points that can support a verdict.
pub const MIN_TRUTH_POINTS: usize = 50;

/// Known target position at one instant of the gateway clock.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TruthPoint {
    /// Gateway time in milliseconds.
    pub ts_ms: u64,
    /// True X in meters.
    pub x_m: f64,
    /// True Y in meters.
    pub y_m: f64,
}

/// Parse `ts_ms,x_m,y_m` rows in time order. Blank lines, `#` comments and the header are skipped.
pub fn parse_truth_csv(text: &str) -> Result<Vec<TruthPoint>, CoreError> {
    let mut out: Vec<TruthPoint> = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') || line.starts_with("ts_ms") {
            continue;
        }
        let cols: Vec<&str> = line.split(',').map(str::trim).collect();
        let point = match cols.as_slice() {
            [t, x, y] => t.parse().ok().zip(x.parse().ok()).zip(y.parse().ok()),
            _ => None,
        }
        .map(|((ts_ms, x_m), y_m)| TruthPoint { ts_ms, x_m, y_m })
        .filter(|p| p.x_m.is_finite() && p.y_m.is_finite())
        .ok_or_else(|| CoreError::Format(format!("expected ts_ms,x_m,y_m but got '{line}'")))?;
        if out.last().is_some_and(|prev| prev.ts_ms >= point.ts_ms) {
            return Err(CoreError::Format(
                "ground-truth times must increase from row to row".to_owned(),
            ));
        }
        out.push(point);
    }
    if out.is_empty() {
        return Err(CoreError::Format("no ground-truth points".to_owned()));
    }
    Ok(out)
}

/// What the solver reported at one ground-truth time.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Outcome {
    /// Too few links, or no baseline yet.
    Unavailable,
    /// Enough links, but nothing crossed the detection threshold.
    Missed,
    /// Distance to the strongest hotspot, its 90% ring, and how many other hotspots appeared.
    Seen {
        error_m: f64,
        ring_m: f64,
        extra: usize,
    },
}

fn compare(recon: Option<&RtiReconstruction>, total_links: usize, p: &TruthPoint) -> Outcome {
    let Some(r) =
        recon.filter(|r| r.online_links as f64 >= MIN_ONLINE_LINK_FRACTION * total_links as f64)
    else {
        return Outcome::Unavailable;
    };
    let strongest = r
        .hotspots
        .iter()
        .max_by(|a, b| a.peak_attenuation.total_cmp(&b.peak_attenuation));
    strongest.map_or(Outcome::Missed, |h| Outcome::Seen {
        error_m: (f64::from(h.x_m) - p.x_m).hypot(f64::from(h.y_m) - p.y_m),
        ring_m: f64::from(h.uncertainty_radius_m),
        extra: r.hotspots.len() - 1,
    })
}

/// Accuracy over one side of the partition.
#[derive(Debug, Clone, PartialEq)]
pub struct AccuracyGroup {
    /// Points with enough links online.
    pub scored: usize,
    /// Scored points with no hotspot at all.
    pub missed: usize,
    /// Root-mean-square error over detected points, in meters.
    pub rmse_m: f64,
    /// 90th-percentile error over detected points, in meters.
    pub p90_m: f64,
    /// Median reported ring radius, in meters.
    pub median_ring_m: f64,
    /// Scored points whose true position lay inside the reported ring.
    pub covered: usize,
    /// Exact binomial interval on coverage. It assumes independent points.
    pub coverage_ci_95: ConfidenceInterval,
    /// Detected points that also showed a second hotspot.
    pub ghosts: usize,
}

impl AccuracyGroup {
    fn new<'a>(outcomes: impl Iterator<Item = &'a Outcome>) -> Self {
        let (mut errors, mut rings) = (Vec::new(), Vec::new());
        let (mut missed, mut covered, mut ghosts) = (0, 0, 0);
        for o in outcomes {
            match *o {
                Outcome::Unavailable => {}
                Outcome::Missed => missed += 1,
                Outcome::Seen {
                    error_m,
                    ring_m,
                    extra,
                } => {
                    covered += usize::from(error_m <= ring_m);
                    ghosts += usize::from(extra > 0);
                    errors.push(error_m);
                    rings.push(ring_m);
                }
            }
        }
        errors.sort_by(f64::total_cmp);
        rings.sort_by(f64::total_cmp);
        let scored = errors.len() + missed;
        let n = errors.len().max(1) as f64;
        let p90 = (errors.len() * 9).div_ceil(10).saturating_sub(1);
        Self {
            scored,
            missed,
            rmse_m: (errors.iter().map(|e| e * e).sum::<f64>() / n).sqrt(),
            p90_m: errors.get(p90).copied().unwrap_or(0.0),
            median_ring_m: rings.get(rings.len() / 2).copied().unwrap_or(0.0),
            covered,
            coverage_ci_95: clopper_pearson_ci95(covered as u64, scored as u64),
            ghosts,
        }
    }

    /// Share of scored points inside the ring.
    #[must_use]
    pub fn coverage(&self) -> f64 {
        self.covered as f64 / self.scored.max(1) as f64
    }

    fn write(&self, s: &mut String, name: &str) {
        let _ = writeln!(
            s,
            "  {name}: {} point(s), {} missed",
            self.scored, self.missed
        );
        if self.scored == self.missed {
            return;
        }
        let _ = writeln!(
            s,
            "    error          RMSE {:.2} m, 90th percentile {:.2} m",
            self.rmse_m, self.p90_m
        );
        let _ = writeln!(
            s,
            "    90% ring       covers {:.1}% (95% CI {:.1}..{:.1}%), median radius {:.2} m",
            self.coverage() * 100.0,
            self.coverage_ci_95.lower * 100.0,
            self.coverage_ci_95.upper * 100.0,
            self.median_ring_m
        );
        let _ = writeln!(s, "    second hotspot in {} point(s)", self.ghosts);
    }
}

/// Result of an accuracy audit.
#[derive(Debug, Clone, PartialEq)]
pub struct AccuracyReport {
    /// Provenance of the mesh log.
    pub source: SourceKind,
    /// Points in front of the partition.
    pub open: AccuracyGroup,
    /// Points behind it. The protocol publishes these without a pass limit.
    pub behind_wall: AccuracyGroup,
    /// Points where the mesh was unavailable.
    pub unavailable: usize,
    /// Gates that were tested and failed.
    pub failures: Vec<String>,
    /// Required evidence that is absent.
    pub missing: Vec<String>,
}

impl AccuracyReport {
    fn new(source: SourceKind, partition_y_m: f64, points: &[(TruthPoint, Outcome)]) -> Self {
        let side = |behind: bool| {
            points
                .iter()
                .filter(move |(p, _)| (p.y_m > partition_y_m) == behind)
                .map(|(_, o)| o)
        };
        let open = AccuracyGroup::new(side(false));
        let mut failures = Vec::new();
        let mut missing = Vec::new();
        if open.scored < MIN_TRUTH_POINTS {
            missing.push(format!(
                "{} open-room points scored (need {MIN_TRUTH_POINTS})",
                open.scored
            ));
        } else {
            if open.missed == open.scored {
                failures.push("the target was never detected in the open room".to_owned());
            } else if open.rmse_m > MAX_OPEN_RMSE_M {
                failures.push(format!(
                    "open-room RMSE {:.2} m exceeds {MAX_OPEN_RMSE_M} m",
                    open.rmse_m
                ));
            }
            let (lo, hi) = RING_COVERAGE_BAND;
            if !(lo..=hi).contains(&open.coverage()) {
                failures.push(format!(
                    "90% ring covers {:.1}%, outside {:.0}..{:.0}%",
                    open.coverage() * 100.0,
                    lo * 100.0,
                    hi * 100.0
                ));
            }
        }
        Self {
            source,
            open,
            behind_wall: AccuracyGroup::new(side(true)),
            unavailable: points
                .iter()
                .filter(|(_, o)| *o == Outcome::Unavailable)
                .count(),
            failures,
            missing,
        }
    }

    /// Overall wording. Only a live log can pass.
    #[must_use]
    pub fn status(&self) -> &'static str {
        if self.source != SourceKind::Live {
            "REHEARSAL ONLY"
        } else if !self.failures.is_empty() {
            "UNQUALIFIED"
        } else if !self.missing.is_empty() {
            "INCOMPLETE"
        } else {
            "GATES PASSED"
        }
    }

    /// Format the audit as text.
    #[must_use]
    pub fn format_text(&self) -> String {
        let mut s = format!(
            "SEEFI RTI POSITION ACCURACY (GATE G6, STAGES 2-3): {}\n",
            self.status()
        );
        self.open.write(&mut s, "open room");
        self.behind_wall.write(&mut s, "behind the partition");
        let _ = writeln!(s, "  unavailable at {} point(s)", self.unavailable);
        for f in &self.failures {
            let _ = writeln!(s, "  FAIL     {f}");
        }
        for m in &self.missing {
            let _ = writeln!(s, "  MISSING  {m}");
        }
        s
    }
}

/// Streaming auditor. Feed it every packet in log order.
pub struct AccuracyAuditor {
    tracker: RtiMeshTracker,
    truth: Vec<TruthPoint>,
    points: Vec<(TruthPoint, Outcome)>,
    now_ms: u64,
}

impl AccuracyAuditor {
    /// Create an auditor. The log must begin with a still room so the baseline can be learned.
    #[must_use]
    pub fn new(solver: RtiSolver, truth: Vec<TruthPoint>, cal_samples: usize) -> Self {
        Self {
            tracker: RtiMeshTracker::new(solver, cal_samples, 2_500),
            points: Vec::with_capacity(truth.len()),
            truth,
            now_ms: 0,
        }
    }

    /// Apply one packet, first scoring every ground-truth time that precedes it.
    pub fn push(&mut self, mut pkt: RtiLinkPacket) -> Result<(), CoreError> {
        let Some(ts_ms) = self.tracker.place(pkt.ts_ms) else {
            return Ok(());
        };
        pkt.ts_ms = ts_ms;
        if self.tracker.clock_resets() > 0 {
            return Err(CoreError::Format(
                "the gateway clock restarted, so ground truth no longer lines up with the log"
                    .to_owned(),
            ));
        }
        while let Some(&p) = self
            .truth
            .get(self.points.len())
            .filter(|p| p.ts_ms < pkt.ts_ms)
        {
            self.score(p)?;
        }
        self.now_ms = self.now_ms.max(pkt.ts_ms);
        self.tracker.apply(pkt);
        Ok(())
    }

    fn score(&mut self, p: TruthPoint) -> Result<(), CoreError> {
        // A log that had already gone quiet says nothing about where the target was.
        let stale = p.ts_ms > self.now_ms + self.tracker.stale_timeout_ms;
        let recon = if stale {
            None
        } else {
            self.tracker.reconstruct_now(SourceKind::Replay)?
        };
        let total = self.tracker.solver.links.len();
        self.points.push((p, compare(recon.as_ref(), total, &p)));
        Ok(())
    }

    /// Score the remaining points and apply the gates.
    pub fn finish(mut self, source: SourceKind) -> Result<AccuracyReport, CoreError> {
        while let Some(&p) = self.truth.get(self.points.len()) {
            self.score(p)?;
        }
        let wall = f64::from(self.tracker.solver.room.partition_y_m);
        Ok(AccuracyReport::new(source, wall, &self.points))
    }
}

/// Audit the solver's own uncertainty ring on simulated targets.
///
/// Each target is a 10 cm cylinder on a grid that does not line up with the image pixels. The
/// simulator and the solver share one forward model, so this is an upper bound on real accuracy.
pub fn simulate_accuracy(
    solver: &RtiSolver,
    noise_db: f32,
    noise_aware: bool,
) -> Result<AccuracyReport, CoreError> {
    simulate(solver, noise_db, noise_aware, (17, 14))
}

fn simulate(
    solver: &RtiSolver,
    noise_db: f32,
    noise_aware: bool,
    (nx, ny): (u32, u32),
) -> Result<AccuracyReport, CoreError> {
    let (w, d) = (solver.room.width_m, solver.room.depth_m);
    let mut points = Vec::new();
    for iy in 0..ny {
        for ix in 0..nx {
            // Stay 0.4 m from the walls, where the nodes stand.
            let x = -w / 2.0 + 0.4 + (w - 0.8) * ix as f32 / (nx - 1) as f32;
            let y = -d / 2.0 + 0.4 + (d - 0.8) * iy as f32 / (ny - 1) as f32;
            let target = SyntheticScatterer {
                x_m: x,
                y_m: y,
                radius_m: 0.10,
                attenuation_db_per_m: 22.0,
                behind_wall: y > solver.room.partition_y_m,
            };
            let seed = 0xACC0_0000 + iy * nx + ix;
            let deltas = solver.simulate_link_deltas(&[target], noise_db, seed.into());
            let observed: Vec<_> = deltas.into_iter().map(Some).collect();
            // The simulator gives wall-crossing links 35% more noise.
            let std: Vec<f32> = solver
                .links
                .iter()
                .map(|l| noise_db * if l.crosses_wall { 1.35 } else { 1.0 })
                .collect();
            let recon = if noise_aware {
                solver.reconstruct_with_noise(SourceKind::Synthetic, &observed, &std)?
            } else {
                solver.reconstruct_masked(SourceKind::Synthetic, &observed)?
            };
            let p = TruthPoint {
                ts_ms: 0,
                x_m: x.into(),
                y_m: y.into(),
            };
            points.push((p, compare(Some(&recon), solver.links.len(), &p)));
        }
    }
    Ok(AccuracyReport::new(
        SourceKind::Synthetic,
        solver.room.partition_y_m.into(),
        &points,
    ))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::rti::RtiRoomGeometry;

    fn solver() -> RtiSolver {
        RtiSolver::build_default(RtiRoomGeometry::default()).unwrap()
    }

    #[test]
    fn known_noise_removes_false_hotspots_that_the_nominal_threshold_accepts() {
        let s = solver();
        let nominal = simulate(&s, 1.0, false, (6, 5)).unwrap();
        assert!(nominal.open.ghosts > nominal.open.scored / 2);
        let aware = simulate(&s, 1.0, true, (6, 5)).unwrap();
        assert_eq!(aware.open.ghosts + aware.behind_wall.ghosts, 0);
        // At 1.0 dB noise per-pixel CFAR recovers more single-reading targets without ghosts,
        // while at heavier noise (1.8 dB) single reports still miss most points and are counted.
        let high_noise = simulate(&s, 1.8, true, (6, 5)).unwrap();
        assert_eq!(high_noise.open.ghosts + high_noise.behind_wall.ghosts, 0);
        assert!(high_noise.open.missed > high_noise.open.scored / 2);
        assert!(aware.open.missed < high_noise.open.missed);
    }

    #[test]
    fn low_noise_targets_are_found_inside_their_rings() {
        let r = simulate(&solver(), 0.29, true, (6, 5)).unwrap();
        assert_eq!(r.open.missed, 0);
        assert!(r.open.rmse_m < 0.2, "{}", r.open.rmse_m);
        // The nominal ring is wide here, because the simulator has no model error to cover.
        assert!(r.open.coverage() > 0.95, "{}", r.open.coverage());
        assert_eq!(r.status(), "REHEARSAL ONLY");
    }

    /// A still room, then a target standing at each truth point for two seconds.
    /// Reports are rounded to whole dB with 1 dB of noise, as an ESP32 delivers them.
    fn walk(source: SourceKind, silent_nodes: usize) -> AccuracyReport {
        let s = solver();
        let spots = [(-1.2, -1.4), (0.0, -1.0), (1.3, -1.6), (0.4, 1.4)];
        let truth: Vec<TruthPoint> = (0..)
            .zip(spots)
            .map(|(i, (x_m, y_m))| TruthPoint {
                ts_ms: 10_000 + 2_000 * (i + 1),
                x_m,
                y_m,
            })
            .collect();
        let mut a = AccuracyAuditor::new(s.clone(), truth, 50);
        for t in 0..190u64 {
            let ts_ms = t * 100;
            let target = ts_ms.checked_sub(10_001).map(|dt| {
                let (x, y) = spots[(dt / 2_000).min(3) as usize];
                SyntheticScatterer {
                    x_m: x as f32,
                    y_m: y as f32,
                    radius_m: 0.10,
                    attenuation_db_per_m: 22.0,
                    behind_wall: y > 0.15,
                }
            });
            let deltas = s.simulate_link_deltas(target.as_slice(), 1.0, t);
            for (link, delta) in s.links.iter().zip(deltas) {
                if ts_ms > 9_000 && link.a < silent_nodes {
                    continue;
                }
                a.push(RtiLinkPacket {
                    ts_ms,
                    tx_id: s.nodes[link.a].id,
                    rx_id: s.nodes[link.b].id,
                    rssi_dbm: (-60.0 - delta).round(),
                })
                .unwrap();
            }
        }
        a.finish(source).unwrap()
    }

    #[test]
    fn averaging_recovers_a_target_from_noisy_whole_db_reports() {
        let r = walk(SourceKind::Live, 0);
        assert_eq!((r.open.scored, r.behind_wall.scored), (3, 1));
        assert_eq!((r.open.missed, r.open.ghosts), (0, 0));
        assert!(r.open.rmse_m < 0.35, "{}", r.open.rmse_m);
        // Three points can never qualify a mesh.
        assert_eq!(r.status(), "INCOMPLETE");
    }

    #[test]
    fn a_mesh_with_too_few_links_is_unavailable_not_accurate() {
        let r = walk(SourceKind::Live, 5);
        assert_eq!((r.unavailable, r.open.scored), (4, 0));
    }

    #[test]
    fn truth_must_be_ordered_and_a_restarted_clock_is_refused() {
        assert_eq!(
            parse_truth_csv("ts_ms,x_m,y_m\n5,1,2\n9,1,2\n")
                .unwrap()
                .len(),
            2
        );
        for bad in ["9,1,2\n5,1,2", "5,1", "5,1,nan", ""] {
            assert!(parse_truth_csv(bad).is_err(), "{bad}");
        }
        let truth = parse_truth_csv("5,1,2").unwrap();
        let mut a = AccuracyAuditor::new(solver(), truth, 5);
        let pkt = |ts_ms| RtiLinkPacket {
            ts_ms,
            tx_id: 0,
            rx_id: 1,
            rssi_dbm: -60.0,
        };
        a.push(pkt(60_000)).unwrap();
        // One odd time may be a garbled line. A second one means a restart.
        a.push(pkt(10)).unwrap();
        assert!(a.push(pkt(20)).is_err());
    }
}
