//! Whole-session / cross-day CSI holdout evaluator with exact statistical confidence intervals.
//!
//! Enforces Issue #1 methodological discipline:
//! - Refuses frame-level splitting by construction: calibration runs exclusively on `day1`
//!   sessions and evaluation runs blindly on strictly disjoint `day2+` sessions.
//! - Computes exact **Garwood (1936) 95% Poisson CIs** for False Alarms per Hour (FAR/hr),
//!   exact **Clopper–Pearson (1934) 95% Binomial CIs** for Miss Rate (FNR), median/p95
//!   detection delay (`ARL_1`), cause-decomposed abstention rate (`R_abstain`), and
//!   **Spillover Rejection Ratio (`SRR_dB`)** qualification gates.
//! - Strictly zero external crates (pure-Rust Lanczos `ln_gamma`, regularized incomplete
//!   gamma/beta functions, and bracketed bisection).

use std::fmt::Write as _;

use crate::csi::{AbstainReason, MotionVerdict};
use crate::csi_detectors::{
    BaselineKind, FrozenBaseline, WindowVerdict, calibrate_and_freeze, score_session,
};
use crate::csi_frame::{CsiSession, CsiSessionLabel};
use crate::error::CoreError;
use crate::palette::tokens;

/// Exact 95% two-sided confidence interval `[lower, upper]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ConfidenceInterval {
    /// Lower 95% bound.
    pub lower: f64,
    /// Upper 95% bound.
    pub upper: f64,
}

/// Complete cross-day blind evaluation metrics for one frozen baseline detector.
#[derive(Debug, Clone, PartialEq)]
pub struct BaselineEvalReport {
    /// Baseline detector family.
    pub kind: BaselineKind,
    /// Frozen Day-1 decision threshold.
    pub frozen_threshold: f64,
    /// Total qualified `H0` exposure in hours: time covered by scored windows, so abstained
    /// time never dilutes the false-alarm rate.
    pub h0_qualified_hours: f64,
    /// Event-level false alarm count across qualified `H0` sessions.
    pub false_alarm_events: u64,
    /// Fraction of qualified `H0` time covered by alarming windows. One alarm that never clears
    /// is a single event, so the event rate alone would hide it.
    pub h0_alarm_fraction: f64,
    /// Point estimate of false alarms per hour (`false_alarm_events / h0_qualified_hours`).
    pub far_per_hour: f64,
    /// Exact Garwood (1936) 95% Poisson confidence interval for FAR/hr.
    pub far_ci_95: ConfidenceInterval,
    /// Total `H1` radial motion sessions evaluated.
    pub radial_sessions: u64,
    /// Missed `H1` radial motion sessions.
    pub radial_misses: u64,
    /// `H1` sessions already in alarm when motion started. They count as misses, because an
    /// alarm that began before the motion did not detect it.
    pub pre_onset_alarms: u64,
    /// Exact Clopper–Pearson 95% Binomial CI for radial FNR.
    pub radial_fnr_ci_95: ConfidenceInterval,
    /// Total `H1` Fresnel blind-spot stress sessions evaluated.
    pub blindspot_sessions: u64,
    /// Missed `H1` Fresnel blind-spot stress sessions (surfaced honestly, never hidden).
    pub blindspot_misses: u64,
    /// Median (`p50`) detection delay from ground-truth onset in ms (across detected `H1`).
    pub delay_p50_ms: Option<u64>,
    /// 95th-percentile (`p95`) detection delay in ms.
    pub delay_p95_ms: Option<u64>,
    /// Fraction of all scored windows where the detector abstained (`unavailable`).
    pub abstention_rate: f64,
    /// Abstention counts broken down by cause.
    pub abstain_packet_rate: u64,
    /// Abstention counts for link outages.
    pub abstain_link_outage: u64,
    /// Abstention counts for static baseline drift.
    pub abstain_baseline_drift: u64,
    /// Spillover Rejection Ratio in dB: `10*log10(median_H1_score / median_spillover_score)`.
    pub spillover_rejection_db: Option<f64>,
    /// Whether the spillover gate passed (`SRR_dB >= 6.0` and zero spillover false alarms).
    pub spillover_gate_passed: bool,
    /// Per-session peak score & verdict breakdown for transparent inspection.
    pub session_rows: Vec<SessionEvalRow>,
}

