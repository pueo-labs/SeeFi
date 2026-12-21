//! Four frozen transparent non-ML Wi-Fi CSI change detectors (Track 2 / Issue #1).
//!
//! All four detectors share:
//! 1. **Nyquist cadence & outage abstention guard** (`Abstain(InsufficientPacketRate | LinkOutage)`),
//! 2. **Multiplicative-AGC-invariant L2 amplitude normalization**,
//! 3. **Day-1 frozen quiet-baseline layout-drift abstention gate** (`Abstain(BaselineDriftUnqualified)`).
//!
//! Algorithms implemented in strictly zero-dependency pure Rust:
//! - **B1 (`b1-espectre-mvs`):** Guard-excluded NBVI quiet-subcarrier selection + spatial turbulence
//!   + Hampel MAD clipping + Moving Variance Segmentation (`francescopace/espectre` lineage).
//! - **B2 (`b2-rmt-eigen`):** Marchenko–Pastur / BBP subspace leading-eigenvalue ratio
//!   `lambda_1 / mean(lambda)` via pure-Rust cyclic Jacobi symmetric eigensolver.
//! - **B3 (`b3-widetect-acf`):** WiDetect mean-centered short-lag temporal autocorrelation `T_ACF`.
//! - **B4 (`b4-cusum-glrt`):** Page's (1954) sequential CUSUM over Day-1 whitened innovation energy.

use crate::csi::{AbstainReason, MotionVerdict};
use crate::csi_frame::{CsiFrame, CsiSession};
use crate::error::CoreError;

/// Identifiers for the four frozen Issue #1 non-ML baseline detectors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BaselineKind {
    /// B1: NBVI subcarrier selection + spatial turbulence + Hampel MAD + Moving Variance.
    EspectreMvs,
    /// B2: Marchenko–Pastur / BBP subspace leading-eigenvalue ratio (cyclic Jacobi).
    RmtEigenRatio,
    /// B3: WiDetect mean-centered short-lag temporal autocorrelation.
    WiDetectAcf,
    /// B4: Page's sequential CUSUM on Day-1 whitened subcarrier variance.
    PageCusum,
}

impl BaselineKind {
    /// Canonical stable baseline identifier recorded in verdicts and receipts.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::EspectreMvs => "b1-espectre-mvs",
            Self::RmtEigenRatio => "b2-rmt-eigen",
            Self::WiDetectAcf => "b3-widetect-acf",
            Self::PageCusum => "b4-cusum-glrt",
        }
    }

    /// All four frozen baselines in canonical evaluation order.
    pub const ALL: [Self; 4] = [
        Self::EspectreMvs,
        Self::RmtEigenRatio,
        Self::WiDetectAcf,
        Self::PageCusum,
    ];

    /// Detector with this identifier.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.id() == id)
    }
}

/// Day-1 calibrated and permanently frozen baseline parameters (never retuned on Day 2+).
#[derive(Debug, Clone, PartialEq)]
pub struct FrozenBaseline {
    /// Detector family.
    pub kind: BaselineKind,
    /// Sliding window length in CSI frames (e.g., `64` frames = `320 ms` at `200 Hz`).
    pub window_frames: usize,
    /// Window hop stride in frames (e.g., `16` frames = `80 ms`).
    pub stride_frames: usize,
    /// Minimum qualified packet rate in Hz (below this -> `Abstain(InsufficientPacketRate)`).
    pub min_packet_rate_hz: f64,
    /// Maximum allowed inter-frame gap in milliseconds (above this -> `Abstain(LinkOutage)`).
    pub max_gap_ms: f64,
    /// Indices of NBVI-selected quiet subcarriers (`K = 12`).
    pub selected_subcarriers: Vec<usize>,
    /// Day-1 quiet mean of L2-normalized amplitude per subcarrier (for drift gate & whitening).
    pub quiet_mean_profile: Vec<f64>,
    /// Day-1 quiet std of L2-normalized amplitude per subcarrier.
    pub quiet_std_profile: Vec<f64>,
    /// Frozen maximum L2 static-profile drift before declaring `Abstain(BaselineDriftUnqualified)`.
    pub max_static_profile_drift: f64,
    /// Frozen decision threshold calibrated from Day-1 quiet windows.
    pub threshold: f64,
    /// Page CUSUM reference drift `kappa` (used by B4).
    pub cusum_kappa: f64,
}

