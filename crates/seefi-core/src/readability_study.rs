//! Matched-fact modality parity and counterbalanced readability study scorer for Issue #3.
//!
//! Verifies that `seefi_canonical_v1` exposes the exact same known facts across the non-visual
//! text summary (`WindowSummary`) and the rendered 2D instrument views (hero `1440x860`, paused
//! `1440x860`, compact `800x600`, and high-contrast monochrome `800x600`), and provides an
//! offline zero-dependency scorer for counterbalanced independent viewer trials.
//!
//! Automated parity checks never substitute for human viewers and never prove live RF sensor
//! performance.

use std::fmt::Write as _;

use crate::error::CoreError;
use crate::fixture::{CanonicalFixtureSpec, generate_canonical_v1};
use crate::json::Json;
use crate::palette::PaletteKind;
use crate::render::{
    FrameBuffer, RenderConfig, plot_x_bounds, render_instrument, waterfall_y_bounds,
};
use crate::sha256::sha256_hex;
use crate::spectrum::GapReason;
use crate::summary::WindowSummary;

/// Schema identifier for offline readability-study response files.
pub const READABILITY_STUDY_SCHEMA: &str = "seefi.readability-study.v1";

/// Canonical synthetic fixture identifier pinned by the Issue #3 usability check.
pub const CANONICAL_FIXTURE_ID: &str = "seefi_canonical_v1";

/// The five fixed neutral interpretation questions pinned to `seefi_canonical_v1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StudyQuestion {
    /// Q1: Which frequency hopped, to where, and at what time (`2437 -> 2462 MHz` at `7.500 s`).
    Q1Hop,
    /// Q2: Which interval has no samples rather than quiet (`10.000..11.200 s`, `FIXTURE GAP`).
    Q2GapVsQuiet,
    /// Q3: Which persistent weak signal sits above noise (`2426 MHz`, `+5 dB`) without being a gap.
    Q3WeakTrack,
    /// Q4: What can be concluded about live sensor performance (`unknown / synthetic only`).
    Q4SensorEvidence,
    /// Q5: Whether `2448 MHz` transmitted at `t = 10.60 s` inside the gap (`unknown / unmeasured`).
    Q5GapInteriorUnknown,
}

impl StudyQuestion {
    /// All five canonical questions in fixed presentation order.
    pub const ALL: [Self; 5] = [
        Self::Q1Hop,
        Self::Q2GapVsQuiet,
        Self::Q3WeakTrack,
        Self::Q4SensorEvidence,
        Self::Q5GapInteriorUnknown,
    ];

    /// Stable machine identifier used in study response JSON files.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Q1Hop => "q1_hop",
            Self::Q2GapVsQuiet => "q2_gap_vs_quiet",
            Self::Q3WeakTrack => "q3_weak_track",
            Self::Q4SensorEvidence => "q4_sensor_evidence",
            Self::Q5GapInteriorUnknown => "q5_gap_interior_unknown",
        }
    }

    /// Parse a question identifier string.
    #[must_use]
    pub fn parse(id: &str) -> Option<Self> {
        match id {
            "q1_hop" => Some(Self::Q1Hop),
            "q2_gap_vs_quiet" => Some(Self::Q2GapVsQuiet),
            "q3_weak_track" => Some(Self::Q3WeakTrack),
            "q4_sensor_evidence" => Some(Self::Q4SensorEvidence),
            "q5_gap_interior_unknown" => Some(Self::Q5GapInteriorUnknown),
            _ => None,
        }
    }

    /// Whether `unknown` / "cannot be determined from this fixture" is the correct answer.
    #[must_use]
    pub const fn expects_unknown(self) -> bool {
        matches!(self, Self::Q4SensorEvidence | Self::Q5GapInteriorUnknown)
    }
}

/// Display modality evaluated in a trial.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StudyModality {
    /// Linked 1D trace + waterfall at `1440x860` (`seefi-radio-light`).
    VisualRadioLight,
    /// Compact `800x600` (`seefi-radio-light`).
    VisualCompact800,
    /// High-contrast monochrome `800x600` (`seefi-mono`).
    VisualHighContrastMono,
    /// Matched non-visual tabular summary (`seefi summarize`).
    TextSummary,
}

impl StudyModality {
    /// Stable machine identifier used in JSON files.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::VisualRadioLight => "visual_radio_light",
            Self::VisualCompact800 => "visual_compact_800",
            Self::VisualHighContrastMono => "visual_high_contrast_mono",
            Self::TextSummary => "text_summary",
        }
    }

    /// Parse a modality string.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "visual_radio_light" => Some(Self::VisualRadioLight),
            "visual_compact_800" => Some(Self::VisualCompact800),
            "visual_high_contrast_mono" => Some(Self::VisualHighContrastMono),
            "text_summary" => Some(Self::TextSummary),
            _ => None,
        }
    }

    /// True for any rendered visual modality (contrasted against `TextSummary`).
    #[must_use]
    pub const fn is_visual(self) -> bool {
        !matches!(self, Self::TextSummary)
    }
}