/// Per-session blind evaluation summary row.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionEvalRow {
    /// Session identifier.
    pub session_id: String,
    /// Ground-truth experimental regime.
    pub label: CsiSessionLabel,
    /// Number of windows scored.
    pub windows: usize,
    /// Windows emitting `ChangeDetected`.
    pub change_windows: usize,
    /// Windows emitting `Abstain`.
    pub abstain_windows: usize,
    /// Peak numerical score observed across non-abstained windows.
    pub peak_score: Option<f64>,
    /// Median numerical score observed across non-abstained windows.
    pub median_score: Option<f64>,
}

/// Evaluate all four frozen baselines across strictly day-disjoint train/test sessions.
pub fn evaluate_cross_day_suite(
    day1_sessions: &[CsiSession],
    day2_sessions: &[CsiSession],
) -> Result<Vec<BaselineEvalReport>, CoreError> {
    // Enforce strict whole-session / cross-day isolation (refuse any shared session_id or day).
    for tr in day1_sessions {
        for te in day2_sessions {
            if tr.session_id == te.session_id || tr.day_index == te.day_index {
                return Err(CoreError::Format(format!(
                    "data-leakage violation: train session '{}' (day {}) overlaps test '{}' (day {})",
                    tr.session_id, tr.day_index, te.session_id, te.day_index
                )));
            }
        }
    }

    let day1_quiet: Vec<&CsiSession> = day1_sessions
        .iter()
        .filter(|s| {
            matches!(
                s.label,
                CsiSessionLabel::QuietEmpty | CsiSessionLabel::QuietStaticObject
            )
        })
        .collect();

    let mut reports = Vec::with_capacity(BaselineKind::ALL.len());
    for kind in BaselineKind::ALL {
        let frozen = calibrate_and_freeze(kind, &day1_quiet)?;
        let mut acc = BaselineAccumulator::new(frozen);
        for sess in day2_sessions {
            acc.push(sess);
        }
        reports.push(acc.finish());
    }
    Ok(reports)
}

/// Milliseconds covered by at least one window that `keep` accepts.
fn coverage_ms(verdicts: &[WindowVerdict], keep: impl Fn(&MotionVerdict) -> bool) -> u64 {
    let mut covered_until = 0u64;
    let mut total = 0u64;
    for w in verdicts.iter().filter(|w| keep(&w.verdict)) {
        total += w
            .window_end_ms
            .saturating_sub(w.window_start_ms.max(covered_until));
        covered_until = covered_until.max(w.window_end_ms);
    }
    total
}

/// Scores holdout sessions one at a time against a frozen detector, so a multi-hour holdout
/// never has to fit in memory.
#[derive(Debug, Clone)]
pub struct BaselineAccumulator {
    frozen: FrozenBaseline,
    h0_qualified_ms: u64,
    h0_alarm_ms: u64,
    false_alarm_events: u64,
    radial_sessions: u64,
    radial_misses: u64,
    pre_onset_alarms: u64,
    blindspot_sessions: u64,
    blindspot_misses: u64,
    delays_ms: Vec<u64>,
    total_windows: u64,
    total_abstain: u64,
    abstain_packet_rate: u64,
    abstain_link_outage: u64,
    abstain_baseline_drift: u64,
    radial_scores: Vec<f64>,
    spillover_scores: Vec<f64>,
    spillover_fa: u64,
    session_rows: Vec<SessionEvalRow>,
}

impl BaselineAccumulator {
    /// Start an empty evaluation of `frozen`.
    #[must_use]
    pub fn new(frozen: FrozenBaseline) -> Self {
        Self {
            frozen,
            h0_qualified_ms: 0,
            h0_alarm_ms: 0,
            false_alarm_events: 0,
            radial_sessions: 0,
            radial_misses: 0,
            pre_onset_alarms: 0,
            blindspot_sessions: 0,
            blindspot_misses: 0,
            delays_ms: Vec::new(),
            total_windows: 0,
            total_abstain: 0,
            abstain_packet_rate: 0,
            abstain_link_outage: 0,
            abstain_baseline_drift: 0,
            radial_scores: Vec::new(),
            spillover_scores: Vec::new(),
            spillover_fa: 0,
            session_rows: Vec::new(),
        }
    }

