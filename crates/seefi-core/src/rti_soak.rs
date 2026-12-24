//! Null-room soak and link audit for an ESP32 RTI mesh (HQ-3, Monograph #11 Table 6, Stage 1).
//!
//! Runs in constant memory over an arbitrarily long log and checks the pre-registered gates:
//! packet delivery, reciprocity, and false hotspots in a room that is known to be still.

use std::fmt::Write as _;

use crate::csi_eval::{ConfidenceInterval, garwood_poisson_rate_ci95};
use crate::error::CoreError;
use crate::provenance::SourceKind;
use crate::rti::RtiSolver;
use crate::rti_ingest::{MIN_ONLINE_LINK_FRACTION, RtiLinkPacket, RtiMeshTracker};

/// Required soak duration.
pub const MIN_SOAK_HOURS: f64 = 12.0;
/// Required packet delivery ratio.
pub const MIN_PDR: f64 = 0.98;
/// Maximum median difference between the two directions of a link.
pub const MAX_MEDIAN_RECIPROCITY_DB: f64 = 1.0;
/// Maximum 95% upper bound on false hotspots per hour.
pub const MAX_HOTSPOT_UPPER_PER_HOUR: f64 = 0.31;

/// Expected mesh timing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SoakConfig {
    /// Reports expected per second for each direction of each link.
    pub cycle_hz: f64,
    /// Quiet samples per link used to learn the baseline.
    pub cal_samples: usize,
    /// Age at which a link counts as offline.
    pub stale_timeout_ms: u64,
    /// Stream time between reconstructions.
    pub reconstruct_every_ms: u64,
}

impl Default for SoakConfig {
    fn default() -> Self {
        Self {
            // The starter sketch gives 12 nodes 10 ms each.
            cycle_hz: 1_000.0 / 120.0,
            cal_samples: 50,
            stale_timeout_ms: 2_500,
            reconstruct_every_ms: 1_000,
        }
    }
}

/// Running statistics for one direction of one link.
#[derive(Debug, Clone, Copy, Default)]
struct Direction {
    received: u64,
    missed: u64,
    last_ms: u64,
    sum_rssi: f64,
}

/// Running least-squares sums of RSSI against hours, for drift.
#[derive(Debug, Clone, Copy, Default)]
struct Trend {
    n: f64,
    t: f64,
    y: f64,
    tt: f64,
    ty: f64,
}

impl Trend {
    fn push(&mut self, t: f64, y: f64) {
        self.n += 1.0;
        self.t += t;
        self.y += y;
        self.tt += t * t;
        self.ty += t * y;
    }

    fn slope(&self) -> Option<f64> {
        let den = self.n * self.tt - self.t * self.t;
        (den > 1e-9).then_some((self.n * self.ty - self.t * self.y) / den)
    }
}

/// Delivery of the worst links, for finding a bad node.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DirectionPdr {
    /// Transmitting node ID.
    pub tx: usize,
    /// Receiving node ID.
    pub rx: usize,
    /// Delivered fraction of expected reports.
    pub pdr: f64,
}

/// Result of a null-room soak.
#[derive(Debug, Clone, PartialEq)]
pub struct SoakReport {
    /// Provenance of the log.
    pub source: SourceKind,
    /// Logged duration in hours.
    pub hours: f64,
    /// Median delivery across all link directions.
    pub median_pdr: f64,
    /// Lowest-delivery directions, worst first (at most five).
    pub worst: Vec<DirectionPdr>,
    /// Median absolute difference between the two directions' mean RSSI. `None` if no link
    /// reported both ways.
    pub median_reciprocity_db: Option<f64>,
    /// Largest absolute link drift in dB per hour.
    pub worst_drift_db_per_h: f64,
    /// Separate hotspot appearances while enough links were online.
    pub false_hotspots: u64,
    /// Hours during which hotspots could have been reported.
    pub exposure_hours: f64,
    /// Exact Garwood interval on false hotspots per hour.
    pub hotspot_ci_95: ConfidenceInterval,
    /// Gateway clock restarts.
    pub clock_resets: u64,
    /// Packets naming a link that is not in the room file.
    pub unknown_link_packets: usize,
    /// Gates that were tested and failed.
    pub failures: Vec<String>,
    /// Required evidence that is absent.
    pub missing: Vec<String>,
}