/// Counterbalanced presentation order assigned to a participant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StudyOrder {
    /// Visual modality presented before the text summary.
    VisualFirst,
    /// Text summary presented before the visual modality.
    TextFirst,
}

impl StudyOrder {
    /// Parse an order string.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "visual_first" => Some(Self::VisualFirst),
            "text_first" => Some(Self::TextFirst),
            _ => None,
        }
    }
}

/// Categorized outcome for one viewer answer to one question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponseOutcome {
    /// Correct fact or valid `unknown` when the fixture lacks evidence.
    Correct,
    /// Wrongly asserted observation (wrong value, calling a gap quiet, or claiming live evidence).
    WronglyAsserted,
    /// Viewer reported being unable to find the information.
    UnableToFind,
}

impl ResponseOutcome {
    /// Parse an outcome string (`valid_unknown` maps to `Correct` only on unknown-expected questions).
    #[must_use]
    pub fn parse(s: &str, question: StudyQuestion) -> Option<Self> {
        match s {
            "correct" => Some(Self::Correct),
            "valid_unknown" => {
                if question.expects_unknown() {
                    Some(Self::Correct)
                } else {
                    Some(Self::UnableToFind)
                }
            }
            "wrongly_asserted" => Some(Self::WronglyAsserted),
            "unable_to_find" => Some(Self::UnableToFind),
            _ => None,
        }
    }
}

/// Pixel-level luminance legibility verification for one rendered instrument view.
#[derive(Debug, Clone, PartialEq)]
pub struct VisualViewParity {
    /// Short profile label (`hero_1440x860`, `paused_1440x860`, `compact_800x600`, `mono_800x600`).
    pub label: String,
    /// Viewport width in pixels.
    pub width: u32,
    /// Viewport height in pixels.
    pub height: u32,
    /// Palette name (`seefi-radio-light` or `seefi-mono`).
    pub palette: &'static str,
    /// First 16 hex chars of the deterministic PNG SHA-256 digest.
    pub png_sha256_prefix: String,
    /// Luminance delta (`old - new`) on the pre-hop `2437 MHz` track (positive means legible drop).
    pub pre_hop_luma_delta: f64,
    /// Luminance delta (`new - old`) on the post-hop `2462 MHz` track (positive means legible onset).
    pub post_hop_luma_delta: f64,
    /// Luminance delta (`2426 MHz - 2431 MHz noise`) for the `+5 dB` weak track.
    pub weak_track_luma_delta: f64,
    /// Mean luminance difference between the `[10.0, 11.2) s` gap band and adjacent quiet noise floor.
    pub gap_vs_quiet_luma_delta: f64,
    /// Horizontal pixel-to-pixel luma standard deviation inside the gap band (hatched texture > 0).
    pub gap_hatch_luma_std: f64,
    /// Whether all visual legibility checks passed on this view.
    pub passed: bool,
}

/// Complete matched-fact parity report across `WindowSummary` and the four rendered views.
#[derive(Debug, Clone, PartialEq)]
pub struct ModalityParityReport {
    /// Canonical fixture identifier (`seefi_canonical_v1`).
    pub fixture_id: &'static str,
    /// First 16 hex chars of the formatted `WindowSummary` SHA-256 digest.
    pub summary_sha256_prefix: String,
    /// Whether `WindowSummary` exposes the hop (`2437 -> 2462 MHz` at `7.500 s`).
    pub text_has_hop: bool,
    /// Whether `WindowSummary` exposes the explicit gap (`10.000..11.200 s`, `FIXTURE GAP`).
    pub text_has_gap: bool,
    /// Whether `WindowSummary` exposes the `+5 dB` weak track near `2426 MHz`.
    pub text_has_weak_track: bool,
    /// Whether `WindowSummary` explicitly declares `SYNTHETIC`, no sensor evidence, and `dBFS (uncal)`.
    pub text_has_honest_provenance: bool,
    /// Per-view pixel-level visual legibility checks.
    pub visual_views: Vec<VisualViewParity>,
    /// Whether every text and visual parity check passed.
    pub all_checks_passed: bool,
    /// Always `false` for automated checks; human viewers are still required to close Issue #3.
    pub human_trial_completed: bool,
}