    /// Score one complete holdout session using the frozen detector.
    pub fn push(&mut self, sess: &CsiSession) {
        let verdicts = score_session(&self.frozen, sess);
        self.push_verdicts(sess, &verdicts);
    }

    /// Score one complete holdout session using pre-computed verdicts (e.g. `b7-motion-share`).
    pub fn push_verdicts(&mut self, sess: &CsiSession, verdicts: &[WindowVerdict]) {
        let mut change_w = 0usize;
        let mut abstain_w = 0usize;
        let mut scores = Vec::new();
        let mut first_detect_ms: Option<u64> = None;
        let mut alarm_spans_onset = false;

        // Event-level alarm counting (rising edge with hysteresis: a contiguous run of ChangeDetected
        // counts as 1 false-alarm event rather than inflating by frame stride).
        let mut in_alarm = false;
        let mut session_events: u64 = 0;

        for wv in verdicts {
            self.total_windows += 1;
            match wv.verdict {
                MotionVerdict::ChangeDetected { score, .. } => {
                    change_w += 1;
                    scores.push(score);
                    let after_onset = sess
                        .motion_onset_ms
                        .and_then(|onset| wv.window_end_ms.checked_sub(onset));
                    if in_alarm {
                        alarm_spans_onset |= after_onset.is_some();
                    } else {
                        in_alarm = true;
                        session_events += 1;
                        // Only an alarm that starts after the motion counts as a detection.
                        first_detect_ms = first_detect_ms.or(after_onset);
                    }
                }
                MotionVerdict::NoChangeDetected { score, .. } => {
                    in_alarm = false;
                    scores.push(score);
                }
                MotionVerdict::Abstain(reason) => {
                    in_alarm = false;
                    abstain_w += 1;
                    self.total_abstain += 1;
                    match reason {
                        AbstainReason::InsufficientPacketRate => self.abstain_packet_rate += 1,
                        AbstainReason::LinkOutage => self.abstain_link_outage += 1,
                        AbstainReason::BaselineDriftUnqualified => self.abstain_baseline_drift += 1,
                        AbstainReason::GainInstability | AbstainReason::SpilloverUnqualified => {}
                    }
                }
            }
        }

        let peak_score = scores
            .iter()
            .copied()
            .fold(None::<f64>, |acc, x| Some(acc.map_or(x, |m| m.max(x))));
        let median_score = if scores.is_empty() {
            None
        } else {
            let mut s = scores.clone();
            s.sort_by(f64::total_cmp);
            Some(s[s.len() / 2])
        };

        if alarm_spans_onset && first_detect_ms.is_none() {
            self.pre_onset_alarms += 1;
        }

        match sess.label {
            CsiSessionLabel::QuietEmpty
            | CsiSessionLabel::QuietStaticObject
            | CsiSessionLabel::NegativeControlAgcJump
            | CsiSessionLabel::NegativeControlFan => {
                self.h0_qualified_ms += coverage_ms(verdicts, |v| !v.is_unavailable());
                self.h0_alarm_ms += coverage_ms(verdicts, |v| {
                    matches!(v, MotionVerdict::ChangeDetected { .. })
                });
                self.false_alarm_events += session_events;
            }
            CsiSessionLabel::NegativeControlOutOfZoneSpillover => {
                if let Some(m) = peak_score {
                    self.spillover_scores.push(m);
                }
                self.spillover_fa = self.spillover_fa.saturating_add(session_events);
            }
            CsiSessionLabel::FixtureMotionRadial => {
                self.radial_sessions += 1;
                if let Some(m) = peak_score {
                    self.radial_scores.push(m);
                }
                if let Some(d) = first_detect_ms {
                    self.delays_ms.push(d);
                } else {
                    self.radial_misses += 1;
                }
            }
            CsiSessionLabel::FixtureMotionTangentialBlindSpot => {
                self.blindspot_sessions += 1;
                if let Some(d) = first_detect_ms {
                    self.delays_ms.push(d);
                } else {
                    self.blindspot_misses += 1;
                }
            }
            CsiSessionLabel::NegativeControlPacketDrop
            | CsiSessionLabel::NegativeControlLayoutShift => {}
        }

        self.session_rows.push(SessionEvalRow {
            session_id: sess.session_id.clone(),
            label: sess.label,
            windows: verdicts.len(),
            change_windows: change_w,
            abstain_windows: abstain_w,
            peak_score,
            median_score,
        });
    }