/// One scored window verdict along a session timeline.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowVerdict {
    /// Start timestamp of this window in monotonic milliseconds.
    pub window_start_ms: u64,
    /// End timestamp of this window in monotonic milliseconds.
    pub window_end_ms: u64,
    /// Tri-state detector decision (`ChangeDetected`, `NoChangeDetected`, or `Abstain`).
    pub verdict: MotionVerdict,
}

/// Calibrate and freeze a baseline detector strictly on Day-1 quiet sessions (`H0`).
pub fn calibrate_and_freeze(
    kind: BaselineKind,
    day1_quiet_sessions: &[&CsiSession],
) -> Result<FrozenBaseline, CoreError> {
    let window_frames = 64usize;
    let stride_frames = 16usize;

    let mut norm_frames: Vec<Vec<f64>> = Vec::new();
    for s in day1_quiet_sessions {
        for f in &s.frames {
            norm_frames.push(f.normalized_amplitudes());
        }
    }
    if norm_frames.len() < window_frames {
        return Err(CoreError::Format(
            "insufficient Day-1 quiet frames for baseline calibration".to_owned(),
        ));
    }
    let k_total = norm_frames[0].len();
    if k_total < 8 {
        return Err(CoreError::Format(
            "CSI frame requires at least 8 subcarriers".to_owned(),
        ));
    }

    // Compute per-subcarrier quiet mean, std, and NBVI (coefficient of variation sigma/mu).
    let mut quiet_mean = vec![0.0_f64; k_total];
    let mut quiet_std = vec![0.0_f64; k_total];
    let n_f = norm_frames.len() as f64;
    for row in &norm_frames {
        for (k, &v) in row.iter().enumerate() {
            if k < k_total {
                quiet_mean[k] += v;
            }
        }
    }
    for m in &mut quiet_mean {
        *m /= n_f;
    }
    for row in &norm_frames {
        for (k, &v) in row.iter().enumerate() {
            if k < k_total {
                let d = v - quiet_mean[k];
                quiet_std[k] += d * d;
            }
        }
    }
    for s in &mut quiet_std {
        *s = (*s / (n_f - 1.0).max(1.0)).sqrt().max(1e-6);
    }

    // Stratified guard-excluded NBVI selection: skip edge guard carriers (first 4 and last 4),
    // divide the active band into up to 12 strata, and select the lowest-CV (sigma_k / mu_k)
    // subcarrier in each stratum so the 12 carriers span the full 20 MHz dispersion.
    // Real ESP32 frames also carry DC and guard nulls in the middle of the buffer. Those hold no
    // signal, so only carriers above 5% of the median quiet amplitude are candidates.
    let guard = if k_total >= 24 { 4 } else { 0 };
    let null_floor = 0.05 * median_f64(&quiet_mean);
    let active: Vec<usize> = (guard..k_total - guard)
        .filter(|&k| quiet_mean[k] > null_floor)
        .collect();
    if active.is_empty() {
        return Err(CoreError::Format(
            "Day-1 quiet frames contain no active subcarriers".to_owned(),
        ));
    }
    let active_len = active.len();
    let k_sel = 12usize.min(active_len);
    let mut selected_subcarriers = Vec::with_capacity(k_sel);
    for s_idx in 0..k_sel {
        let lo = (s_idx * active_len) / k_sel;
        let hi = ((s_idx + 1) * active_len) / k_sel;
        let mut best_k = active[lo];
        let mut best_cv = f64::INFINITY;
        for &k in &active[lo..hi] {
            let cv = quiet_std[k] / quiet_mean[k].max(1e-6);
            if cv < best_cv {
                best_cv = cv;
                best_k = k;
            }
        }
        selected_subcarriers.push(best_k);
    }

    // Estimate quiet static-profile drift ceiling and raw Day-1 quiet score distribution.
    let mut quiet_scores = Vec::new();
    let mut quiet_innovations = Vec::new();
    let mut quiet_drifts = Vec::new();
    let mut cusum_state = 0.0_f64;
    let mut tmp_cfg = FrozenBaseline {
        kind,
        window_frames,
        stride_frames,
        min_packet_rate_hz: 100.0,
        max_gap_ms: 50.0,
        selected_subcarriers,
        quiet_mean_profile: quiet_mean,
        quiet_std_profile: quiet_std,
        max_static_profile_drift: 1.0,
        threshold: f64::INFINITY,
        cusum_kappa: 1.5,
    };

    for s in day1_quiet_sessions {
        let mut idx = window_frames;
        while idx <= s.frames.len() {
            let win = &s.frames[idx - window_frames..idx];
            let norms: Vec<Vec<f64>> = win.iter().map(CsiFrame::normalized_amplitudes).collect();
            quiet_drifts.push(profile_l2_drift(&norms, &tmp_cfg.quiet_mean_profile));
            if kind == BaselineKind::PageCusum {
                quiet_innovations.push(whitened_window_energy(
                    &norms,
                    &tmp_cfg.selected_subcarriers,
                    &tmp_cfg.quiet_mean_profile,
                    &tmp_cfg.quiet_std_profile,
                ));
            } else {
                let score = compute_window_score(&tmp_cfg, &norms, &mut cusum_state);
                quiet_scores.push(score);
            }
            idx += stride_frames;
        }
    }

    let drift_max = quiet_drifts
        .iter()
        .copied()
        .fold(0.0_f64, f64::max)
        .max(0.010);
    // Allow 4.5x Day-1 quiet max drift (floor 0.05) for benign diurnal thermal drift
    // while reliably catching >= lambda/2 furniture/antenna displacement.
    tmp_cfg.max_static_profile_drift = (drift_max * 4.5).max(0.05);

    // Freeze threshold above Day-1 quiet score distribution.
    tmp_cfg.threshold = match kind {
        BaselineKind::EspectreMvs => {
            let (mu_q, sd_q, max_q) = mean_std_max(&quiet_scores);
            (mu_q + 5.5 * sd_q).max(max_q * 2.2).max(1e-5)
        }
        BaselineKind::RmtEigenRatio => {
            let (mu_q, sd_q, max_q) = mean_std_max(&quiet_scores);
            (mu_q + 5.5 * sd_q).max(max_q * 1.40).max(2.2)
        }
        BaselineKind::WiDetectAcf => {
            let (mu_q, sd_q, max_q) = mean_std_max(&quiet_scores);
            (mu_q + 5.0 * sd_q).max(max_q * 1.6).max(0.25)
        }
        BaselineKind::PageCusum => {
            // Calibrate Page's kappa directly from Day-1 quiet whitened innovation energy.
            let (mu_z, sd_z, max_z) = mean_std_max(&quiet_innovations);
            tmp_cfg.cusum_kappa = (mu_z + 2.5 * sd_z).max(max_z * 1.15).max(1.25);
            let mut c = 0.0_f64;
            let mut max_c = 0.0_f64;
            for s in day1_quiet_sessions {
                let mut idx = window_frames;
                while idx <= s.frames.len() {
                    let win = &s.frames[idx - window_frames..idx];
                    let norms: Vec<Vec<f64>> =
                        win.iter().map(CsiFrame::normalized_amplitudes).collect();
                    let val = compute_window_score(&tmp_cfg, &norms, &mut c);
                    max_c = max_c.max(val);
                    idx += stride_frames;
                }
            }
            (max_c * 3.0).max(4.0)
        }
    };

    Ok(tmp_cfg)
}