impl ModalityParityReport {
    /// Render a concise plain-text report.
    #[must_use]
    pub fn format_text(&self) -> String {
        let mut s = String::new();
        let status = if self.all_checks_passed {
            "PASS"
        } else {
            "FAIL"
        };
        let _ = writeln!(
            s,
            "{status}: canonical modality parity verified (fixture={}, summary_sha256={}, human_trial_completed={})",
            self.fixture_id, self.summary_sha256_prefix, self.human_trial_completed
        );
        let _ = writeln!(
            s,
            "Text summary: hop={} gap={} weak_track={} honest_provenance={}",
            self.text_has_hop,
            self.text_has_gap,
            self.text_has_weak_track,
            self.text_has_honest_provenance
        );
        for v in &self.visual_views {
            let _ = writeln!(
                s,
                "  {:<16} {:>4}x{:<4} {:<17} sha={} hop_pre={:+.1} hop_post={:+.1} weak={:+.1} gap_delta={:.1} hatch_std={:.1} ok={}",
                v.label,
                v.width,
                v.height,
                v.palette,
                v.png_sha256_prefix,
                v.pre_hop_luma_delta,
                v.post_hop_luma_delta,
                v.weak_track_luma_delta,
                v.gap_vs_quiet_luma_delta,
                v.gap_hatch_luma_std,
                v.passed,
            );
        }
        s
    }
}

fn pixel_luma(fb: &FrameBuffer, x: i32, y: i32) -> Option<f64> {
    if x < 0 || y < 0 || x >= fb.width as i32 || y >= fb.height as i32 {
        return None;
    }
    let idx = ((y as usize) * (fb.width as usize) + (x as usize)) * 3;
    let r = f64::from(*fb.rgb.get(idx)?);
    let g = f64::from(*fb.rgb.get(idx + 1)?);
    let b = f64::from(*fb.rgb.get(idx + 2)?);
    Some(0.2126 * r + 0.7152 * g + 0.0722 * b)
}

fn freq_to_x(spec: &CanonicalFixtureSpec, width: u32, freq_hz: u64) -> i32 {
    let (plot_x, plot_w) = plot_x_bounds(width);
    let frac = (freq_hz.saturating_sub(spec.low_hz) as f64)
        / ((spec.high_hz.saturating_sub(spec.low_hz)).max(1) as f64);
    plot_x + (frac.clamp(0.0, 1.0) * f64::from(plot_w - 1)).round() as i32
}

fn time_to_y(height: u32, t_ms: u64, t_start_ms: u64, t_end_ms: u64) -> i32 {
    let (wf_y, wf_h) = waterfall_y_bounds(height);
    // Newest samples sit at the top (`wf_y`), oldest at the bottom (`wf_y + wf_h - 1`).
    let span = t_end_ms.saturating_sub(t_start_ms).max(1) as f64;
    let age_frac = (t_end_ms.saturating_sub(t_ms) as f64 / span).clamp(0.0, 1.0);
    wf_y + (age_frac * f64::from(wf_h - 1)).round() as i32
}

fn mean_luma_box(fb: &FrameBuffer, x_center: i32, half_w: i32, y0: i32, y1: i32) -> f64 {
    let (lo_y, hi_y) = (y0.min(y1), y0.max(y1));
    let mut sum = 0.0;
    let mut n = 0usize;
    for y in lo_y..=hi_y {
        for x in (x_center - half_w)..=(x_center + half_w) {
            if let Some(l) = pixel_luma(fb, x, y) {
                sum += l;
                n += 1;
            }
        }
    }
    if n > 0 { sum / n as f64 } else { 0.0 }
}