    /// Compute the final report.
    #[must_use]
    pub fn finish(mut self) -> BaselineEvalReport {
        let h0_qualified_hours = (self.h0_qualified_ms as f64) / 3_600_000.0;
        let far_per_hour = if h0_qualified_hours > 0.0 {
            (self.false_alarm_events as f64) / h0_qualified_hours
        } else {
            0.0
        };
        let far_ci_95 = garwood_poisson_rate_ci95(self.false_alarm_events, h0_qualified_hours);
        let radial_fnr_ci_95 = clopper_pearson_ci95(self.radial_misses, self.radial_sessions);

        self.delays_ms.sort_unstable();
        let delay_p50_ms = if self.delays_ms.is_empty() {
            None
        } else {
            Some(self.delays_ms[self.delays_ms.len() / 2])
        };
        let delay_p95_ms = if self.delays_ms.is_empty() {
            None
        } else {
            let idx = (((self.delays_ms.len() - 1) as f64) * 0.95).round() as usize;
            Some(self.delays_ms[idx.min(self.delays_ms.len() - 1)])
        };

        let spillover_rejection_db = match (
            median_opt(&self.radial_scores),
            median_opt(&self.spillover_scores),
        ) {
            (Some(r), Some(s)) if r > 0.0 && s > 1e-12 => Some(10.0 * (r / s).log10()),
            (Some(r), Some(s)) if r > 0.0 && s <= 1e-12 => Some(30.0), // zero spillover accumulation (>= 30 dB floor)
            _ => None,
        };
        let spillover_gate_passed =
            self.spillover_fa == 0 && spillover_rejection_db.is_some_and(|db| db >= 6.0);

        BaselineEvalReport {
            kind: self.frozen.kind,
            frozen_threshold: self.frozen.threshold,
            h0_qualified_hours,
            false_alarm_events: self.false_alarm_events,
            h0_alarm_fraction: self.h0_alarm_ms as f64 / self.h0_qualified_ms.max(1) as f64,
            far_per_hour,
            far_ci_95,
            radial_sessions: self.radial_sessions,
            radial_misses: self.radial_misses,
            pre_onset_alarms: self.pre_onset_alarms,
            radial_fnr_ci_95,
            blindspot_sessions: self.blindspot_sessions,
            blindspot_misses: self.blindspot_misses,
            delay_p50_ms,
            delay_p95_ms,
            abstention_rate: if self.total_windows > 0 {
                (self.total_abstain as f64) / (self.total_windows as f64)
            } else {
                0.0
            },
            abstain_packet_rate: self.abstain_packet_rate,
            abstain_link_outage: self.abstain_link_outage,
            abstain_baseline_drift: self.abstain_baseline_drift,
            spillover_rejection_db,
            spillover_gate_passed,
            session_rows: self.session_rows,
        }
    }
}