/// Evaluate a complete session blindly using a permanently frozen Day-1 baseline.
#[must_use]
pub fn score_session(cfg: &FrozenBaseline, session: &CsiSession) -> Vec<WindowVerdict> {
    let mut verdicts = Vec::new();
    if cfg.window_frames == 0 || cfg.stride_frames == 0 || session.frames.len() < cfg.window_frames
    {
        let t_ms = session
            .frames
            .last()
            .map_or(0, |f| f.timestamp.monotonic.as_ns() / 1_000_000);
        verdicts.push(WindowVerdict {
            window_start_ms: 0,
            window_end_ms: t_ms,
            verdict: MotionVerdict::Abstain(AbstainReason::InsufficientPacketRate),
        });
        return verdicts;
    }

    let mut cusum_state = 0.0_f64;
    let mut idx = cfg.window_frames;
    while idx <= session.frames.len() {
        let win = &session.frames[idx - cfg.window_frames..idx];
        let start_ms = win[0].timestamp.monotonic.as_ns() / 1_000_000;
        let end_ms = win[win.len() - 1].timestamp.monotonic.as_ns() / 1_000_000;

        // Gate 1: Nyquist packet rate & max inter-frame gap check.
        if let Some(reason) = check_cadence_guard(win, cfg.min_packet_rate_hz, cfg.max_gap_ms) {
            cusum_state = 0.0;
            verdicts.push(WindowVerdict {
                window_start_ms: start_ms,
                window_end_ms: end_ms,
                verdict: MotionVerdict::Abstain(reason),
            });
            idx += cfg.stride_frames;
            continue;
        }

        let norms: Vec<Vec<f64>> = win.iter().map(CsiFrame::normalized_amplitudes).collect();

        // Gate 2: Static baseline drift check (detects >= lambda/2 room/antenna shift when static).
        let drift = profile_l2_drift(&norms, &cfg.quiet_mean_profile);
        let dyn_std = mean_temporal_std(&norms, &cfg.selected_subcarriers);
        // If mean profile shifted radically from Day-1 baseline AND temporal dynamics are quiet
        // (i.e. static new room geometry, not active transient motion), trip BaselineDriftUnqualified!
        if drift > cfg.max_static_profile_drift && dyn_std < 0.025 {
            cusum_state = 0.0;
            verdicts.push(WindowVerdict {
                window_start_ms: start_ms,
                window_end_ms: end_ms,
                verdict: MotionVerdict::Abstain(AbstainReason::BaselineDriftUnqualified),
            });
            idx += cfg.stride_frames;
            continue;
        }

        let score = compute_window_score(cfg, &norms, &mut cusum_state);
        let verdict = if score > cfg.threshold {
            MotionVerdict::ChangeDetected {
                score,
                baseline_id: cfg.kind.id(),
            }
        } else {
            MotionVerdict::NoChangeDetected {
                score,
                baseline_id: cfg.kind.id(),
            }
        };
        verdicts.push(WindowVerdict {
            window_start_ms: start_ms,
            window_end_ms: end_ms,
            verdict,
        });
        idx += cfg.stride_frames;
    }

    verdicts
}