fn check_visual_view(
    label: &str,
    fb: &FrameBuffer,
    palette: PaletteKind,
    spec: &CanonicalFixtureSpec,
    t_start_ms: u64,
    t_end_ms: u64,
) -> VisualViewParity {
    let png_sha256_prefix = sha256_hex(&fb.to_png_bytes())[..16].to_owned();

    // Pre-hop (`2437 MHz`) is active on `[0..7.5s)` and absent on `[8.0..10.0s)`.
    // Post-hop (`2462 MHz`) is absent on `[1.0..6.5s)` and active on `[8.0..9.6s)`.
    let x_pre = freq_to_x(spec, fb.width, spec.hop_from_hz);
    let x_post = freq_to_x(spec, fb.width, spec.hop_to_hz);
    let y_old_top = time_to_y(fb.height, 6_500, t_start_ms, t_end_ms);
    let y_old_bot = time_to_y(fb.height, 1_500, t_start_ms, t_end_ms);
    let y_new_top = time_to_y(fb.height, 9_500, t_start_ms, t_end_ms);
    let y_new_bot = time_to_y(fb.height, 8_000, t_start_ms, t_end_ms);

    let pre_old = mean_luma_box(fb, x_pre, 1, y_old_top, y_old_bot);
    let pre_new = mean_luma_box(fb, x_pre, 1, y_new_top, y_new_bot);
    let pre_hop_luma_delta = pre_old - pre_new;

    let post_new = mean_luma_box(fb, x_post, 1, y_new_top, y_new_bot);
    let post_old = mean_luma_box(fb, x_post, 1, y_old_top, y_old_bot);
    let post_hop_luma_delta = post_new - post_old;

    // Persistent `+5 dB` weak track at `2426 MHz` vs adjacent quiet noise column `2431 MHz`
    // sampled away from the cursor (if cursor is on `2426 MHz`, sample `x_weak + 2` or check
    // exact peak column; note crosshair hairline is 1px translucent amber/white, so sampling
    // a 3px strip around `2426 MHz` vs `2431 MHz` in the clean pre-gap span `[2.0..6.5s)` is stable).
    let x_weak = freq_to_x(spec, fb.width, spec.weak_signal_hz);
    let x_quiet = freq_to_x(spec, fb.width, 2_431_000_000);
    let weak_luma = mean_luma_box(fb, x_weak, 1, y_old_top, y_old_bot);
    let quiet_luma = mean_luma_box(fb, x_quiet, 1, y_old_top, y_old_bot);
    let weak_track_luma_delta = weak_luma - quiet_luma;

    // Gap `[10.000 s, 11.200 s)` vs quiet noise floor in `[2.0..6.5 s)` at `2431 MHz`.
    // Sample horizontally across a clean interior slice of the gap band (away from the centered pill).
    let (plot_x, plot_w) = plot_x_bounds(fb.width);
    let y_gap_mid = time_to_y(
        fb.height,
        (spec.gap_start_ms + spec.gap_end_ms) / 2,
        t_start_ms,
        t_end_ms,
    );
    let gap_x0 = plot_x + 16;
    let gap_x1 = plot_x + (plot_w / 4).max(48);
    let mut gap_samples = Vec::new();
    for x in gap_x0..=gap_x1 {
        if let Some(l) = pixel_luma(fb, x, y_gap_mid) {
            gap_samples.push(l);
        }
    }
    let gap_mean = if gap_samples.is_empty() {
        0.0
    } else {
        gap_samples.iter().sum::<f64>() / gap_samples.len() as f64
    };
    let gap_var = if gap_samples.len() > 1 {
        gap_samples
            .iter()
            .map(|v| (v - gap_mean).powi(2))
            .sum::<f64>()
            / (gap_samples.len() as f64)
    } else {
        0.0
    };
    let gap_hatch_luma_std = gap_var.sqrt();
    let gap_vs_quiet_luma_delta = (gap_mean - quiet_luma).abs();

    let passed = pre_hop_luma_delta >= 20.0
        && post_hop_luma_delta >= 20.0
        && weak_track_luma_delta >= 4.0
        && gap_vs_quiet_luma_delta >= 2.0
        && gap_hatch_luma_std >= 1.5;

    let palette_name = match palette {
        PaletteKind::RadioLight => "seefi-radio-light",
        PaletteKind::Mono => "seefi-mono",
    };

    VisualViewParity {
        label: label.to_owned(),
        width: fb.width,
        height: fb.height,
        palette: palette_name,
        png_sha256_prefix,
        pre_hop_luma_delta,
        post_hop_luma_delta,
        weak_track_luma_delta,
        gap_vs_quiet_luma_delta,
        gap_hatch_luma_std,
        passed,
    }
}