/// Format a Swiss-grid tabular comparative report across all frozen baselines.
#[must_use]
pub fn format_eval_table(reports: &[BaselineEvalReport]) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "SEEFI TRACK 2 CSI — FROZEN NON-ML BASELINE EVALUATION (WHOLE-SESSION CROSS-DAY)"
    );
    let _ = writeln!(
        out,
        "================================================================================"
    );
    let _ = writeln!(
        out,
        "{:16} {:>7} {:>8} {:>9} {:>10} {:>8} {:>9} {:>9}",
        "BASELINE", "H0_FA", "RAD_MISS", "BLIND_MS", "DELAY_P50", "ABSTAIN", "SRR_DB", "SPILL_OK"
    );
    let _ = writeln!(
        out,
        "--------------------------------------------------------------------------------"
    );
    for r in reports {
        let delay_s = r
            .delay_p50_ms
            .map_or_else(|| "n/a".to_owned(), |d| format!("{d} ms"));
        let srr_s = r
            .spillover_rejection_db
            .map_or_else(|| "n/a".to_owned(), |db| format!("{db:.1} dB"));
        let _ = writeln!(
            out,
            "{:16} {:>7} {:>4}/{:<3} {:>4}/{:<4} {:>10} {:>7.1}% {:>9} {:>9}",
            r.kind.id(),
            r.false_alarm_events,
            r.radial_misses,
            r.radial_sessions,
            r.blindspot_misses,
            r.blindspot_sessions,
            delay_s,
            r.abstention_rate * 100.0,
            srr_s,
            if r.spillover_gate_passed {
                "PASS"
            } else {
                "UNQUAL"
            }
        );
    }
    let _ = writeln!(
        out,
        "================================================================================"
    );
    out
}

/// Render a clean vector SVG comparing normalized response ratios (`peak / threshold`) across
/// Day-2 blind sessions (zero room maps or fake silhouettes).
#[must_use]
pub fn render_csi_eval_svg(reports: &[BaselineEvalReport]) -> String {
    let w = 960u32;
    let h = 360u32;
    let mut svg = String::new();
    let _ = writeln!(
        svg,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\">"
    );
    let _ = writeln!(
        svg,
        "  <rect width=\"100%\" height=\"100%\" fill=\"{}\"/>",
        tokens::CHASSIS.to_hex()
    );
    let _ = writeln!(
        svg,
        "  <text x=\"24\" y=\"28\" fill=\"{}\" font-family=\"monospace\" font-size=\"13\">SYNTHETIC CSI BASELINES — DAY-2 BLIND SCORE / FROZEN THRESHOLD (NO LIVE HARDWARE)</text>",
        tokens::TEXT_PRIMARY.to_hex()
    );

    let plot_x = 185.0_f64;
    let plot_y = 50.0_f64;
    let plot_w = 735.0_f64;
    let plot_h = 265.0_f64;
    let _ = writeln!(
        svg,
        "  <rect x=\"{plot_x}\" y=\"{plot_y}\" width=\"{plot_w}\" height=\"{plot_h}\" fill=\"{}\" stroke=\"{}\"/>",
        tokens::PLOT_FLOOR.to_hex(),
        tokens::HAIRLINE.to_hex()
    );

    // Threshold reference line at ratio = 1.0 (mapped on log10 scale from 0.1 to 100.0 -> x = 1/3 of plot_w)
    let ratio_to_x = |ratio: f64| -> f64 {
        let log_v = ratio.clamp(0.1, 100.0).log10(); // [-1.0, 2.0]
        let frac = (log_v + 1.0) / 3.0;
        plot_x + frac * plot_w
    };
    let thresh_x = ratio_to_x(1.0);
    let _ = writeln!(
        svg,
        "  <line x1=\"{thresh_x:.1}\" y1=\"{plot_y}\" x2=\"{thresh_x:.1}\" y2=\"{:.1}\" stroke=\"{}\" stroke-dasharray=\"4,4\" stroke-width=\"1.5\"/>",
        plot_y + plot_h,
        tokens::AMBER_ACCENT.to_hex()
    );
    let _ = writeln!(
        svg,
        "  <text x=\"{:.1}\" y=\"{:.1}\" fill=\"{}\" font-family=\"monospace\" font-size=\"10\">FROZEN THRESHOLD (1.0x)</text>",
        thresh_x + 4.0,
        plot_y + 14.0,
        tokens::AMBER_ACCENT.to_hex()
    );

    let colors = ["#4EA8B8", "#8AB878", "#DDB56F", "#E88B5A"];
    if let Some(first) = reports.first() {
        let n_rows = first.session_rows.len().max(1);
        let row_h = (plot_h - 24.0) / (n_rows as f64);
        for (ri, srow) in first.session_rows.iter().enumerate() {
            let cy = plot_y + 22.0 + (ri as f64) * row_h;
            let _ = writeln!(
                svg,
                "  <text x=\"16\" y=\"{:.1}\" fill=\"{}\" font-family=\"monospace\" font-size=\"10\">{}</text>",
                cy + 9.0,
                tokens::TEXT_MUTED.to_hex(),
                srow.label.as_label()
            );

            for (bi, rep) in reports.iter().enumerate() {
                if let Some(row) = rep.session_rows.get(ri) {
                    let by = cy + (bi as f64) * 4.5;
                    if row.abstain_windows == row.windows && row.windows > 0 {
                        if bi == 0 {
                            let _ = writeln!(
                                svg,
                                "  <text x=\"{:.1}\" y=\"{:.1}\" fill=\"{}\" font-family=\"monospace\" font-size=\"10\">ABSTAIN / UNAVAILABLE (QUALIFICATION GATE)</text>",
                                plot_x + 8.0,
                                cy + 10.0,
                                tokens::TEXT_PRIMARY.to_hex()
                            );
                        }
                    } else if let Some(peak) = row.peak_score {
                        let ratio = peak / rep.frozen_threshold.max(1e-12);
                        let x_end = ratio_to_x(ratio);
                        let bar_w = (x_end - plot_x).max(2.0);
                        let _ = writeln!(
                            svg,
                            "  <rect x=\"{plot_x:.1}\" y=\"{by:.1}\" width=\"{bar_w:.1}\" height=\"3.5\" fill=\"{}\"/>",
                            colors[bi % colors.len()]
                        );
                    }
                }
            }
        }
    }

    // Legend footer
    for (bi, rep) in reports.iter().enumerate() {
        let lx = plot_x + (bi as f64) * 180.0;
        let _ = writeln!(
            svg,
            "  <rect x=\"{lx:.1}\" y=\"334\" width=\"10\" height=\"8\" fill=\"{}\"/>",
            colors[bi % colors.len()]
        );
        let _ = writeln!(
            svg,
            "  <text x=\"{:.1}\" y=\"342\" fill=\"{}\" font-family=\"monospace\" font-size=\"10\">{}</text>",
            lx + 14.0,
            tokens::TEXT_PRIMARY.to_hex(),
            rep.kind.id()
        );
    }

    let _ = writeln!(svg, "</svg>");
    svg
}