fn check_cadence_guard(
    win: &[CsiFrame],
    min_rate_hz: f64,
    max_gap_ms: f64,
) -> Option<AbstainReason> {
    if win.len() < 2 {
        return Some(AbstainReason::InsufficientPacketRate);
    }
    let t0 = win[0].timestamp.monotonic.as_ns();
    let t1 = win[win.len() - 1].timestamp.monotonic.as_ns();
    if t1 <= t0 {
        return Some(AbstainReason::LinkOutage);
    }
    let span_s = ((t1 - t0) as f64) / 1_000_000_000.0;
    let rate_hz = ((win.len() - 1) as f64) / span_s;

    let mut max_dt_ms = 0.0_f64;
    for pair in win.windows(2) {
        let dt_ns = pair[1]
            .timestamp
            .monotonic
            .as_ns()
            .saturating_sub(pair[0].timestamp.monotonic.as_ns());
        max_dt_ms = max_dt_ms.max((dt_ns as f64) / 1_000_000.0);
    }
    if max_dt_ms > max_gap_ms {
        return Some(AbstainReason::LinkOutage);
    }
    if rate_hz < min_rate_hz {
        return Some(AbstainReason::InsufficientPacketRate);
    }
    None
}

fn profile_l2_drift(norms: &[Vec<f64>], ref_mean: &[f64]) -> f64 {
    if norms.is_empty() || ref_mean.is_empty() {
        return 0.0;
    }
    let k_len = ref_mean.len().min(norms[0].len());
    let mut win_mean = vec![0.0_f64; k_len];
    for row in norms {
        for (k, slot) in win_mean.iter_mut().enumerate() {
            *slot += row.get(k).copied().unwrap_or(0.0);
        }
    }
    let inv = 1.0 / (norms.len() as f64);
    let mut sq = 0.0_f64;
    for k in 0..k_len {
        let d = win_mean[k] * inv - ref_mean[k];
        sq += d * d;
    }
    sq.sqrt()
}