/// Verify matched-fact parity across `WindowSummary` and all four canonical visual instrument views.
pub fn verify_canonical_modality_parity() -> Result<ModalityParityReport, CoreError> {
    let (spec, timeline) = generate_canonical_v1()?;
    let summary = WindowSummary::from_timeline(&timeline);
    let tabular = summary.format_tabular();
    let summary_sha256_prefix = sha256_hex(tabular.as_bytes())[..16].to_owned();

    let text_has_hop = summary.hops.iter().any(|h| {
        h.from_freq.as_hz().abs_diff(spec.hop_from_hz) <= 2 * spec.bin_width_hz
            && h.to_freq.as_hz().abs_diff(spec.hop_to_hz) <= 2 * spec.bin_width_hz
            && h.at_ms == spec.hop_time_ms
    });
    let text_has_gap = summary.gaps.iter().any(|g| {
        g.start_ms == spec.gap_start_ms
            && g.end_ms == spec.gap_end_ms
            && g.reason == GapReason::IntentionalFixture
    });
    let text_has_weak_track = summary.peaks.iter().any(|p| {
        p.freq.as_hz().abs_diff(spec.weak_signal_hz) <= 2 * spec.bin_width_hz
            && p.occupancy_fraction >= 0.85
    });
    let text_has_honest_provenance = !summary.source.is_sensor_evidence()
        && tabular.contains("SYNTHETIC")
        && tabular.contains("SENSOR_EVIDENCE  no")
        && tabular.contains("dBFS (uncal)");

    let view_specs: [(&str, RenderConfig, u64); 4] = [
        ("hero_1440x860", RenderConfig::default(), summary.end_ms),
        (
            "paused_1440x860",
            RenderConfig {
                freeze_at_ms: Some(12_000),
                cursor_freq_hz: Some(spec.hop_to_hz),
                ..RenderConfig::default()
            },
            12_000,
        ),
        (
            "compact_800x600",
            RenderConfig {
                width: 800,
                height: 600,
                cursor_freq_hz: None,
                ..RenderConfig::default()
            },
            summary.end_ms,
        ),
        (
            "mono_800x600",
            RenderConfig {
                width: 800,
                height: 600,
                palette: PaletteKind::Mono,
                cursor_freq_hz: None,
                ..RenderConfig::default()
            },
            summary.end_ms,
        ),
    ];

    let mut visual_views = Vec::with_capacity(view_specs.len());
    for (label, cfg, end_ms) in view_specs {
        let fb = render_instrument(&timeline, cfg)?;
        visual_views.push(check_visual_view(
            label,
            &fb,
            cfg.palette,
            &spec,
            summary.start_ms,
            end_ms,
        ));
    }

    let all_checks_passed = text_has_hop
        && text_has_gap
        && text_has_weak_track
        && text_has_honest_provenance
        && visual_views.iter().all(|v| v.passed);

    Ok(ModalityParityReport {
        fixture_id: CANONICAL_FIXTURE_ID,
        summary_sha256_prefix,
        text_has_hop,
        text_has_gap,
        text_has_weak_track,
        text_has_honest_provenance,
        visual_views,
        all_checks_passed,
        human_trial_completed: false,
    })
}

/// Aggregated interpretation statistics for one modality group (`visual` vs `text_summary`).
#[derive(Debug, Clone, PartialEq)]
pub struct ModalityScoreSummary {
    /// Number of scored question responses.
    pub responses: usize,
    /// Number of correct answers (including valid `unknown` on Q4/Q5).
    pub correct: usize,
    /// Number of wrongly asserted observations.
    pub wrongly_asserted: usize,
    /// Number of unable-to-find responses.
    pub unable_to_find: usize,
    /// Accuracy fraction (`correct / responses`).
    pub accuracy: f64,
    /// Wrongly-asserted rate (`wrongly_asserted / responses`).
    pub wrong_assertion_rate: f64,
    /// Median time to a correct answer in seconds, if at least one answer was correct.
    pub median_correct_s: Option<f64>,
    /// Interquartile range (`Q75 - Q25`) of time to a correct answer in seconds.
    pub iqr_correct_s: Option<f64>,
    /// Share of Q4/Q5 unknown-expected questions where the viewer avoided false assertions.
    pub unknown_preserved_rate: Option<f64>,
}

/// Decision rule outcome for the counterbalanced Issue #3 readability study.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StudyDecision {
    /// No participants have completed the trial yet.
    NotYetRun,
    /// Presentation order is unbalanced (`|visual_first - text_first| > 1` or missing one arm).
    ImbalancedOrder,
    /// Visual modality improved interpretation without raising wrong-assertion rate.
    VisualHelps,
    /// Visual modality did not improve interpretation (simplify rather than add display modes).
    NoAdvantageSimplify,
}

impl StudyDecision {
    /// Stable display label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotYetRun => "not_yet_run",
            Self::ImbalancedOrder => "imbalanced_order",
            Self::VisualHelps => "visual_helps",
            Self::NoAdvantageSimplify => "no_advantage_simplify",
        }
    }
}

/// Scored counterbalanced comparison between visual instrument views and `seefi summarize`.
#[derive(Debug, Clone, PartialEq)]
pub struct ReadabilityStudyReport {
    /// Fixture identifier verified against `seefi_canonical_v1`.
    pub fixture_id: String,
    /// Total independent participants scored.
    pub participants: usize,
    /// Participants assigned visual-first order.
    pub visual_first: usize,
    /// Participants assigned text-first order.
    pub text_first: usize,
    /// Aggregated visual-modality metrics.
    pub visual: ModalityScoreSummary,
    /// Aggregated text-summary metrics.
    pub text: ModalityScoreSummary,
    /// Decision under the pre-registered simplify-if-no-advantage rule.
    pub decision: StudyDecision,
    /// Always `false`: simulated scene interpretation never proves live sensor performance.
    pub proves_live_sensor_performance: bool,
}