impl SoakReport {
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
            "SEEFI RTI NULL-ROOM SOAK (GATE G6, STAGE 1): {}\n",
            self.status()
        );
        let _ = writeln!(s, "  duration       {:.2} h", self.hours);
        let _ = writeln!(s, "  median PDR     {:.2}%", self.median_pdr * 100.0);
        for w in &self.worst {
            let _ = writeln!(
                s,
                "    {:>2} -> {:<2}     {:.2}%",
                w.tx,
                w.rx,
                w.pdr * 100.0
            );
        }
        match self.median_reciprocity_db {
            Some(db) => {
                let _ = writeln!(s, "  reciprocity    {db:.2} dB median gap");
            }
            None => s.push_str("  reciprocity    n/a\n"),
        }
        let _ = writeln!(s, "  worst drift    {:.2} dB/h", self.worst_drift_db_per_h);
        let _ = writeln!(
            s,
            "  hotspots       {} in {:.2} h (95% CI {:.2}..{:.2}/h)",
            self.false_hotspots,
            self.exposure_hours,
            self.hotspot_ci_95.lower,
            self.hotspot_ci_95.upper
        );
        if self.clock_resets > 0 {
            let _ = writeln!(s, "  gateway clock restarted {} time(s)", self.clock_resets);
        }
        if self.unknown_link_packets > 0 {
            let _ = writeln!(
                s,
                "  {} packet(s) name links missing from the room file",
                self.unknown_link_packets
            );
        }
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
pub struct SoakAuditor {
    cfg: SoakConfig,
    tracker: RtiMeshTracker,
    /// `[a -> b, b -> a]` for each solver link.
    directions: Vec<[Direction; 2]>,
    trends: Vec<Trend>,
    start_ms: Option<u64>,
    now_ms: u64,
    next_reconstruct_ms: u64,
    last_qualified_ms: Option<u64>,
    exposure_ms: u64,
    hotspot_active: bool,
    false_hotspots: u64,
}

impl SoakAuditor {
    /// Create an auditor for one room.
    pub fn new(solver: RtiSolver, cfg: SoakConfig) -> Result<Self, CoreError> {
        if !cfg.cycle_hz.is_finite() || cfg.cycle_hz <= 0.0 || cfg.reconstruct_every_ms == 0 {
            return Err(CoreError::Format(
                "mesh cycle rate and reconstruction interval must be positive".to_owned(),
            ));
        }
        let m = solver.links.len();
        Ok(Self {
            tracker: RtiMeshTracker::new(solver, cfg.cal_samples, cfg.stale_timeout_ms),
            cfg,
            directions: vec![[Direction::default(); 2]; m],
            trends: vec![Trend::default(); m],
            start_ms: None,
            now_ms: 0,
            next_reconstruct_ms: 0,
            last_qualified_ms: None,
            exposure_ms: 0,
            hotspot_active: false,
            false_hotspots: 0,
        })
    }

    /// Reports missed in an interval that ended with a received report.
    fn missed_in(&self, dt_ms: u64) -> u64 {
        let periods = (dt_ms as f64 * self.cfg.cycle_hz / 1_000.0).round() as u64;
        periods.saturating_sub(1)
    }

    /// Account for one packet and reconstruct when due.
    pub fn push(&mut self, mut pkt: RtiLinkPacket) -> Result<(), CoreError> {
        let Some(ts_ms) = self.tracker.place(pkt.ts_ms) else {
            return Ok(());
        };
        pkt.ts_ms = ts_ms;
        let start = *self.start_ms.get_or_insert(pkt.ts_ms);
        self.now_ms = self.now_ms.max(pkt.ts_ms);

        let Some(li) = self.tracker.apply(pkt) else {
            return Ok(());
        };
        let link = self.tracker.solver.links[li];
        let reverse = usize::from(self.tracker.solver.nodes[link.a].id != pkt.tx_id);
        let prev = self.directions[li][reverse];
        // Before the first report, the link was silent from the start of the log.
        let silent_for = if prev.received == 0 {
            pkt.ts_ms.saturating_sub(start) + (1_000.0 / self.cfg.cycle_hz) as u64
        } else {
            pkt.ts_ms.saturating_sub(prev.last_ms)
        };
        let missed = self.missed_in(silent_for);
        let d = &mut self.directions[li][reverse];
        d.missed += missed;
        d.received += 1;
        d.last_ms = pkt.ts_ms;
        d.sum_rssi += f64::from(pkt.rssi_dbm);
        self.trends[li].push(
            pkt.ts_ms.saturating_sub(start) as f64 / 3_600_000.0,
            f64::from(pkt.rssi_dbm),
        );

        if self.now_ms >= self.next_reconstruct_ms {
            self.next_reconstruct_ms = self.now_ms + self.cfg.reconstruct_every_ms;
            self.reconstruct()?;
        }
        Ok(())
    }