/// Exact Garwood (1936) 95% two-sided Poisson rate confidence interval `[L/T, U/T]`.
#[must_use]
pub fn garwood_poisson_rate_ci95(events: u64, exposure_hours: f64) -> ConfidenceInterval {
    if exposure_hours <= 0.0 || !exposure_hours.is_finite() {
        return ConfidenceInterval {
            lower: 0.0,
            upper: f64::INFINITY,
        };
    }
    let alpha = 0.05_f64;
    let lower_count = if events == 0 {
        0.0
    } else {
        // Solve P(X >= k | lambda) = alpha/2 -> regularized_gamma_p(k, lambda) = alpha/2
        invert_monotone_increasing(
            |lam| reg_gamma_p(events as f64, lam),
            alpha * 0.5,
            0.0,
            (events as f64) + 10.0 * (events as f64).sqrt() + 20.0,
        )
    };
    // Solve P(X <= k | lambda) = alpha/2 -> 1 - regularized_gamma_p(k+1, lambda) = alpha/2
    // -> regularized_gamma_p(k+1, lambda) = 1 - alpha/2
    let upper_count = if events == 0 {
        -(alpha * 0.5).ln() // exact: -ln(0.025) = 3.688879...
    } else {
        invert_monotone_increasing(
            |lam| reg_gamma_p((events + 1) as f64, lam),
            1.0 - alpha * 0.5,
            0.0,
            (events as f64) + 12.0 * (events as f64).sqrt() + 30.0,
        )
    };
    ConfidenceInterval {
        lower: lower_count / exposure_hours,
        upper: upper_count / exposure_hours,
    }
}