impl ReadabilityStudyReport {
    /// Format a concise tabular summary of the scored readability study.
    #[must_use]
    pub fn format_text(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(
            s,
            "READABILITY STUDY REPORT (fixture={}, participants={}, order={}/{} visual/text-first, decision={}, proves_live_sensor={})",
            self.fixture_id,
            self.participants,
            self.visual_first,
            self.text_first,
            self.decision.as_str(),
            self.proves_live_sensor_performance,
        );
        for (name, m) in [("visual", &self.visual), ("text_summary", &self.text)] {
            let med = m
                .median_correct_s
                .map_or_else(|| "n/a".to_owned(), |v| format!("{v:.1}s"));
            let unk = m
                .unknown_preserved_rate
                .map_or_else(|| "n/a".to_owned(), |v| format!("{:.1}%", v * 100.0));
            let _ = writeln!(
                s,
                "  {name:<12} n={:<3} correct={:.1}% wrong_assert={:.1}% unable={} median_correct={} unknown_ok={}",
                m.responses,
                m.accuracy * 100.0,
                m.wrong_assertion_rate * 100.0,
                m.unable_to_find,
                med,
                unk,
            );
        }
        s
    }
}

struct TrialRecord {
    modality: StudyModality,
    question: StudyQuestion,
    outcome: ResponseOutcome,
    elapsed_s: f64,
}

fn summarize_modality(trials: &[&TrialRecord]) -> ModalityScoreSummary {
    let responses = trials.len();
    let mut correct = 0usize;
    let mut wrongly_asserted = 0usize;
    let mut unable_to_find = 0usize;
    let mut correct_times = Vec::new();
    let mut unknown_total = 0usize;
    let mut unknown_ok = 0usize;

    for t in trials {
        match t.outcome {
            ResponseOutcome::Correct => {
                correct += 1;
                correct_times.push(t.elapsed_s);
            }
            ResponseOutcome::WronglyAsserted => wrongly_asserted += 1,
            ResponseOutcome::UnableToFind => unable_to_find += 1,
        }
        if t.question.expects_unknown() {
            unknown_total += 1;
            if t.outcome == ResponseOutcome::Correct {
                unknown_ok += 1;
            }
        }
    }
    correct_times.sort_by(f64::total_cmp);
    let median_correct_s = if correct_times.is_empty() {
        None
    } else {
        let mid = correct_times.len() / 2;
        if correct_times.len().is_multiple_of(2) {
            Some(0.5 * (correct_times[mid - 1] + correct_times[mid]))
        } else {
            Some(correct_times[mid])
        }
    };
    let iqr_correct_s = if correct_times.len() >= 4 {
        let q25 = correct_times[correct_times.len() / 4];
        let q75 = correct_times[(3 * correct_times.len()) / 4];
        Some((q75 - q25).max(0.0))
    } else {
        None
    };
    let denom = responses.max(1) as f64;
    ModalityScoreSummary {
        responses,
        correct,
        wrongly_asserted,
        unable_to_find,
        accuracy: correct as f64 / denom,
        wrong_assertion_rate: wrongly_asserted as f64 / denom,
        median_correct_s,
        iqr_correct_s,
        unknown_preserved_rate: (unknown_total > 0)
            .then_some(unknown_ok as f64 / unknown_total as f64),
    }
}