fn mean_temporal_std(norms: &[Vec<f64>], selected: &[usize]) -> f64 {
    if norms.len() < 2 || selected.is_empty() {
        return 0.0;
    }
    let n = norms.len() as f64;
    let mut sum_std = 0.0_f64;
    for &k in selected {
        let mu: f64 = norms
            .iter()
            .map(|r| r.get(k).copied().unwrap_or(0.0))
            .sum::<f64>()
            / n;
        let var: f64 = norms
            .iter()
            .map(|r| {
                let d = r.get(k).copied().unwrap_or(0.0) - mu;
                d * d
            })
            .sum::<f64>()
            / (n - 1.0);
        sum_std += var.sqrt();
    }
    sum_std / (selected.len() as f64)
}

fn compute_window_score(cfg: &FrozenBaseline, norms: &[Vec<f64>], cusum_state: &mut f64) -> f64 {
    match cfg.kind {
        BaselineKind::EspectreMvs => score_espectre_mvs(norms, &cfg.selected_subcarriers),
        BaselineKind::RmtEigenRatio => score_rmt_eigen_ratio(norms, &cfg.selected_subcarriers),
        BaselineKind::WiDetectAcf => score_widetect_acf(norms, &cfg.selected_subcarriers),
        BaselineKind::PageCusum => {
            // Whitened mean squared innovation across selected subcarriers.
            let z = whitened_window_energy(
                norms,
                &cfg.selected_subcarriers,
                &cfg.quiet_mean_profile,
                &cfg.quiet_std_profile,
            );
            *cusum_state = (*cusum_state + (z - cfg.cusum_kappa)).max(0.0);
            *cusum_state
        }
    }
}