/// Exact Clopper–Pearson (1934) 95% two-sided Binomial proportion confidence interval.
#[must_use]
pub fn clopper_pearson_ci95(successes: u64, trials: u64) -> ConfidenceInterval {
    if trials == 0 {
        return ConfidenceInterval {
            lower: 0.0,
            upper: 1.0,
        };
    }
    let alpha = 0.05_f64;
    let k = successes.min(trials);
    let lower = if k == 0 {
        0.0
    } else {
        // Solve I_p(k, n - k + 1) = alpha / 2
        invert_monotone_increasing(
            |p| reg_incomplete_beta(p, k as f64, (trials - k + 1) as f64),
            alpha * 0.5,
            0.0,
            1.0,
        )
    };
    let upper = if k == trials {
        1.0
    } else {
        // Solve I_p(k + 1, n - k) = 1 - alpha / 2
        invert_monotone_increasing(
            |p| reg_incomplete_beta(p, (k + 1) as f64, (trials - k) as f64),
            1.0 - alpha * 0.5,
            0.0,
            1.0,
        )
    };
    ConfidenceInterval { lower, upper }
}

fn invert_monotone_increasing<F: Fn(f64) -> f64>(
    f: F,
    target: f64,
    mut lo: f64,
    mut hi: f64,
) -> f64 {
    for _ in 0..80 {
        let mid = 0.5 * (lo + hi);
        if f(mid) < target {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    0.5 * (lo + hi)
}

/// Lanczos approximation to `ln(Gamma(z))` (accurate to ~1e-13 for `z > 0`).
fn ln_gamma(z: f64) -> f64 {
    const COEFFS: [f64; 9] = [
        0.999_999_999_999_809_9,
        676.520_368_121_885_1,
        -1_259.139_216_722_402_8,
        771.323_428_777_653_1,
        -176.615_029_162_140_6,
        12.507_343_278_686_905,
        -0.138_571_095_265_720_12,
        9.984_369_578_019_572e-6,
        1.505_632_735_149_311_6e-7,
    ];
    let z = z - 1.0;
    let mut x = COEFFS[0];
    for (i, &c) in COEFFS.iter().enumerate().skip(1) {
        x += c / (z + (i as f64));
    }
    let t = z + 7.5;
    0.5 * (core::f64::consts::TAU).ln() + (z + 0.5) * t.ln() - t + x.ln()
}

/// Regularized lower incomplete gamma function `P(a, x)` via series / Lentz continued fraction.
fn reg_gamma_p(a: f64, x: f64) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    let gln = ln_gamma(a);
    if x < a + 1.0 {
        // Power series expansion
        let mut ap = a;
        let mut sum = 1.0 / a;
        let mut del = sum;
        for _ in 0..200 {
            ap += 1.0;
            del *= x / ap;
            sum += del;
            if del.abs() < sum.abs() * 1e-13 {
                break;
            }
        }
        (sum * (-x + a * x.ln() - gln).exp()).clamp(0.0, 1.0)
    } else {
        // Lentz continued fraction for Q(a, x) = 1 - P(a, x)
        let mut b = x + 1.0 - a;
        let mut c = 1.0 / 1e-30;
        let mut d = 1.0 / b;
        let mut h = d;
        for i in 1..=200 {
            let an = -(i as f64) * ((i as f64) - a);
            b += 2.0;
            d = an * d + b;
            if d.abs() < 1e-30 {
                d = 1e-30;
            }
            c = b + an / c;
            if c.abs() < 1e-30 {
                c = 1e-30;
            }
            d = 1.0 / d;
            let del = d * c;
            h *= del;
            if (del - 1.0).abs() < 1e-13 {
                break;
            }
        }
        let q = ((-x + a * x.ln() - gln).exp() * h).clamp(0.0, 1.0);
        (1.0 - q).clamp(0.0, 1.0)
    }
}

/// Regularized incomplete beta function `I_x(a, b)` via Lentz continued fraction.
fn reg_incomplete_beta(x: f64, a: f64, b: f64) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let bt = (ln_gamma(a + b) - ln_gamma(a) - ln_gamma(b) + a * x.ln() + b * (1.0 - x).ln()).exp();
    if x < (a + 1.0) / (a + b + 2.0) {
        (bt * betacf(a, b, x) / a).clamp(0.0, 1.0)
    } else {
        (1.0 - bt * betacf(b, a, 1.0 - x) / b).clamp(0.0, 1.0)
    }
}