    fn reconstruct(&mut self) -> Result<(), CoreError> {
        let total = self.tracker.solver.links.len() as f64;
        let recon = self
            .tracker
            .reconstruct_now(SourceKind::Replay)?
            .filter(|r| r.online_links as f64 >= MIN_ONLINE_LINK_FRACTION * total);
        let Some(recon) = recon else {
            self.last_qualified_ms = None;
            self.hotspot_active = false;
            return Ok(());
        };
        if let Some(prev) = self.last_qualified_ms {
            self.exposure_ms += self.now_ms - prev;
        }
        self.last_qualified_ms = Some(self.now_ms);
        let active = !recon.hotspots.is_empty();
        if active && !self.hotspot_active {
            self.false_hotspots += 1;
        }
        self.hotspot_active = active;
        Ok(())
    }

    /// Finish the audit and apply the gates.
    pub fn finish(self, source: SourceKind) -> Result<SoakReport, CoreError> {
        let start = self
            .start_ms
            .ok_or_else(|| CoreError::Format("the log contains no link packets".to_owned()))?;
        let hours = (self.now_ms - start) as f64 / 3_600_000.0;
        let solver = &self.tracker.solver;

        let mut delivery = Vec::with_capacity(2 * self.directions.len());
        let mut gaps = Vec::new();
        for (link, pair) in solver.links.iter().zip(&self.directions) {
            let ids = [solver.nodes[link.a].id, solver.nodes[link.b].id];
            for (r, d) in pair.iter().enumerate() {
                let tail = if d.received == 0 {
                    1
                } else {
                    // Nothing arrived to end this interval, so allow the final period.
                    self.missed_in(self.now_ms - d.last_ms)
                };
                let expected = d.received + d.missed + tail;
                delivery.push(DirectionPdr {
                    tx: ids[r],
                    rx: ids[1 - r],
                    pdr: d.received as f64 / expected as f64,
                });
            }
            if let [f, b] = pair
                && f.received > 0
                && b.received > 0
            {
                gaps.push((f.sum_rssi / f.received as f64 - b.sum_rssi / b.received as f64).abs());
            }
        }
        delivery.sort_by(|a, b| a.pdr.total_cmp(&b.pdr));
        gaps.sort_by(f64::total_cmp);
        let median_pdr = delivery.get(delivery.len() / 2).map_or(0.0, |d| d.pdr);
        let below = delivery.iter().filter(|d| d.pdr < MIN_PDR).count();
        let median_reciprocity_db = gaps.get(gaps.len() / 2).copied();
        let exposure_hours = self.exposure_ms as f64 / 3_600_000.0;
        let hotspot_ci_95 = garwood_poisson_rate_ci95(self.false_hotspots, exposure_hours);

        let mut failures = Vec::new();
        let mut missing = Vec::new();
        if below > 0 {
            failures.push(format!(
                "{below} of {} link directions delivered under {:.0}%",
                delivery.len(),
                MIN_PDR * 100.0
            ));
        }
        match median_reciprocity_db {
            Some(db) if db > MAX_MEDIAN_RECIPROCITY_DB => failures.push(format!(
                "median reciprocity gap {db:.2} dB exceeds {MAX_MEDIAN_RECIPROCITY_DB:.1} dB"
            )),
            Some(_) => {}
            None => missing.push("no link reported in both directions".to_owned()),
        }
        if hours < MIN_SOAK_HOURS {
            missing.push(format!("{hours:.2} h logged (need {MIN_SOAK_HOURS:.0} h)"));
        } else if hotspot_ci_95.upper > MAX_HOTSPOT_UPPER_PER_HOUR {
            failures.push(format!(
                "false hotspots: 95% upper bound {:.2}/h exceeds {MAX_HOTSPOT_UPPER_PER_HOUR}/h",
                hotspot_ci_95.upper
            ));
        }

        Ok(SoakReport {
            source,
            hours,
            median_pdr,
            worst: delivery.into_iter().take(5).collect(),
            median_reciprocity_db,
            worst_drift_db_per_h: self
                .trends
                .iter()
                .filter_map(Trend::slope)
                .fold(0.0, |m, s| m.max(s.abs())),
            false_hotspots: self.false_hotspots,
            exposure_hours,
            hotspot_ci_95,
            clock_resets: self.tracker.clock_resets(),
            unknown_link_packets: self.tracker.unknown_link_packets,
            failures,
            missing,
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::rti::RtiRoomGeometry;

    /// `seconds` of a still room at 10 Hz. `keep(cycle, tx, rx)` decides delivery.
    fn soak(seconds: u64, keep: impl Fn(u64, usize, usize) -> bool) -> SoakReport {
        let solver = RtiSolver::build_default(RtiRoomGeometry::default()).unwrap();
        let ids: Vec<usize> = solver.nodes.iter().map(|n| n.id).collect();
        let cfg = SoakConfig {
            cycle_hz: 10.0,
            cal_samples: 5,
            ..SoakConfig::default()
        };
        let mut a = SoakAuditor::new(solver, cfg).unwrap();
        for cycle in 0..seconds * 10 {
            for &tx in &ids {
                for &rx in ids.iter().filter(|&&rx| rx != tx && keep(cycle, tx, rx)) {
                    a.push(RtiLinkPacket {
                        ts_ms: 5_000 + cycle * 100,
                        tx_id: tx,
                        rx_id: rx,
                        rssi_dbm: if tx < rx { -60.0 } else { -60.5 },
                    })
                    .unwrap();
                }
            }
        }
        a.finish(SourceKind::Live).unwrap()
    }

    #[test]
    fn a_clean_short_soak_is_incomplete_not_passed() {
        let r = soak(20, |_, _, _| true);
        assert_eq!(r.status(), "INCOMPLETE");
        assert!(r.failures.is_empty(), "{:?}", r.failures);
        assert!((r.median_pdr - 1.0).abs() < 1e-9);
        assert!((r.median_reciprocity_db.unwrap() - 0.5).abs() < 1e-6);
        assert_eq!(r.false_hotspots, 0);
    }

    #[test]
    fn lost_reports_are_counted_against_the_right_direction() {
        // Node 3 -> 7 loses every fourth report, including the first and last.
        let r = soak(20, |c, tx, rx| !(tx == 3 && rx == 7 && c % 4 == 0));
        assert_eq!((r.worst[0].tx, r.worst[0].rx), (3, 7));
        assert!((r.worst[0].pdr - 0.75).abs() < 0.01, "{}", r.worst[0].pdr);
        assert!((r.worst[1].pdr - 1.0).abs() < 1e-9);
        assert_eq!(r.status(), "UNQUALIFIED");
    }

    #[test]
    fn a_silent_link_has_zero_delivery_and_offline_time_is_not_exposure() {
        let r = soak(20, |_, tx, rx| tx != 0 && rx != 0);
        assert_eq!(r.worst[0].pdr, 0.0);
        // Half the nodes go silent after 5 s: too few links remain to claim a quiet room.
        let r = soak(20, |c, tx, rx| c < 50 || (tx < 6 && rx < 6));
        assert!(r.exposure_hours * 3_600.0 < 9.0, "{}", r.exposure_hours);
    }

    #[test]
    fn a_garbled_time_does_not_turn_minutes_into_a_day() {
        let solver = RtiSolver::build_default(RtiRoomGeometry::default()).unwrap();
        let mut a = SoakAuditor::new(solver, SoakConfig::default()).unwrap();
        for ts_ms in [50_000, 60_000, 90_000_000, 61_000] {
            a.push(RtiLinkPacket {
                ts_ms,
                tx_id: 0,
                rx_id: 1,
                rssi_dbm: -60.0,
            })
            .unwrap();
        }
        let r = a.finish(SourceKind::Live).unwrap();
        assert!((r.hours * 3_600.0 - 11.0).abs() < 1e-6);
    }

    #[test]
    fn a_gateway_restart_does_not_rewind_or_inflate_the_clock() {
        let solver = RtiSolver::build_default(RtiRoomGeometry::default()).unwrap();
        let mut a = SoakAuditor::new(solver, SoakConfig::default()).unwrap();
        for ts_ms in [50_000, 60_000, 10, 1_010] {
            a.push(RtiLinkPacket {
                ts_ms,
                tx_id: 0,
                rx_id: 1,
                rssi_dbm: -60.0,
            })
            .unwrap();
        }
        let r = a.finish(SourceKind::Live).unwrap();
        assert_eq!(r.clock_resets, 1);
        assert!((r.hours * 3_600.0 - 11.0).abs() < 1e-6);
    }
}