/// B1 (`ESPectre`-inspired): spatial turbulence -> Hampel MAD clip -> Moving Variance.
fn score_espectre_mvs(norms: &[Vec<f64>], selected: &[usize]) -> f64 {
    if norms.len() < 4 || selected.is_empty() {
        return 0.0;
    }
    // Spatial turbulence per frame: std across selected normalized subcarriers.
    let mut turb = Vec::with_capacity(norms.len());
    let k_f = selected.len() as f64;
    for row in norms {
        let mu: f64 = selected
            .iter()
            .map(|&k| row.get(k).copied().unwrap_or(0.0))
            .sum::<f64>()
            / k_f;
        let var: f64 = selected
            .iter()
            .map(|&k| {
                let d = row.get(k).copied().unwrap_or(0.0) - mu;
                d * d
            })
            .sum::<f64>()
            / k_f;
        turb.push(var.sqrt());
    }

    // Hampel MAD outlier clipping (3.0 * 1.4826 * MAD).
    let med = median_f64(&turb);
    let abs_dev: Vec<f64> = turb.iter().map(|&v| (v - med).abs()).collect();
    let mad = median_f64(&abs_dev);
    let sigma = 1.4826 * mad;
    let cleaned: Vec<f64> = if sigma > 1e-12 {
        let bound = 3.0 * sigma;
        turb.iter()
            .map(|&v| if (v - med).abs() > bound { med } else { v })
            .collect()
    } else {
        turb
    };

    // Moving variance of cleaned turbulence series.
    let mu: f64 = cleaned.iter().sum::<f64>() / (cleaned.len() as f64);
    let var: f64 = cleaned
        .iter()
        .map(|&v| {
            let d = v - mu;
            d * d
        })
        .sum::<f64>()
        / ((cleaned.len() - 1) as f64);
    var * 1_000_000.0 // scale for readable tabular reporting
}

/// B2 (RMT Subspace): Marchenko–Pastur / BBP leading eigenvalue ratio `lambda_1 / mean(lambda)`
/// computed via a zero-dependency pure-Rust cyclic Jacobi symmetric eigensolver.
fn score_rmt_eigen_ratio(norms: &[Vec<f64>], selected: &[usize]) -> f64 {
    let p = selected.len();
    let n = norms.len();
    if p < 2 || n < 4 {
        return 1.0;
    }

    let mut means = vec![0.0_f64; p];
    for row in norms {
        for (j, &k) in selected.iter().enumerate() {
            means[j] += row.get(k).copied().unwrap_or(0.0);
        }
    }
    for m in &mut means {
        *m /= n as f64;
    }

    // Symmetric sample covariance S (p x p).
    let mut cov = vec![0.0_f64; p * p];
    let inv_n = 1.0 / ((n - 1) as f64);
    for row in norms {
        for i in 0..p {
            let xi = row.get(selected[i]).copied().unwrap_or(0.0) - means[i];
            for j in i..p {
                let xj = row.get(selected[j]).copied().unwrap_or(0.0) - means[j];
                cov[i * p + j] += xi * xj * inv_n;
            }
        }
    }
    for i in 0..p {
        for j in (i + 1)..p {
            cov[j * p + i] = cov[i * p + j];
        }
    }

    let trace: f64 = (0..p).map(|i| cov[i * p + i]).sum();
    if trace <= 1e-18 || !trace.is_finite() {
        return 1.0;
    }

    let eigs = jacobi_symmetric_eigenvalues(cov, p);
    let max_eig = eigs.into_iter().fold(0.0_f64, f64::max);
    let mean_eig = trace / (p as f64);
    max_eig / mean_eig.max(1e-18)
}

/// Pure-Rust cyclic Jacobi eigensolver for small symmetric real matrices (`p <= 32`).
pub(crate) fn jacobi_symmetric_eigenvalues(mut a: Vec<f64>, n: usize) -> Vec<f64> {
    for _sweep in 0..24 {
        let mut max_off = 0.0_f64;
        for p in 0..n {
            for q in (p + 1)..n {
                let apq = a[p * n + q];
                max_off = max_off.max(apq.abs());
                if apq.abs() < 1e-15 {
                    continue;
                }
                let app = a[p * n + p];
                let aqq = a[q * n + q];
                let tau = (aqq - app) / (2.0 * apq);
                let t = if tau >= 0.0 {
                    1.0 / (tau + (1.0 + tau * tau).sqrt())
                } else {
                    -1.0 / (-tau + (1.0 + tau * tau).sqrt())
                };
                let c = 1.0 / (1.0 + t * t).sqrt();
                let s = t * c;

                a[p * n + p] = app - t * apq;
                a[q * n + q] = aqq + t * apq;
                a[p * n + q] = 0.0;
                a[q * n + p] = 0.0;

                for r in 0..n {
                    if r != p && r != q {
                        let arp = a[r * n + p];
                        let arq = a[r * n + q];
                        let nrp = c * arp - s * arq;
                        let nrq = s * arp + c * arq;
                        a[r * n + p] = nrp;
                        a[p * n + r] = nrp;
                        a[r * n + q] = nrq;
                        a[q * n + r] = nrq;
                    }
                }
            }
        }
        if max_off < 1e-12 {
            break;
        }
    }
    (0..n).map(|i| a[i * n + i]).collect()
}

