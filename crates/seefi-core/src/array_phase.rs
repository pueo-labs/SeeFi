//! Phase-drift audit for a coherent receiver array on its shared noise source (HQ-4).
//!
//! Between two recalibrations a channel's phase must stay put, or MUSIC bearings shift. The audit
//! asks how far any channel moves, relative to channel 0, within one recalibration interval.

use std::collections::VecDeque;
use std::fmt::Write as _;

use crate::error::CoreError;
use crate::provenance::SourceKind;

/// Largest tolerated movement between recalibrations. Monograph #12 Section 5.1 puts the bearing
/// error at about 1.2 degrees for 5 degrees of channel phase error on a five-element array.
pub const MAX_DRIFT_DEG: f64 = 5.0;
/// Shortest log that can support a verdict.
pub const MIN_HOURS: f64 = 1.0;
/// A step this large between neighboring rows cannot be told apart from phase wrapping.
const MAX_STEP_DEG: f64 = 90.0;

/// Behavior of one channel relative to channel 0.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChannelDrift {
    /// Channel number, from 1.
    pub channel: usize,
    /// Largest movement within one recalibration interval, in degrees.
    pub worst_deg: f64,
    /// Movement from the first row to the last, in degrees.
    pub total_deg: f64,
}

/// Result of a phase-drift audit.
#[derive(Debug, Clone, PartialEq)]
pub struct PhaseReport {
    /// Provenance of the log.
    pub source: SourceKind,
    /// Logged duration in hours.
    pub hours: f64,
    /// Rows used.
    pub rows: usize,
    /// Recalibration interval in minutes.
    pub recal_min: f64,
    /// One entry per channel after channel 0.
    pub channels: Vec<ChannelDrift>,
    /// Gates that were tested and failed.
    pub failures: Vec<String>,
    /// Required evidence that is absent.
    pub missing: Vec<String>,
}

fn wrap_deg(d: f64) -> f64 {
    (d + 180.0).rem_euclid(360.0) - 180.0
}

/// Audit rows of `unix_ms,phase0_deg,phase1_deg,...`, recorded with the noise source switched in.
pub fn audit_phase_csv(
    text: &str,
    source: SourceKind,
    recal_min: f64,
) -> Result<PhaseReport, CoreError> {
    if !recal_min.is_finite() || recal_min <= 0.0 {
        return Err(CoreError::Format(
            "the recalibration interval must be positive".to_owned(),
        ));
    }
    // (time in ms, unwrapped phase of each channel relative to channel 0)
    let mut rows: Vec<(u64, Vec<f64>)> = Vec::new();
    let (mut ambiguous, mut longest_gap_ms) = (0usize, 0u64);
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') || line.starts_with("unix_ms") {
            continue;
        }
        let bad = || CoreError::Format(format!("expected unix_ms,phase0,phase1,... in '{line}'"));
        let (t, phases) = line.split_once(',').ok_or_else(bad)?;
        let t: u64 = t.trim().parse().map_err(|_| bad())?;
        let phases = phases
            .split(',')
            .map(|p| p.trim().parse::<f64>().ok().filter(|v| v.is_finite()))
            .collect::<Option<Vec<_>>>()
            .filter(|p| p.len() >= 2)
            .ok_or_else(bad)?;
        let mut relative: Vec<f64> = phases[1..]
            .iter()
            .map(|p| wrap_deg(p - phases[0]))
            .collect();
        if let Some((prev_t, prev)) = rows.last() {
            if prev.len() != relative.len() || t <= *prev_t {
                return Err(CoreError::Format(
                    "rows need one channel count and increasing times".to_owned(),
                ));
            }
            longest_gap_ms = longest_gap_ms.max(t - prev_t);
            for (now, before) in relative.iter_mut().zip(prev) {
                let step = wrap_deg(*now - before);
                ambiguous += usize::from(step.abs() > MAX_STEP_DEG);
                *now = before + step;
            }
        }
        rows.push((t, relative));
    }
    let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
        return Err(CoreError::Format("the phase log has no rows".to_owned()));
    };
    let window_ms = (recal_min * 60_000.0) as u64;
    let channels: Vec<ChannelDrift> = (0..first.1.len())
        .map(|c| ChannelDrift {
            channel: c + 1,
            worst_deg: worst_range(rows.iter().map(|(t, p)| (*t, p[c])), window_ms),
            total_deg: last.1[c] - first.1[c],
        })
        .collect();

    let hours = (last.0 - first.0) as f64 / 3_600_000.0;
    let mut failures = Vec::new();
    let mut missing = Vec::new();
    for c in channels.iter().filter(|c| c.worst_deg > MAX_DRIFT_DEG) {
        failures.push(format!(
            "channel {} moved {:.1} deg within {recal_min} min (limit {MAX_DRIFT_DEG:.0})",
            c.channel, c.worst_deg
        ));
    }
    if ambiguous > 0 {
        failures.push(format!(
            "{ambiguous} step(s) over {MAX_STEP_DEG:.0} deg between rows: retune, slip or wrap"
        ));
    }
    if hours < MIN_HOURS {
        missing.push(format!("{hours:.2} h logged (need {MIN_HOURS:.0} h)"));
    }
    if longest_gap_ms * 4 > window_ms {
        missing.push(format!(
            "a {:.0} s gap between rows is too long to follow drift within {recal_min} min",
            longest_gap_ms as f64 / 1_000.0
        ));
    }
    Ok(PhaseReport {
        source,
        hours,
        rows: rows.len(),
        recal_min,
        channels,
        failures,
        missing,
    })
}