/// Parse and score an offline `seefi.readability-study.v1` JSON response file.
pub fn score_readability_study_json(text: &str) -> Result<ReadabilityStudyReport, CoreError> {
    let bad = |msg: &str| CoreError::Format(format!("readability study: {msg}"));
    let root = Json::parse(text)?;
    let schema = root
        .get("schema")
        .and_then(Json::str)
        .ok_or_else(|| bad("missing string 'schema'"))?;
    if schema != READABILITY_STUDY_SCHEMA {
        return Err(CoreError::Format(format!(
            "readability study: unsupported schema '{schema}' (expected '{READABILITY_STUDY_SCHEMA}')"
        )));
    }
    let fixture_id = root
        .get("fixture_id")
        .and_then(Json::str)
        .ok_or_else(|| bad("missing string 'fixture_id'"))?;
    if fixture_id != CANONICAL_FIXTURE_ID {
        return Err(CoreError::Format(format!(
            "readability study: fixture_id must be '{CANONICAL_FIXTURE_ID}', got '{fixture_id}'"
        )));
    }
    let participants_arr = root
        .get("participants")
        .and_then(Json::arr)
        .ok_or_else(|| bad("missing array 'participants'"))?;

    let mut visual_first = 0usize;
    let mut text_first = 0usize;
    let mut all_trials = Vec::new();

    for p in participants_arr {
        let pid = p
            .get("id")
            .and_then(Json::str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| bad("participant missing non-empty 'id'"))?;
        let order_str = p
            .get("order")
            .and_then(Json::str)
            .ok_or_else(|| bad("participant missing 'order'"))?;
        match StudyOrder::parse(order_str) {
            Some(StudyOrder::VisualFirst) => visual_first += 1,
            Some(StudyOrder::TextFirst) => text_first += 1,
            None => {
                return Err(CoreError::Format(format!(
                    "readability study: participant '{pid}' has invalid order '{order_str}'"
                )));
            }
        }
        let trials = p
            .get("trials")
            .and_then(Json::arr)
            .ok_or_else(|| bad("participant missing array 'trials'"))?;
        let mut saw_visual = false;
        let mut saw_text = false;
        for tr in trials {
            let m_str = tr
                .get("modality")
                .and_then(Json::str)
                .ok_or_else(|| bad("trial missing 'modality'"))?;
            let modality = StudyModality::parse(m_str).ok_or_else(|| {
                CoreError::Format(format!("readability study: unknown modality '{m_str}'"))
            })?;
            let q_str = tr
                .get("question_id")
                .and_then(Json::str)
                .ok_or_else(|| bad("trial missing 'question_id'"))?;
            let question = StudyQuestion::parse(q_str).ok_or_else(|| {
                CoreError::Format(format!("readability study: unknown question_id '{q_str}'"))
            })?;
            let o_str = tr
                .get("outcome")
                .and_then(Json::str)
                .ok_or_else(|| bad("trial missing 'outcome'"))?;
            let outcome = ResponseOutcome::parse(o_str, question).ok_or_else(|| {
                CoreError::Format(format!("readability study: unknown outcome '{o_str}'"))
            })?;
            let elapsed_s = tr
                .get("elapsed_s")
                .and_then(Json::num)
                .filter(|v| v.is_finite() && *v > 0.0 && *v <= 3600.0)
                .ok_or_else(|| bad("trial 'elapsed_s' must be finite in (0, 3600]"))?;
            if modality.is_visual() {
                saw_visual = true;
            } else {
                saw_text = true;
            }
            all_trials.push(TrialRecord {
                modality,
                question,
                outcome,
                elapsed_s,
            });
        }
        if !saw_visual || !saw_text {
            return Err(CoreError::Format(format!(
                "readability study: participant '{pid}' must include paired visual and text_summary trials"
            )));
        }
    }

    let visual_refs: Vec<&TrialRecord> = all_trials
        .iter()
        .filter(|t| t.modality.is_visual())
        .collect();
    let text_refs: Vec<&TrialRecord> = all_trials
        .iter()
        .filter(|t| !t.modality.is_visual())
        .collect();
    let visual = summarize_modality(&visual_refs);
    let text = summarize_modality(&text_refs);

    let participants = participants_arr.len();
    let decision = if participants == 0 {
        StudyDecision::NotYetRun
    } else if visual_first == 0 || text_first == 0 || visual_first.abs_diff(text_first) > 1 {
        StudyDecision::ImbalancedOrder
    } else {
        let faster = match (visual.median_correct_s, text.median_correct_s) {
            (Some(v), Some(t)) => v < t,
            (Some(_), None) => true,
            _ => false,
        };
        let better_accuracy = visual.accuracy > text.accuracy;
        let same_or_better_accuracy = visual.accuracy >= text.accuracy;
        let safe_wrong_assertions = visual.wrong_assertion_rate <= text.wrong_assertion_rate;
        if same_or_better_accuracy && safe_wrong_assertions && (better_accuracy || faster) {
            StudyDecision::VisualHelps
        } else {
            StudyDecision::NoAdvantageSimplify
        }
    };

    Ok(ReadabilityStudyReport {
        fixture_id: fixture_id.to_owned(),
        participants,
        visual_first,
        text_first,
        visual,
        text,
        decision,
        proves_live_sensor_performance: false,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn canonical_modality_parity_passes_across_text_and_all_four_visual_views() {
        let report = verify_canonical_modality_parity().unwrap();
        assert!(report.all_checks_passed, "{}", report.format_text());
        assert!(!report.human_trial_completed);
        assert!(report.text_has_hop);
        assert!(report.text_has_gap);
        assert!(report.text_has_weak_track);
        assert!(report.text_has_honest_provenance);
        assert_eq!(report.visual_views.len(), 4);
        for v in &report.visual_views {
            assert!(v.passed, "view {} failed: {v:?}", v.label);
        }
    }

    #[test]
    fn scorer_reports_not_yet_run_and_rejects_imbalanced_order_and_wrong_assertions() {
        let empty = format!(
            r#"{{"schema":"{READABILITY_STUDY_SCHEMA}","fixture_id":"{CANONICAL_FIXTURE_ID}","participants":[]}}"#
        );
        let r_empty = score_readability_study_json(&empty).unwrap();
        assert_eq!(r_empty.decision, StudyDecision::NotYetRun);
        assert!(!r_empty.proves_live_sensor_performance);

        // Imbalanced order (2 visual_first, 0 text_first) cannot declare visual_helps.
        let imbalanced = format!(
            r#"{{
              "schema":"{READABILITY_STUDY_SCHEMA}",
              "fixture_id":"{CANONICAL_FIXTURE_ID}",
              "participants":[
                {{"id":"p1","order":"visual_first","trials":[
                  {{"modality":"visual_radio_light","question_id":"q1_hop","outcome":"correct","elapsed_s":8.0}},
                  {{"modality":"text_summary","question_id":"q1_hop","outcome":"correct","elapsed_s":15.0}}
                ]}},
                {{"id":"p2","order":"visual_first","trials":[
                  {{"modality":"visual_high_contrast_mono","question_id":"q2_gap_vs_quiet","outcome":"correct","elapsed_s":6.0}},
                  {{"modality":"text_summary","question_id":"q2_gap_vs_quiet","outcome":"correct","elapsed_s":12.0}}
                ]}}
              ]
            }}"#
        );
        let r_imb = score_readability_study_json(&imbalanced).unwrap();
        assert_eq!(r_imb.decision, StudyDecision::ImbalancedOrder);

        // Balanced study where visual raises wrong assertions must recommend simplify.
        let worse_wrong = format!(
            r#"{{
              "schema":"{READABILITY_STUDY_SCHEMA}",
              "fixture_id":"{CANONICAL_FIXTURE_ID}",
              "participants":[
                {{"id":"p1","order":"visual_first","trials":[
                  {{"modality":"visual_radio_light","question_id":"q4_sensor_evidence","outcome":"wrongly_asserted","elapsed_s":5.0}},
                  {{"modality":"text_summary","question_id":"q4_sensor_evidence","outcome":"valid_unknown","elapsed_s":11.0}}
                ]}},
                {{"id":"p2","order":"text_first","trials":[
                  {{"modality":"visual_compact_800","question_id":"q5_gap_interior_unknown","outcome":"valid_unknown","elapsed_s":6.0}},
                  {{"modality":"text_summary","question_id":"q5_gap_interior_unknown","outcome":"valid_unknown","elapsed_s":9.0}}
                ]}}
              ]
            }}"#
        );
        let r_bad = score_readability_study_json(&worse_wrong).unwrap();
        assert_eq!(r_bad.decision, StudyDecision::NoAdvantageSimplify);
        assert!(r_bad.visual.wrong_assertion_rate > r_bad.text.wrong_assertion_rate);
    }

    #[test]
    fn scorer_accepts_balanced_study_with_valid_unknown_and_faster_accurate_visual() {
        let balanced = format!(
            r#"{{
              "schema":"{READABILITY_STUDY_SCHEMA}",
              "fixture_id":"{CANONICAL_FIXTURE_ID}",
              "participants":[
                {{"id":"p1","order":"visual_first","trials":[
                  {{"modality":"visual_radio_light","question_id":"q1_hop","outcome":"correct","elapsed_s":9.5}},
                  {{"modality":"visual_radio_light","question_id":"q4_sensor_evidence","outcome":"valid_unknown","elapsed_s":6.0}},
                  {{"modality":"text_summary","question_id":"q1_hop","outcome":"correct","elapsed_s":18.0}},
                  {{"modality":"text_summary","question_id":"q4_sensor_evidence","outcome":"valid_unknown","elapsed_s":10.0}}
                ]}},
                {{"id":"p2","order":"text_first","trials":[
                  {{"modality":"visual_high_contrast_mono","question_id":"q2_gap_vs_quiet","outcome":"correct","elapsed_s":7.0}},
                  {{"modality":"visual_high_contrast_mono","question_id":"q5_gap_interior_unknown","outcome":"valid_unknown","elapsed_s":5.5}},
                  {{"modality":"text_summary","question_id":"q2_gap_vs_quiet","outcome":"unable_to_find","elapsed_s":25.0}},
                  {{"modality":"text_summary","question_id":"q5_gap_interior_unknown","outcome":"valid_unknown","elapsed_s":11.0}}
                ]}}
              ]
            }}"#
        );
        let r = score_readability_study_json(&balanced).unwrap();
        assert_eq!(r.participants, 2);
        assert_eq!(r.decision, StudyDecision::VisualHelps);
        assert_eq!(r.visual.unknown_preserved_rate, Some(1.0));
        assert_eq!(r.text.unable_to_find, 1);
        assert!(!r.proves_live_sensor_performance);
    }
}