/// B3 (WiDetect): mean-centered short-lag temporal autocorrelation across selected subcarriers.
///
/// Under pure i.i.d. white noise (even if noise power surges!), lag-1 ACF stays near 0.0;
/// physical Doppler motion produces smooth sub-coherence-time variation driving ACF toward +1.0.
fn score_widetect_acf(norms: &[Vec<f64>], selected: &[usize]) -> f64 {
    let n = norms.len();
    if n < 6 || selected.is_empty() {
        return 0.0;
    }
    let lag = 2usize; // 10 ms at 200 Hz -> well inside indoor coherence time, rejects fast fan jitter
    let mut sum_acf = 0.0_f64;
    let mut valid_k = 0usize;

    for &k in selected {
        let series: Vec<f64> = norms
            .iter()
            .map(|r| r.get(k).copied().unwrap_or(0.0))
            .collect();
        let mu = series.iter().sum::<f64>() / (n as f64);
        let denom: f64 = series.iter().map(|&x| (x - mu) * (x - mu)).sum();
        if denom <= 1e-18 {
            continue;
        }
        let mut numer = 0.0_f64;
        for t in 0..(n - lag) {
            numer += (series[t] - mu) * (series[t + lag] - mu);
        }
        sum_acf += (numer / denom).clamp(-1.0, 1.0);
        valid_k += 1;
    }
    if valid_k == 0 {
        0.0
    } else {
        sum_acf / (valid_k as f64)
    }
}

fn whitened_window_energy(
    norms: &[Vec<f64>],
    selected: &[usize],
    _quiet_mean: &[f64],
    quiet_std: &[f64],
) -> f64 {
    if norms.len() < 2 || selected.is_empty() {
        return 0.0;
    }
    let n = norms.len() as f64;
    let mut sum_ratio = 0.0_f64;
    for &k in selected {
        let series_mean: f64 = norms
            .iter()
            .map(|r| r.get(k).copied().unwrap_or(0.0))
            .sum::<f64>()
            / n;
        let var: f64 = norms
            .iter()
            .map(|r| {
                let d = r.get(k).copied().unwrap_or(0.0) - series_mean;
                d * d
            })
            .sum::<f64>()
            / (n - 1.0);
        let ref_var = quiet_std.get(k).copied().unwrap_or(1e-4).powi(2).max(1e-12);
        sum_ratio += var / ref_var;
    }
    sum_ratio / (selected.len() as f64)
}

fn median_f64(vals: &[f64]) -> f64 {
    if vals.is_empty() {
        return 0.0;
    }
    let mut sorted = vals.to_vec();
    sorted.sort_by(f64::total_cmp);
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        sorted[mid]
    } else {
        0.5 * (sorted[mid - 1] + sorted[mid])
    }
}