/// Largest max-minus-min within any window of `window_ms`, in linear time.
fn worst_range(samples: impl Iterator<Item = (u64, f64)>, window_ms: u64) -> f64 {
    let (mut highs, mut lows) = (VecDeque::new(), VecDeque::new());
    let mut worst = 0.0_f64;
    for (t, v) in samples {
        while highs.back().is_some_and(|&(_, h)| h <= v) {
            highs.pop_back();
        }
        while lows.back().is_some_and(|&(_, l)| l >= v) {
            lows.pop_back();
        }
        highs.push_back((t, v));
        lows.push_back((t, v));
        for q in [&mut highs, &mut lows] {
            while q.front().is_some_and(|&(old, _)| old + window_ms < t) {
                q.pop_front();
            }
        }
        if let (Some(h), Some(l)) = (highs.front(), lows.front()) {
            worst = worst.max(h.1 - l.1);
        }
    }
    worst
}

impl PhaseReport {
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
        let mut s = format!("SEEFI ARRAY PHASE DRIFT (GATE G7): {}\n", self.status());
        let _ = writeln!(
            s,
            "  duration       {:.2} h, {} rows",
            self.hours, self.rows
        );
        for c in &self.channels {
            let _ = writeln!(
                s,
                "  channel {:<2}     worst {:.2} deg in {} min, {:+.2} deg overall",
                c.channel, c.worst_deg, self.recal_min, c.total_deg
            );
        }
        for f in &self.failures {
            let _ = writeln!(s, "  FAIL     {f}");
        }
        for m in &self.missing {
            let _ = writeln!(s, "  MISSING  {m}");
        }
        s.push_str("  Phase stability alone does not show that bearings are right.\n");
        s
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    /// Ninety minutes at one row per 10 s. Channel 0 spins freely; the others follow it.
    fn log(offset: impl Fn(usize, f64) -> f64) -> String {
        let mut s = String::from("unix_ms,ch0,ch1,ch2\n");
        for i in 0..540u64 {
            let min = i as f64 / 6.0;
            let base = 37.0 * min;
            let row: Vec<String> = [0.0, 170.0 + offset(1, min), -60.0 + offset(2, min)]
                .iter()
                .map(|p| format!("{:.4}", wrap_deg(base + p)))
                .collect();
            let _ = writeln!(s, "{},{}", 1_000 + i * 10_000, row.join(","));
        }
        s
    }

    #[test]
    fn slow_drift_passes_across_a_phase_wrap_and_fast_drift_fails() {
        // Channel 1 starts at 170 and drifts 0.2 deg/min, crossing +180.
        let slow = log(|c, min| if c == 1 { 0.2 * min } else { 0.0 });
        let r = audit_phase_csv(&slow, SourceKind::Live, 10.0).unwrap();
        assert_eq!(r.status(), "GATES PASSED", "{r:?}");
        assert!((r.channels[0].worst_deg - 2.0).abs() < 1e-3);
        assert!((r.channels[0].total_deg - 0.2 * 539.0 / 6.0).abs() < 1e-3);
        assert!(r.channels[1].worst_deg < 1e-3);
        // The same log fails when recalibration is too rare.
        let r = audit_phase_csv(&slow, SourceKind::Live, 60.0).unwrap();
        assert_eq!(r.status(), "UNQUALIFIED");
        let r = audit_phase_csv(&slow, SourceKind::Replay, 10.0).unwrap();
        assert_eq!(r.status(), "REHEARSAL ONLY");
    }

    #[test]
    fn a_retune_jump_and_a_short_or_sparse_log_are_reported() {
        let jump = log(|c, min| if c == 2 && min > 40.0 { 120.0 } else { 0.0 });
        let r = audit_phase_csv(&jump, SourceKind::Live, 10.0).unwrap();
        assert_eq!(r.failures.len(), 2, "{:?}", r.failures);
        let short = "1000,0,10\n601000,0,10\n";
        let r = audit_phase_csv(short, SourceKind::Live, 10.0).unwrap();
        assert_eq!((r.status(), r.missing.len()), ("INCOMPLETE", 2));
        for bad in ["", "1,2", "5,0,1\n4,0,1", "1,0,1\n2,0,1,2", "1,0,x"] {
            assert!(
                audit_phase_csv(bad, SourceKind::Live, 10.0).is_err(),
                "{bad}"
            );
        }
    }
}