fn betacf(a: f64, b: f64, x: f64) -> f64 {
    let qab = a + b;
    let qap = a + 1.0;
    let qam = a - 1.0;
    let mut c = 1.0;
    let mut d = 1.0 - qab * x / qap;
    if d.abs() < 1e-30 {
        d = 1e-30;
    }
    d = 1.0 / d;
    let mut h = d;
    for m in 1..=200 {
        let mf = m as f64;
        let m2 = 2.0 * mf;
        let aa = mf * (b - mf) * x / ((qam + m2) * (a + m2));
        d = 1.0 + aa * d;
        if d.abs() < 1e-30 {
            d = 1e-30;
        }
        c = 1.0 + aa / c;
        if c.abs() < 1e-30 {
            c = 1e-30;
        }
        d = 1.0 / d;
        h *= d * c;

        let aa2 = -(a + mf) * (qab + mf) * x / ((a + m2) * (qap + m2));
        d = 1.0 + aa2 * d;
        if d.abs() < 1e-30 {
            d = 1e-30;
        }
        c = 1.0 + aa2 / c;
        if c.abs() < 1e-30 {
            c = 1e-30;
        }
        d = 1.0 / d;
        let del = d * c;
        h *= del;
        if (del - 1.0).abs() < 1e-13 {
            break;
        }
    }
    h
}

fn median_opt(vals: &[f64]) -> Option<f64> {
    if vals.is_empty() {
        return None;
    }
    let mut s = vals.to_vec();
    s.sort_by(f64::total_cmp);
    Some(s[s.len() / 2])
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::{
        clopper_pearson_ci95, evaluate_cross_day_suite, garwood_poisson_rate_ci95,
        render_csi_eval_svg,
    };
    use crate::csi_fixture::generate_synthetic_csi_bank;

    #[test]
    fn garwood_poisson_and_clopper_pearson_match_published_tables() {
        // Exact Garwood 95% two-sided CI for k=0 events in T=3.0 hr:
        // [0, -ln(0.025)/3.0] = [0, 1.229626.../hr]
        let ci0 = garwood_poisson_rate_ci95(0, 3.0);
        assert_eq!(ci0.lower, 0.0);
        assert!((ci0.upper - 1.229_626_49).abs() < 1e-4);

        // Exact Garwood 95% two-sided CI for k=5 events in T=1.0 hr: [1.6235, 11.6683]
        let ci5 = garwood_poisson_rate_ci95(5, 1.0);
        assert!((ci5.lower - 1.623_486).abs() < 1e-3);
        assert!((ci5.upper - 11.668_332).abs() < 1e-3);

        // Exact Clopper-Pearson 95% CI for k=0 / n=10: [0.0, 1 - 0.025^(1/10)] = [0.0, 0.308497]
        let cp0 = clopper_pearson_ci95(0, 10);
        assert_eq!(cp0.lower, 0.0);
        assert!((cp0.upper - 0.308_497).abs() < 1e-4);
    }

    #[test]
    fn cross_day_evaluator_rejects_same_day_leakage_and_scores_all_four_baselines() {
        let bank = generate_synthetic_csi_bank().unwrap();
        // Passing day1 as both train and test MUST fail with leakage error.
        assert!(evaluate_cross_day_suite(&bank.day1_calibration, &bank.day1_calibration).is_err());

        let reports = evaluate_cross_day_suite(&bank.day1_calibration, &bank.day2_holdout).unwrap();
        assert_eq!(reports.len(), 4);
        for rep in &reports {
            assert_eq!(
                rep.false_alarm_events,
                0,
                "{} had H0 false alarms",
                rep.kind.id()
            );
            assert_eq!(
                rep.radial_misses,
                0,
                "{} missed radial fixture motion",
                rep.kind.id()
            );
            assert!(rep.abstain_packet_rate > 0);
            assert!(rep.abstain_baseline_drift > 0);
        }
        let svg = render_csi_eval_svg(&reports);
        assert!(svg.starts_with("<svg ") && svg.contains("FROZEN THRESHOLD"));
    }
}