fn mean_std_max(vals: &[f64]) -> (f64, f64, f64) {
    if vals.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    let n = vals.len() as f64;
    let mu = vals.iter().sum::<f64>() / n;
    let var = vals
        .iter()
        .map(|&v| {
            let d = v - mu;
            d * d
        })
        .sum::<f64>()
        / (n - 1.0).max(1.0);
    let max_v = vals.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    (mu, var.sqrt(), max_v)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::{BaselineKind, calibrate_and_freeze, jacobi_symmetric_eigenvalues, score_session};
    use crate::csi::{AbstainReason, MotionVerdict};
    use crate::csi_fixture::generate_synthetic_csi_bank;
    use crate::csi_frame::CsiSessionLabel;

    #[test]
    fn jacobi_eigensolver_matches_known_analytic_eigenvalues() {
        // Symmetric 3x3 matrix [[2, 1, 0], [1, 2, 1], [0, 1, 2]]
        // Exact eigenvalues: 2 - sqrt(2), 2, 2 + sqrt(2)
        let m = vec![2.0, 1.0, 0.0, 1.0, 2.0, 1.0, 0.0, 1.0, 2.0];
        let mut eigs = jacobi_symmetric_eigenvalues(m, 3);
        eigs.sort_by(f64::total_cmp);
        assert!((eigs[0] - (2.0 - 2.0_f64.sqrt())).abs() < 1e-9);
        assert!((eigs[1] - 2.0).abs() < 1e-9);
        assert!((eigs[2] - (2.0 + 2.0_f64.sqrt())).abs() < 1e-9);
    }

    #[test]
    fn all_four_frozen_baselines_detect_radial_reject_agc_and_abstain_on_faults() {
        let bank = generate_synthetic_csi_bank().unwrap();
        let day1_quiet: Vec<_> = bank
            .day1_calibration
            .iter()
            .filter(|s| {
                matches!(
                    s.label,
                    CsiSessionLabel::QuietEmpty | CsiSessionLabel::QuietStaticObject
                )
            })
            .collect();

        for kind in BaselineKind::ALL {
            let frozen = calibrate_and_freeze(kind, &day1_quiet).unwrap();

            // Must detect Day-2 radial cylinder motion with zero retuning.
            let radial = bank
                .day2_holdout
                .iter()
                .find(|s| s.label == CsiSessionLabel::FixtureMotionRadial)
                .unwrap();
            let rad_verdicts = score_session(&frozen, radial);
            assert!(
                rad_verdicts
                    .iter()
                    .any(|w| matches!(w.verdict, MotionVerdict::ChangeDetected { .. })),
                "{} failed to detect Day-2 radial motion",
                kind.id()
            );

            // Must NOT false-alarm on discrete +3 dB AGC steps.
            let agc = bank
                .day2_holdout
                .iter()
                .find(|s| s.label == CsiSessionLabel::NegativeControlAgcJump)
                .unwrap();
            let agc_verdicts = score_session(&frozen, agc);
            let agc_fa = agc_verdicts
                .iter()
                .filter(|w| matches!(w.verdict, MotionVerdict::ChangeDetected { .. }))
                .count();
            assert_eq!(agc_fa, 0, "{} false-alarmed on AGC jump", kind.id());

            // Must ABSTAIN on low packet rate (< 100 Hz).
            let drop = bank
                .day2_holdout
                .iter()
                .find(|s| s.label == CsiSessionLabel::NegativeControlPacketDrop)
                .unwrap();
            let drop_verdicts = score_session(&frozen, drop);
            assert!(
                drop_verdicts.iter().all(|w| matches!(
                    w.verdict,
                    MotionVerdict::Abstain(AbstainReason::InsufficientPacketRate)
                )),
                "{} failed to abstain on packet-rate drop",
                kind.id()
            );

            // Must ABSTAIN on >= lambda/2 static layout shift.
            let shift = bank
                .day2_holdout
                .iter()
                .find(|s| s.label == CsiSessionLabel::NegativeControlLayoutShift)
                .unwrap();
            let shift_verdicts = score_session(&frozen, shift);
            assert!(
                shift_verdicts.iter().all(|w| matches!(
                    w.verdict,
                    MotionVerdict::Abstain(AbstainReason::BaselineDriftUnqualified)
                )),
                "{} failed to abstain on layout shift",
                kind.id()
            );
        }
    }
}
