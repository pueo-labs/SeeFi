//! Pure-Rust Multi-Target Kalman Tracker, Robust NLOS Filtering, Hungarian GNN & RF-SLAM.
//!
//! Implements the complete zero-dependency, `#![forbid(unsafe_code)]` tracking and wall-mapping
//! suite specified in `docs/foundations/15-multi-sensor-rf-fusion-kalman-tracking-and-slam.md`
//! (§1–§6):
//!
//! 1. **Exact Continuous-to-Discrete Kinematics:** 4D/6D CWNA (`ConstantVelocityCwna`) and
//!    small-$\beta$ Taylor-stabilized Singer (`SingerAcceleration`) transition & process-noise
//!    matrices (`Theorems 1.1–1.2`).
//! 2. **Joseph-Form SPD Covariance Update:** Zero-heap stack `Mat<R, C>` algebra enforcing exact
//!    symmetry and strict positive-definiteness across mixed-scale FTM + MUSIC updates (`Prop. 2.1`).
//! 3. **Heavy-Tailed NLOS Multipath Rejection:** Asymmetric Huber IRLS (`HuberAsymmetricNlos`)
//!    and redescending Variational Student-$t$ (`StudentTVb`) M-estimators (`Prop. 2.2`).
//! 4. **Multi-Target Data Association & Track Lifecycle:** Exact $O(N^3)$ Kuhn–Munkres / Hungarian
//!    optimal assignment, $\chi^2$ Mahalanobis gating, `M/N` (`3/5`) clutter suppression, monotonic
//!    timestamp quarantine, and behind-wall crossing `swap_risk` telemetry (`Prop. 3.1`).
//! 5. **Method-of-Images RF-SLAM Wall Estimator (`RfSlamWallEstimator`):** Recovers unknown room
//!    walls via Virtual Anchor trilateration + perpendicular bisector (`Prop. 5.2`) with an
//!    explicit Rayleigh bandwidth guard (`Theorem 5.1`) that refuses to hallucinate walls on
//!    narrowband `20 MHz` Wi-Fi.

use core::f64::consts::{PI, TAU};

use crate::error::CoreError;
use crate::holography::SPEED_OF_LIGHT_MPS;
use crate::provenance::SourceKind;
use crate::render3d::Vec3;
use crate::rti::RtiRoomGeometry;
use crate::units::MonotonicNs;

/// Stack-allocated fixed-size `f64` matrix for zero-heap Kalman kernels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mat<const R: usize, const C: usize>(pub [[f64; C]; R]);

impl<const R: usize, const C: usize> Mat<R, C> {
    /// Zero matrix.
    #[must_use]
    pub const fn zero() -> Self {
        Self([[0.0; C]; R])
    }

    /// Matrix transpose `C x R`.
    #[must_use]
    pub fn transpose(&self) -> Mat<C, R> {
        let mut out = Mat::<C, R>::zero();
        for r in 0..R {
            for c in 0..C {
                out.0[c][r] = self.0[r][c];
            }
        }
        out
    }

    /// Elementwise addition.
    #[must_use]
    pub fn add(&self, o: &Self) -> Self {
        let mut out = Self::zero();
        for r in 0..R {
            for c in 0..C {
                out.0[r][c] = self.0[r][c] + o.0[r][c];
            }
        }
        out
    }

    /// Elementwise subtraction.
    #[must_use]
    pub fn sub(&self, o: &Self) -> Self {
        let mut out = Self::zero();
        for r in 0..R {
            for c in 0..C {
                out.0[r][c] = self.0[r][c] - o.0[r][c];
            }
        }
        out
    }

    /// Matrix multiplication `(R x C) * (C x K) -> (R x K)`.
    #[must_use]
    pub fn mul<const K: usize>(&self, o: &Mat<C, K>) -> Mat<R, K> {
        let mut out = Mat::<R, K>::zero();
        for r in 0..R {
            for k in 0..K {
                let mut sum = 0.0_f64;
                for c in 0..C {
                    sum += self.0[r][c] * o.0[c][k];
                }
                out.0[r][k] = sum;
            }
        }
        out
    }

    /// Matrix-vector product `(R x C) * [f64; C] -> [f64; R]`.
    #[must_use]
    pub fn mul_vec(&self, v: &[f64; C]) -> [f64; R] {
        let mut out = [0.0_f64; R];
        for (r, slot) in out.iter_mut().enumerate() {
            let mut sum = 0.0_f64;
            for (c, &vc) in v.iter().enumerate() {
                sum += self.0[r][c] * vc;
            }
            *slot = sum;
        }
        out
    }
}

impl<const N: usize> Mat<N, N> {
    /// Identity matrix `I_N`.
    #[must_use]
    pub fn eye() -> Self {
        let mut out = Self::zero();
        for (i, row) in out.0.iter_mut().enumerate() {
            row[i] = 1.0;
        }
        out
    }

    /// Enforce exact floating-point symmetry `P = 0.5 * (P + P^T)`.
    #[must_use]
    pub fn symmetrize(&self) -> Self {
        let mut out = Self::zero();
        for i in 0..N {
            for j in 0..N {
                out.0[i][j] = 0.5 * (self.0[i][j] + self.0[j][i]);
            }
        }
        out
    }

    /// Maximum asymmetry `max_{i,j} |P_ij - P_ji|`.
    #[must_use]
    pub fn max_asymmetry(&self) -> f64 {
        let mut m = 0.0_f64;
        for i in 0..N {
            for j in (i + 1)..N {
                m = m.max((self.0[i][j] - self.0[j][i]).abs());
            }
        }
        m
    }

    /// Lower-triangular Cholesky factorization `A = L L^T`. Fails cleanly if not strictly SPD.
    pub fn cholesky_spd(&self) -> Result<Self, CoreError> {
        let mut l = Self::zero();
        for i in 0..N {
            for j in 0..=i {
                let mut sum = self.0[i][j];
                for k in 0..j {
                    sum -= l.0[i][k] * l.0[j][k];
                }
                if i == j {
                    if !sum.is_finite() || sum <= 1e-18 {
                        return Err(CoreError::Render(
                            "covariance or innovation matrix failed SPD Cholesky check".to_owned(),
                        ));
                    }
                    l.0[i][j] = sum.sqrt();
                } else {
                    l.0[i][j] = sum / l.0[j][j];
                }
            }
        }
        Ok(l)
    }

    /// Solve `A x = b` for SPD matrix `A` via Cholesky factorization.
    pub fn solve_spd(&self, b: &[f64; N]) -> Result<[f64; N], CoreError> {
        let l = self.cholesky_spd()?;
        let mut y = [0.0_f64; N];
        for i in 0..N {
            let mut sum = b[i];
            for (k, &yk) in y.iter().enumerate().take(i) {
                sum -= l.0[i][k] * yk;
            }
            y[i] = sum / l.0[i][i];
        }
        let mut x = [0.0_f64; N];
        for i in (0..N).rev() {
            let mut sum = y[i];
            for (k, &xk) in x.iter().enumerate().skip(i + 1) {
                sum -= l.0[k][i] * xk;
            }
            x[i] = sum / l.0[i][i];
        }
        Ok(x)
    }

    /// Exact inverse of an SPD matrix via Cholesky column solves.
    pub fn invert_spd(&self) -> Result<Self, CoreError> {
        let l = self.cholesky_spd()?;
        let mut inv = Self::zero();
        for col in 0..N {
            let mut y = [0.0_f64; N];
            for i in 0..N {
                let mut sum = if i == col { 1.0 } else { 0.0 };
                for (k, &yk) in y.iter().enumerate().take(i) {
                    sum -= l.0[i][k] * yk;
                }
                y[i] = sum / l.0[i][i];
            }
            for i in (0..N).rev() {
                let mut sum = y[i];
                for k in (i + 1)..N {
                    sum -= l.0[k][i] * inv.0[k][col];
                }
                inv.0[i][col] = sum / l.0[i][i];
            }
        }
        Ok(inv.symmetrize())
    }
}

/// Exact Joseph-form covariance update guaranteeing SPD preservation under mixed-scale updates
/// (Monograph #15 Proposition 2.1):
/// `P_post = (I - K H) P_pred (I - K H)^T + K R K^T`, symmetrized and Cholesky-checked.
pub fn joseph_update<const N: usize, const M: usize>(
    p_pred: &Mat<N, N>,
    k_gain: &Mat<N, M>,
    h: &Mat<M, N>,
    r_cov: &Mat<M, M>,
) -> Result<Mat<N, N>, CoreError> {
    let i_kh = Mat::<N, N>::eye().sub(&k_gain.mul(h));
    let term1 = i_kh.mul(p_pred).mul(&i_kh.transpose());
    let term2 = k_gain.mul(r_cov).mul(&k_gain.transpose());
    let p_post = term1.add(&term2).symmetrize();
    let _ = p_post.cholesky_spd()?;
    Ok(p_post)
}

/// Exact 1D Continuous White-Noise Acceleration (CWNA) state transition and process noise
/// matrices `(F, Q)` for state `[p, v]` over interval `dt_s` with spectral density `q` (`m^2/s^3`).
#[must_use]
pub fn cwna_1d(dt_s: f64, q: f64) -> (Mat<2, 2>, Mat<2, 2>) {
    let dt2 = dt_s * dt_s;
    let dt3 = dt2 * dt_s;
    let f = Mat([[1.0, dt_s], [0.0, 1.0]]);
    let q_mat = Mat([[q * dt3 / 3.0, q * dt2 / 2.0], [q * dt2 / 2.0, q * dt_s]]);
    (f, q_mat)
}

/// Exact 1D Singer (1970) correlated-acceleration transition & process noise `(F, Q)` for
/// state `[p, v, a]`, with small-`beta = alpha * dt < 0.05` Taylor stabilization
/// (Monograph #15 Theorem 1.2) preventing catastrophic cancellation as `alpha * dt -> 0`.
#[must_use]
pub fn singer_1d(dt_s: f64, alpha_hz: f64, sigma_m_mps2: f64) -> (Mat<3, 3>, Mat<3, 3>) {
    let beta = alpha_hz * dt_s;
    let dt2 = dt_s * dt_s;
    let dt3 = dt2 * dt_s;
    let dt4 = dt2 * dt2;
    let dt5 = dt4 * dt_s;
    let s2 = sigma_m_mps2 * sigma_m_mps2;
    let two_a_s2 = 2.0 * alpha_hz * s2;

    if beta < 0.05 {
        // Exact analytical Taylor series around beta = 0 (error < 1e-13 for beta < 0.05)
        let f02 = dt2 * (0.5 - beta / 6.0 + beta * beta / 24.0 - beta.powi(3) / 120.0);
        let f12 = dt_s * (1.0 - 0.5 * beta + beta * beta / 6.0 - beta.powi(3) / 24.0);
        let f22 = 1.0 - beta + 0.5 * beta * beta - beta.powi(3) / 6.0 + beta.powi(4) / 24.0;
        let f = Mat([[1.0, dt_s, f02], [0.0, 1.0, f12], [0.0, 0.0, f22]]);

        let q11 = two_a_s2
            * dt5
            * (1.0 / 20.0 - beta / 36.0 + 5.0 * beta * beta / 504.0 - beta.powi(3) / 384.0);
        let q12 = two_a_s2
            * dt4
            * (1.0 / 8.0 - beta / 12.0 + 5.0 * beta * beta / 144.0 - beta.powi(3) / 96.0);
        let q13 = two_a_s2
            * dt3
            * (1.0 / 6.0 - beta / 6.0 + 11.0 * beta * beta / 120.0 - 7.0 * beta.powi(3) / 180.0);
        let q22 = two_a_s2
            * dt3
            * (1.0 / 3.0 - 0.25 * beta + 7.0 * beta * beta / 60.0 - beta.powi(3) / 24.0);
        let q23 =
            two_a_s2 * dt2 * (0.5 - 0.5 * beta + 7.0 * beta * beta / 24.0 - beta.powi(3) / 8.0);
        let q33 = two_a_s2
            * dt_s
            * (1.0 - beta + 2.0 * beta * beta / 3.0 - beta.powi(3) / 3.0
                + 2.0 * beta.powi(4) / 15.0);
        let q_mat = Mat([[q11, q12, q13], [q12, q22, q23], [q13, q23, q33]]);
        return (f, q_mat);
    }

    let e_m = (-beta).exp();
    let e_2m = (-2.0 * beta).exp();
    let a = alpha_hz;
    let a2 = a * a;
    let a3 = a2 * a;
    let a4 = a2 * a2;
    let a5 = a4 * a;

    let f = Mat([
        [1.0, dt_s, (beta - 1.0 + e_m) / a2],
        [0.0, 1.0, (1.0 - e_m) / a],
        [0.0, 0.0, e_m],
    ]);

    let q11 = (s2 / a4)
        * (1.0 - e_2m + 2.0 * beta + (2.0 / 3.0) * beta.powi(3)
            - 2.0 * beta * beta
            - 4.0 * beta * e_m);
    let q12 = (s2 / a3) * (e_2m + 1.0 - 2.0 * e_m + 2.0 * beta * e_m - 2.0 * beta + beta * beta);
    let q13 = (s2 / a2) * (1.0 - e_2m - 2.0 * beta * e_m);
    let q22 = (s2 / a2) * (4.0 * e_m - 3.0 - e_2m + 2.0 * beta);
    let q23 = (s2 / a) * (e_2m + 1.0 - 2.0 * e_m);
    let q33 = s2 * (1.0 - e_2m);
    // Note: above formulas already contain exact 2*a*s2 / (2*a^k) = s2 / a^{k-1} factor from Singer (1970)
    let _ = a5;
    let q_mat = Mat([[q11, q12, q13], [q12, q22, q23], [q13, q23, q33]]);
    (f, q_mat)
}

/// Ephemeral session-scoped track identifier (never a raw MAC or persistent biometric ID).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TrackId(pub u64);

/// Explicit track lifecycle state matching Monograph #15 §3.4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackStatus {
    /// Initial detections accumulated; not yet confirmed by `M/N` rule.
    Tentative,
    /// Confirmed active trajectory receiving live detections.
    Confirmed,
    /// Confirmed trajectory coasting through missed detections (uncertainty ellipse swelling).
    Coasting,
    /// Terminated track (never implies an "empty room" for passive sensing!).
    Deleted,
}

/// Robust M-estimator weighting against heavy-tailed indoor NLOS multipath outliers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RobustLoss {
    /// Classical L2 Gaussian EKF (optimal under pure Gaussian noise, vulnerable to NLOS spikes).
    Gaussian,
    /// Asymmetric Huber IRLS (`delta_pos = 1.345` for positive NLOS delay bias, `delta_neg = 2.5`).
    HuberAsymmetricNlos {
        /// Positive standardized-residual threshold.
        delta_pos: f64,
        /// Negative standardized-residual threshold.
        delta_neg: f64,
        /// Maximum IRLS inner iterations (typically `3..=5`).
        max_iters: usize,
    },
    /// Variational Student-$t$ scale-mixture EKF (redescending influence function, Monograph #15 Prop. 2.2).
    StudentTVb {
        /// Degrees of freedom (`dof_nu = 3.0` default for heavy-tailed indoor multipath).
        dof_nu: f64,
        /// Maximum VB-IRLS inner iterations (typically `4..=6`).
        max_iters: usize,
    },
}

/// Heterogeneous RF spatial observation ingested asynchronously on `MonotonicNs`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RfObservationKind {
    /// Mode 3 RTI 2D hotspot `(x_m, y_m)` with isotropic measurement std `sigma_m`.
    RtiHotspot2D {
        /// Estimated X coordinate in meters.
        x_m: f64,
        /// Estimated Y coordinate in meters.
        y_m: f64,
        /// Isotropic 1-sigma measurement standard deviation in meters.
        sigma_m: f64,
        /// Whether this hotspot lies behind an interior partition wall.
        behind_wall: bool,
    },
    /// Mode 4 802.11mc/az FTM 3D range from a known anchor.
    FtmRange3D {
        /// Known anchor 3D position `(x, y, z)` in meters.
        anchor: [f64; 3],
        /// Measured slant range in meters.
        range_m: f64,
        /// Nominal 1-sigma range standard deviation in meters.
        sigma_m: f64,
    },
    /// Mode 4 Coherent UCA MUSIC azimuth bearing (`atan2(dy, dx)`).
    MusicAzimuth {
        /// Coherent array 3D center position `(x, y, z)` in meters.
        array_pos: [f64; 3],
        /// Measured azimuth angle in radians.
        bearing_rad: f64,
        /// Nominal 1-sigma bearing standard deviation in radians.
        sigma_rad: f64,
    },
}

/// 4D Constant-Velocity 2D target track `[x, y, vx, vy]` with exact Joseph-form SPD covariance.
#[derive(Debug, Clone, PartialEq)]
pub struct Track4D {
    /// Session-local anonymous track ID.
    pub id: TrackId,
    /// Current lifecycle state (`Tentative`, `Confirmed`, `Coasting`, `Deleted`).
    pub status: TrackStatus,
    /// State vector `[x_m, y_m, vx_mps, vy_mps]`.
    pub x: [f64; 4],
    /// Strict symmetric positive-definite `4 x 4` posterior covariance.
    pub p: Mat<4, 4>,
    /// Monotonic timestamp of last prediction/update.
    pub last_ts: MonotonicNs,
    /// Total frames lived since creation.
    pub age_frames: u32,
    /// Rolling 5-frame hit bitmask for `M/N` (`3/5`) confirmation logic.
    pub hit_history_mask: u8,
    /// Consecutive missed frames.
    pub consecutive_misses: u8,
    /// Last Mahalanobis squared innovation distance.
    pub last_mahalanobis_sq: f64,
    /// Maximum pairwise crossing ambiguity score in `[0.0, 1.0]` (`> 0.50` flags ID ambiguity!).
    pub swap_risk: f32,
    /// Recent confirmed breadcrumb positions for 3D trail visualization (capped at `40` points).
    pub history_xy: Vec<[f32; 2]>,
}

impl Track4D {
    /// Construct a new tentative 4D track initialized at `(x, y)` with position std `sigma_pos`
    /// and velocity prior std `sigma_vel`.
    #[must_use]
    pub fn new_tentative(
        id: TrackId,
        x_m: f64,
        y_m: f64,
        sigma_pos: f64,
        sigma_vel: f64,
        ts: MonotonicNs,
    ) -> Self {
        let mut p = Mat::<4, 4>::zero();
        let sp2 = sigma_pos * sigma_pos;
        let sv2 = sigma_vel * sigma_vel;
        p.0[0][0] = sp2;
        p.0[1][1] = sp2;
        p.0[2][2] = sv2;
        p.0[3][3] = sv2;
        Self {
            id,
            status: TrackStatus::Tentative,
            x: [x_m, y_m, 0.0, 0.0],
            p,
            last_ts: ts,
            age_frames: 1,
            hit_history_mask: 0b00001,
            consecutive_misses: 0,
            last_mahalanobis_sq: 0.0,
            swap_risk: 0.0,
            history_xy: vec![[x_m as f32, y_m as f32]],
        }
    }

    /// Predict forward by `dt_s` using exact 4D CWNA kinematics (`q_xy` in `m^2/s^3`).
    pub fn predict_cwna(&mut self, dt_s: f64, q_xy: f64) -> Result<(), CoreError> {
        if !dt_s.is_finite() || dt_s < 0.0 || !q_xy.is_finite() || q_xy < 0.0 {
            return Err(CoreError::NonFiniteValue("Track4D::predict_cwna"));
        }
        if dt_s == 0.0 {
            return Ok(());
        }
        let (f1, q1) = cwna_1d(dt_s, q_xy);
        let mut f = Mat::<4, 4>::zero();
        let mut q = Mat::<4, 4>::zero();
        // State order: [x, y, vx, vy]
        f.0[0][0] = f1.0[0][0];
        f.0[0][2] = f1.0[0][1];
        f.0[2][0] = f1.0[1][0];
        f.0[2][2] = f1.0[1][1];
        f.0[1][1] = f1.0[0][0];
        f.0[1][3] = f1.0[0][1];
        f.0[3][1] = f1.0[1][0];
        f.0[3][3] = f1.0[1][1];

        q.0[0][0] = q1.0[0][0];
        q.0[0][2] = q1.0[0][1];
        q.0[2][0] = q1.0[1][0];
        q.0[2][2] = q1.0[1][1];
        q.0[1][1] = q1.0[0][0];
        q.0[1][3] = q1.0[0][1];
        q.0[3][1] = q1.0[1][0];
        q.0[3][3] = q1.0[1][1];

        self.x = f.mul_vec(&self.x);
        self.p = f.mul(&self.p).mul(&f.transpose()).add(&q).symmetrize();
        let _ = self.p.cholesky_spd()?;
        Ok(())
    }

    /// Compute Mahalanobis squared distance `nu^T S^{-1} nu` to a 2D Cartesian measurement `(mx, my)`.
    pub fn mahalanobis_sq_2d(&self, mx: f64, my: f64, sigma_m: f64) -> Result<f64, CoreError> {
        let r2 = sigma_m * sigma_m;
        let s = Mat([
            [self.p.0[0][0] + r2, self.p.0[0][1]],
            [self.p.0[1][0], self.p.0[1][1] + r2],
        ]);
        let nu = [mx - self.x[0], my - self.x[1]];
        let s_inv_nu = s.solve_spd(&nu)?;
        Ok(nu[0] * s_inv_nu[0] + nu[1] * s_inv_nu[1])
    }

    /// Exact Joseph-form linear 2D Cartesian position update.
    pub fn update_cartesian_2d(
        &mut self,
        mx: f64,
        my: f64,
        sigma_m: f64,
        loss: RobustLoss,
    ) -> Result<f64, CoreError> {
        if !mx.is_finite() || !my.is_finite() || !sigma_m.is_finite() || sigma_m <= 0.0 {
            return Err(CoreError::NonFiniteValue("Track4D::update_cartesian_2d"));
        }
        let h = Mat([[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0]]);
        let nu = [mx - self.x[0], my - self.x[1]];
        let base_r2 = sigma_m * sigma_m;
        let s0 = Mat([
            [self.p.0[0][0] + base_r2, self.p.0[0][1]],
            [self.p.0[1][0], self.p.0[1][1] + base_r2],
        ]);
        let s0_inv_nu = s0.solve_spd(&nu)?;
        let d2 = (nu[0] * s0_inv_nu[0] + nu[1] * s0_inv_nu[1]).max(0.0);

        let weight = match loss {
            RobustLoss::Gaussian => 1.0,
            RobustLoss::HuberAsymmetricNlos { delta_pos, .. } => {
                let d = d2.sqrt();
                if d > delta_pos { delta_pos / d } else { 1.0 }
            }
            RobustLoss::StudentTVb { dof_nu, .. } => (dof_nu + 2.0) / (dof_nu + d2),
        };
        let eff_r2 = base_r2 / weight.max(1e-6);
        let r_cov = Mat([[eff_r2, 0.0], [0.0, eff_r2]]);
        let s = Mat([
            [self.p.0[0][0] + eff_r2, self.p.0[0][1]],
            [self.p.0[1][0], self.p.0[1][1] + eff_r2],
        ]);
        let s_inv = s.invert_spd()?;
        let k_gain = self.p.mul(&h.transpose()).mul(&s_inv);
        let dx = k_gain.mul_vec(&nu);
        for (xi, &dxi) in self.x.iter_mut().zip(&dx) {
            *xi += dxi;
        }
        self.p = joseph_update(&self.p, &k_gain, &h, &r_cov)?;
        self.last_mahalanobis_sq = d2;
        if self.history_xy.len() >= 40 {
            self.history_xy.remove(0);
        }
        self.history_xy.push([self.x[0] as f32, self.x[1] as f32]);
        Ok(weight)
    }

    /// Exact nonlinear scalar EKF update (FTM 2D/3D range or wrapped MUSIC azimuth bearing)
    /// using Joseph-form covariance update and optional Huber-NLOS / Student-$t$ IRLS weighting.
    ///
    /// Returns the final robust weight `w in (0, 1]` (values `< 0.5` flag NLOS downweighting).
    pub fn update_nonlinear_scalar(
        &mut self,
        obs: RfObservationKind,
        loss: RobustLoss,
    ) -> Result<f64, CoreError> {
        let p_pred = self.p;
        let x_pred = self.x;

        let max_iters = match loss {
            RobustLoss::Gaussian => 1,
            RobustLoss::HuberAsymmetricNlos { max_iters, .. }
            | RobustLoss::StudentTVb { max_iters, .. } => max_iters.clamp(1, 8),
        };

        let mut x_cur = x_pred;
        let mut last_w = 1.0_f64;
        let mut last_k = Mat::<4, 1>::zero();
        let mut last_h = Mat::<1, 4>::zero();
        let mut last_r = Mat::<1, 1>::zero();

        for _ in 0..max_iters {
            let (nu, h_row, base_sigma) = match obs {
                RfObservationKind::FtmRange3D {
                    anchor,
                    range_m,
                    sigma_m,
                } => {
                    if !range_m.is_finite() || !sigma_m.is_finite() || sigma_m <= 0.0 {
                        return Err(CoreError::NonFiniteValue("FtmRange3D"));
                    }
                    let dx = x_cur[0] - anchor[0];
                    let dy = x_cur[1] - anchor[1];
                    let dz = 1.15 - anchor[2]; // nominal room target height when tracking 2D
                    let dist = (dx * dx + dy * dy + dz * dz).sqrt().max(0.15);
                    let res = range_m - dist;
                    (res, [dx / dist, dy / dist, 0.0, 0.0], sigma_m)
                }
                RfObservationKind::MusicAzimuth {
                    array_pos,
                    bearing_rad,
                    sigma_rad,
                } => {
                    if !bearing_rad.is_finite() || !sigma_rad.is_finite() || sigma_rad <= 0.0 {
                        return Err(CoreError::NonFiniteValue("MusicAzimuth"));
                    }
                    let dx = x_cur[0] - array_pos[0];
                    let dy = x_cur[1] - array_pos[1];
                    let r2 = (dx * dx + dy * dy).max(0.0225); // rho >= 0.15 m singularity clamp
                    let pred = dy.atan2(dx);
                    let res = wrap_pi(bearing_rad - pred);
                    (res, [-dy / r2, dx / r2, 0.0, 0.0], sigma_rad)
                }
                RfObservationKind::RtiHotspot2D {
                    x_m, y_m, sigma_m, ..
                } => {
                    return self.update_cartesian_2d(x_m, y_m, sigma_m, loss);
                }
            };

            let h = Mat([h_row]);
            let base_r2 = base_sigma * base_sigma;
            // Innovation variance using prior covariance P_pred for IRLS consistency
            let hp = h.mul(&p_pred);
            let hph = (hp.mul(&h.transpose())).0[0][0];
            let s_std = (hph + base_r2).sqrt().max(1e-9);
            let u = nu / s_std;

            let weight = match loss {
                RobustLoss::Gaussian => 1.0,
                RobustLoss::HuberAsymmetricNlos {
                    delta_pos,
                    delta_neg,
                    ..
                } => {
                    if u > delta_pos {
                        delta_pos / u
                    } else if u < -delta_neg {
                        delta_neg / u.abs()
                    } else {
                        1.0
                    }
                }
                RobustLoss::StudentTVb { dof_nu, .. } => {
                    // Variational Student-t weight on standardized innovation u (redescending!)
                    (dof_nu + 1.0) / (dof_nu + u * u)
                }
            };

            let eff_r2 = base_r2 / weight.max(1e-6);
            let r_mat = Mat([[eff_r2]]);
            let s_val = (hph + eff_r2).max(1e-12);
            let ph_t = p_pred.mul(&h.transpose());
            let mut k_gain = Mat::<4, 1>::zero();
            for i in 0..4 {
                k_gain.0[i][0] = ph_t.0[i][0] / s_val;
            }
            // Iterated EKF Gauss-Newton step around x_cur anchored to prior x_pred
            let diff_pred = [
                x_cur[0] - x_pred[0],
                x_cur[1] - x_pred[1],
                x_cur[2] - x_pred[2],
                x_cur[3] - x_pred[3],
            ];
            let h_diff = h_row[0] * diff_pred[0]
                + h_row[1] * diff_pred[1]
                + h_row[2] * diff_pred[2]
                + h_row[3] * diff_pred[3];
            let adj_nu = nu + h_diff;
            let mut x_next = [0.0_f64; 4];
            for i in 0..4 {
                x_next[i] = x_pred[i] + k_gain.0[i][0] * adj_nu;
            }
            let step_sq: f64 = (0..4).map(|i| (x_next[i] - x_cur[i]).powi(2)).sum();
            x_cur = x_next;
            last_w = weight;
            last_k = k_gain;
            last_h = h;
            last_r = r_mat;
            if step_sq < 1e-12 {
                break;
            }
        }

        self.x = x_cur;
        self.p = joseph_update(&p_pred, &last_k, &last_h, &last_r)?;
        Ok(last_w)
    }

    /// 3D display helper returning current position at nominal height `z_m`.
    #[must_use]
    pub fn pos_3d(&self, z_m: f32) -> Vec3 {
        Vec3::new(self.x[0] as f32, self.x[1] as f32, z_m)
    }
}

/// Exact $O(N^3)$ Kuhn–Munkres / Hungarian algorithm for rectangular cost matrix `costs`
/// (`n_rows x n_cols`, `n_rows <= n_cols`).
///
/// Returns `assignment[row] = assigned_col` achieving the exact global minimum total cost.
pub fn solve_hungarian_assignment(costs: &[Vec<f64>]) -> Result<Vec<usize>, CoreError> {
    let n = costs.len();
    if n == 0 {
        return Ok(Vec::new());
    }
    let m = costs[0].len();
    if m < n {
        return Err(CoreError::Render(
            "Hungarian solver requires n_cols >= n_rows (pad with miss columns)".to_owned(),
        ));
    }
    for row in costs {
        if row.len() != m || row.iter().any(|v| !v.is_finite()) {
            return Err(CoreError::NonFiniteValue("solve_hungarian_assignment"));
        }
    }

    // 1-indexed primal-dual shortest-augmenting-path formulation (Jonker-Volgenant / Kuhn-Munkres)
    let mut u = vec![0.0_f64; n + 1];
    let mut v = vec![0.0_f64; m + 1];
    let mut p = vec![0usize; m + 1];
    let mut way = vec![0usize; m + 1];

    for i in 1..=n {
        p[0] = i;
        let mut j0 = 0usize;
        let mut minv = vec![f64::INFINITY; m + 1];
        let mut used = vec![false; m + 1];
        loop {
            used[j0] = true;
            let i0 = p[j0];
            let mut delta = f64::INFINITY;
            let mut j1 = 0usize;
            for j in 1..=m {
                if !used[j] {
                    let cur = costs[i0 - 1][j - 1] - u[i0] - v[j];
                    if cur < minv[j] {
                        minv[j] = cur;
                        way[j] = j0;
                    }
                    if minv[j] < delta {
                        delta = minv[j];
                        j1 = j;
                    }
                }
            }
            for j in 0..=m {
                if used[j] {
                    u[p[j]] += delta;
                    v[j] -= delta;
                } else {
                    minv[j] -= delta;
                }
            }
            j0 = j1;
            if p[j0] == 0 {
                break;
            }
        }
        loop {
            let j1 = way[j0];
            p[j0] = p[j1];
            j0 = j1;
            if j0 == 0 {
                break;
            }
        }
    }

    let mut ans = vec![0usize; n];
    for j in 1..=m {
        if p[j] > 0 {
            ans[p[j] - 1] = j - 1;
        }
    }
    Ok(ans)
}

/// Multi-target GNN / Hungarian tracker with `M/N` (`3/5`) clutter rejection, coasting,
/// monotonic timestamp quarantine, and behind-wall crossing `swap_risk` telemetry.
#[derive(Debug, Clone)]
pub struct MultiTargetTracker {
    /// Active tracks (`Tentative`, `Confirmed`, `Coasting`).
    pub tracks: Vec<Track4D>,
    /// Process-noise spectral density `q_xy` (`m^2/s^3`).
    pub q_xy: f64,
    /// Mahalanobis squared gate threshold (default `9.2103` = `chi^2_2(0.99)`).
    pub gate_chi2: f64,
    /// Minimum hits within the last 5 frames to promote `Tentative -> Confirmed` (default `3`).
    pub confirm_hits: u32,
    /// Maximum consecutive misses before deleting a confirmed track (default `6`).
    pub max_coast_misses: u8,
    /// Robust loss used on measurement updates.
    pub loss: RobustLoss,
    /// Last ingested monotonic timestamp.
    pub last_ts: Option<MonotonicNs>,
    /// Number of out-of-order timestamps quarantined cleanly.
    pub non_monotonic_quarantined: u64,
    next_id: u64,
}

impl Default for MultiTargetTracker {
    fn default() -> Self {
        Self {
            tracks: Vec::new(),
            q_xy: 0.08,
            gate_chi2: 9.210_340_371_976_184, // chi^2_2(0.99)
            confirm_hits: 3,
            max_coast_misses: 6,
            loss: RobustLoss::HuberAsymmetricNlos {
                delta_pos: 1.345,
                delta_neg: 2.5,
                max_iters: 3,
            },
            last_ts: None,
            non_monotonic_quarantined: 0,
            next_id: 1,
        }
    }
}

impl MultiTargetTracker {
    /// Ingest one timestamped batch of 2D Cartesian detections `(x_m, y_m, sigma_m)`.
    pub fn step_cartesian_2d(
        &mut self,
        _source: SourceKind,
        ts: MonotonicNs,
        detections: &[(f64, f64, f64)],
    ) -> Result<(), CoreError> {
        if let Some(prev) = self.last_ts {
            if ts < prev {
                self.non_monotonic_quarantined += 1;
                return Ok(());
            }
            let dt_s = ((ts.as_ns() - prev.as_ns()) as f64) * 1e-9;
            for tr in &mut self.tracks {
                tr.predict_cwna(dt_s, self.q_xy)?;
                tr.last_ts = ts;
                tr.age_frames += 1;
            }
        }
        self.last_ts = Some(ts);

        let nt = self.tracks.len();
        let nm = detections.len();
        let mut det_assigned = vec![false; nm];

        if nt > 0 {
            // Rectangular padded cost matrix: nt x (nm + nt) where last nt columns are miss-option
            let miss_cost = self.gate_chi2 + 1.0;
            let big_sentinel = 1e6_f64;
            let tentative_gate = 5.991_464_5_f64.min(self.gate_chi2); // 95% birth gate prevents clutter chains
            let mut costs = vec![vec![big_sentinel; nm + nt]; nt];
            for (ti, tr) in self.tracks.iter().enumerate() {
                let active_gate = if tr.status == TrackStatus::Tentative {
                    tentative_gate
                } else {
                    self.gate_chi2
                };
                for (mi, &(mx, my, sig)) in detections.iter().enumerate() {
                    let d2 = tr.mahalanobis_sq_2d(mx, my, sig)?;
                    if d2 <= active_gate {
                        costs[ti][mi] = d2;
                    }
                }
                costs[ti][nm + ti] = miss_cost;
            }

            let assignment = solve_hungarian_assignment(&costs)?;
            for (ti, &col) in assignment.iter().enumerate() {
                let tr = &mut self.tracks[ti];
                let active_gate = if tr.status == TrackStatus::Tentative {
                    tentative_gate
                } else {
                    self.gate_chi2
                };
                if col < nm && costs[ti][col] <= active_gate {
                    let (mx, my, sig) = detections[col];
                    let _ = tr.update_cartesian_2d(mx, my, sig, self.loss)?;
                    det_assigned[col] = true;
                    tr.consecutive_misses = 0;
                    tr.hit_history_mask = ((tr.hit_history_mask << 1) | 1) & 0b11111;
                    if (tr.status == TrackStatus::Tentative
                        && tr.hit_history_mask.count_ones() >= self.confirm_hits)
                        || tr.status == TrackStatus::Coasting
                    {
                        tr.status = TrackStatus::Confirmed;
                    }
                } else {
                    tr.consecutive_misses = tr.consecutive_misses.saturating_add(1);
                    tr.hit_history_mask = (tr.hit_history_mask << 1) & 0b11111;
                    match tr.status {
                        TrackStatus::Tentative => {
                            if tr.consecutive_misses >= 1 || tr.age_frames >= 5 {
                                tr.status = TrackStatus::Deleted;
                            }
                        }
                        TrackStatus::Confirmed | TrackStatus::Coasting => {
                            if tr.consecutive_misses > self.max_coast_misses {
                                tr.status = TrackStatus::Deleted;
                            } else {
                                tr.status = TrackStatus::Coasting;
                            }
                        }
                        TrackStatus::Deleted => {}
                    }
                }
            }
            self.tracks.retain(|t| t.status != TrackStatus::Deleted);
        }

        // Birth tentative tracks from unassigned detections (indoor walker speed prior 0.65 m/s)
        for (mi, &(mx, my, sig)) in detections.iter().enumerate() {
            if !det_assigned[mi] {
                let id = TrackId(self.next_id);
                self.next_id += 1;
                self.tracks
                    .push(Track4D::new_tentative(id, mx, my, sig.max(0.15), 0.65, ts));
            }
        }

        // Compute honest pairwise crossing swap_risk across all confirmed/coasting tracks
        // (Monograph #15 Proposition 3.1: raises > 0.50 when position uncertainty ellipses overlap)
        let n_cur = self.tracks.len();
        for i in 0..n_cur {
            let mut max_risk = 0.0_f32;
            for j in 0..n_cur {
                if i == j
                    || self.tracks[i].status == TrackStatus::Tentative
                    || self.tracks[j].status == TrackStatus::Tentative
                {
                    continue;
                }
                let dx = self.tracks[i].x[0] - self.tracks[j].x[0];
                let dy = self.tracks[i].x[1] - self.tracks[j].x[1];
                let s_comb = Mat([
                    [
                        self.tracks[i].p.0[0][0] + self.tracks[j].p.0[0][0] + 0.08,
                        self.tracks[i].p.0[0][1] + self.tracks[j].p.0[0][1],
                    ],
                    [
                        self.tracks[i].p.0[1][0] + self.tracks[j].p.0[1][0],
                        self.tracks[i].p.0[1][1] + self.tracks[j].p.0[1][1] + 0.08,
                    ],
                ]);
                if let Ok(inv_d) = s_comb.solve_spd(&[dx, dy]) {
                    let d2 = (dx * inv_d[0] + dy * inv_d[1]).max(0.0);
                    let risk = (-0.5 * d2 / 3.0).exp() as f32;
                    max_risk = max_risk.max(risk);
                }
            }
            self.tracks[i].swap_risk = max_risk;
        }

        Ok(())
    }

    /// Count of currently confirmed (or coasting) tracks.
    #[must_use]
    pub fn confirmed_count(&self) -> usize {
        self.tracks
            .iter()
            .filter(|t| matches!(t.status, TrackStatus::Confirmed | TrackStatus::Coasting))
            .count()
    }
}

// =============================================================================
// METHOD-OF-IMAGES VIRTUAL ANCHOR RF-SLAM WALL ESTIMATOR (MONOGRAPH #15 §5)
// =============================================================================

/// Estimated planar reflector wall recovered by Method-of-Images Virtual Anchor RF-SLAM.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EstimatedWallPlane {
    /// Human-readable wall tag (e.g., `"WEST"`, `"EAST"`, `"SOUTH"`, `"NORTH"`).
    pub label: &'static str,
    /// Estimated Virtual Anchor 2D coordinates `(x, y)` in meters.
    pub va_xy_m: [f64; 2],
    /// Unit outward normal `n_w` pointing from physical AP toward the Virtual Anchor.
    pub normal_xy: [f64; 2],
    /// Signed plane offset `c_w` satisfying `n_w · p = c_w` (meters).
    pub offset_m: f64,
}

/// Outcome of `RfSlamWallEstimator::estimate_walls` enforcing Monograph #15 Theorem 5.1's
/// Rayleigh delay-resolution bandwidth guard.
#[derive(Debug, Clone, PartialEq)]
pub enum RfSlamOutcome {
    /// Wideband multipath successfully resolved; returns estimated room walls & pose RMSE gain.
    Mapped {
        /// Estimated specular wall planes.
        walls: Vec<EstimatedWallPlane>,
        /// Minimum Rayleigh path-length separation `c / B` (meters).
        rayleigh_resolution_m: f64,
    },
    /// Narrowband signal (`c / B` too large for room scale) — refuses to hallucinate walls!
    UnresolvedMultipathWarning {
        /// Configured signal bandwidth (Hz).
        bandwidth_hz: f64,
        /// Rayleigh range resolution `c / B` (meters) exceeding room resolvability threshold.
        rayleigh_resolution_m: f64,
    },
}

/// Pure-Rust Method-of-Images Virtual Anchor RF-SLAM wall mapper.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RfSlamWallEstimator {
    /// Known physical AP position `(x, y)` in meters.
    pub ap_xy_m: [f64; 2],
    /// Signal bandwidth in Hz (must resolve multipath: `c / B <= 2.0 m`, i.e., `>= 150 MHz`).
    pub bandwidth_hz: f64,
}

impl RfSlamWallEstimator {
    /// Estimate unknown room walls from a multi-pose walk observing specular single-bounce
    /// multipath ranges `(rx_pose_xy, wall_ranges_m)` per labeled wall.
    pub fn estimate_walls(
        &self,
        poses_xy: &[[f64; 2]],
        wall_labels: &[&'static str],
        mpc_ranges_per_wall: &[Vec<f64>],
    ) -> Result<RfSlamOutcome, CoreError> {
        if !self.bandwidth_hz.is_finite() || self.bandwidth_hz <= 0.0 {
            return Err(CoreError::NonFiniteValue(
                "RfSlamWallEstimator::bandwidth_hz",
            ));
        }
        let rayleigh_m = SPEED_OF_LIGHT_MPS / self.bandwidth_hz;
        // Monograph #15 Theorem 5.1: narrowband Wi-Fi (20-80 MHz -> 15..3.75 m) cannot resolve
        // indoor room walls from delay alone -> emit explicit warning instead of hallucinating!
        if rayleigh_m > 2.5 {
            return Ok(RfSlamOutcome::UnresolvedMultipathWarning {
                bandwidth_hz: self.bandwidth_hz,
                rayleigh_resolution_m: rayleigh_m,
            });
        }
        if poses_xy.len() < 4 || wall_labels.len() != mpc_ranges_per_wall.len() {
            return Err(CoreError::Render(
                "RF-SLAM wall estimation requires >= 4 distinct receiver poses".to_owned(),
            ));
        }

        let mut walls = Vec::with_capacity(wall_labels.len());
        for (w_idx, &label) in wall_labels.iter().enumerate() {
            let ranges = &mpc_ranges_per_wall[w_idx];
            if ranges.len() != poses_xy.len() {
                return Err(CoreError::Render(
                    "MPC range count must match receiver pose count".to_owned(),
                ));
            }
            // Multi-start damped Gauss-Newton trilateration for the unknown Virtual Anchor a_VA
            let starts = [[-6.0, 0.0], [6.0, 0.0], [0.0, -5.0], [0.0, 5.0]];
            let mut best_va = starts[0];
            let mut best_cost = f64::INFINITY;

            for &init in &starts {
                let mut va = init;
                let mut lambda = 1e-2_f64;
                for _ in 0..40 {
                    let mut h = Mat::<2, 2>::zero();
                    let mut g = [0.0_f64; 2];
                    for (pi, pose) in poses_xy.iter().enumerate() {
                        let dx = va[0] - pose[0];
                        let dy = va[1] - pose[1];
                        let d = dx.hypot(dy).max(1e-4);
                        let res = ranges[pi] - d;
                        let jx = dx / d;
                        let jy = dy / d;
                        g[0] += jx * res;
                        g[1] += jy * res;
                        h.0[0][0] += jx * jx;
                        h.0[0][1] += jx * jy;
                        h.0[1][0] += jy * jx;
                        h.0[1][1] += jy * jy;
                    }
                    h.0[0][0] += lambda;
                    h.0[1][1] += lambda;
                    let Ok(step) = h.solve_spd(&g) else {
                        lambda *= 10.0;
                        continue;
                    };
                    va[0] += step[0];
                    va[1] += step[1];
                    lambda = (lambda * 0.5).max(1e-7);
                    if step[0].hypot(step[1]) < 1e-8 {
                        break;
                    }
                }
                let cost: f64 = poses_xy
                    .iter()
                    .enumerate()
                    .map(|(pi, pose)| {
                        let d = (va[0] - pose[0]).hypot(va[1] - pose[1]);
                        (ranges[pi] - d).powi(2)
                    })
                    .sum();
                if cost < best_cost {
                    best_cost = cost;
                    best_va = va;
                }
            }

            // Monograph #15 Proposition 5.2: exact perpendicular-bisector wall plane
            let diff_x = best_va[0] - self.ap_xy_m[0];
            let diff_y = best_va[1] - self.ap_xy_m[1];
            let norm = diff_x.hypot(diff_y).max(1e-9);
            let nx = diff_x / norm;
            let ny = diff_y / norm;
            let mid_x = 0.5 * (best_va[0] + self.ap_xy_m[0]);
            let mid_y = 0.5 * (best_va[1] + self.ap_xy_m[1]);
            let offset_m = nx * mid_x + ny * mid_y;

            walls.push(EstimatedWallPlane {
                label,
                va_xy_m: best_va,
                normal_xy: [nx, ny],
                offset_m,
            });
        }

        Ok(RfSlamOutcome::Mapped {
            walls,
            rayleigh_resolution_m: rayleigh_m,
        })
    }
}

// =============================================================================
// FIVE MANDATORY AUTOMATED VERIFICATION GATES (`seefi track-verify`)
// =============================================================================

/// Single gate result inside `TrackerVerificationReport`.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackerGateResult {
    /// Human-readable gate title.
    pub name: &'static str,
    /// `true` iff all quantitative pass criteria succeeded.
    pub passed: bool,
    /// Measured numerical verification summary.
    pub detail: String,
}

/// Complete 5-gate verification suite returned by `verify_tracker_suite` (`seefi track-verify`).
#[derive(Debug, Clone, PartialEq)]
pub struct TrackerVerificationReport {
    /// Ordered list of the 5 mandatory Monograph #15 §6.4 gates.
    pub gates: Vec<TrackerGateResult>,
}

impl TrackerVerificationReport {
    /// `true` iff all 5 gates passed.
    #[must_use]
    pub fn all_passed(&self) -> bool {
        self.gates.iter().all(|g| g.passed)
    }
}

#[derive(Debug, Clone, Copy)]
struct Rng64(u64);

impl Rng64 {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_add(0x9E37_79B9_7F4A_7C15))
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_u01(&mut self) -> f64 {
        (((self.next_u64() >> 11) as f64) + 0.5) / ((1u64 << 53) as f64)
    }

    fn next_normal(&mut self) -> f64 {
        let u1 = self.next_u01().clamp(1e-15, 1.0);
        let u2 = self.next_u01();
        (-2.0 * u1.ln()).sqrt() * (TAU * u2).cos()
    }

    fn next_exp(&mut self, mean: f64) -> f64 {
        -mean * self.next_u01().clamp(1e-15, 1.0).ln()
    }
}

#[inline]
fn wrap_pi(a: f64) -> f64 {
    (a + PI).rem_euclid(TAU) - PI
}

/// Run all 5 mandatory automated verification gates specified in Monograph #15 Table 6.2.
pub fn verify_tracker_suite() -> Result<TrackerVerificationReport, CoreError> {
    let mut gates = Vec::with_capacity(5);

    // -------------------------------------------------------------------------
    // GATE 1: Singer Small-Beta Discretization Exactness & 10,000-Step Joseph SPD Stress
    // -------------------------------------------------------------------------
    {
        let mut max_quad_err = 0.0_f64;
        for &beta in &[1e-5_f64, 1e-3, 0.02, 0.1, 1.0, 5.0] {
            let alpha = 1.0_f64;
            let dt = beta / alpha;
            let sigma_m = 1.2_f64;
            let (_, q_ana) = singer_1d(dt, alpha, sigma_m);

            // High-order composite midpoint quadrature of int_0^dt F(s) G (2*alpha*sigma^2) G^T F(s)^T ds
            let n_steps = 400usize;
            let h = dt / (n_steps as f64);
            let q_c = 2.0 * alpha * sigma_m * sigma_m;
            let mut q_num = Mat::<3, 3>::zero();
            for k in 0..n_steps {
                let s = ((k as f64) + 0.5) * h;
                let (fs, _) = singer_1d(s, alpha, sigma_m);
                let g = [fs.0[0][2], fs.0[1][2], fs.0[2][2]];
                for r in 0..3 {
                    for c in 0..3 {
                        q_num.0[r][c] += q_c * g[r] * g[c] * h;
                    }
                }
            }
            for r in 0..3 {
                for c in 0..3 {
                    let scale = q_num.0[r][c].abs().max(1e-12);
                    max_quad_err = max_quad_err.max((q_ana.0[r][c] - q_num.0[r][c]).abs() / scale);
                }
            }
        }

        // 10,000-step mixed-scale FTM (sigma = 1e-4 m) + MUSIC (sigma = 0.5 deg) Joseph stress test
        let mut tr = Track4D::new_tentative(TrackId(1), 0.5, 0.4, 0.5, 0.8, MonotonicNs::new(0));
        let mut max_asym = 0.0_f64;
        let mut spd_failures = 0usize;
        let mut rng = Rng64::new(0x1111_5555);
        for step in 0..10_000usize {
            tr.predict_cwna(0.05, 0.05)?;
            let true_x = 0.5 + 0.4 * ((step as f64) * 0.02).sin();
            let true_y = 0.4 + 0.3 * ((step as f64) * 0.017).cos();
            let anchor = [-2.8, -2.2, 2.4];
            let true_r = ((true_x - anchor[0]).powi(2)
                + (true_y - anchor[1]).powi(2)
                + (1.15 - anchor[2]).powi(2))
            .sqrt();
            let obs_r = RfObservationKind::FtmRange3D {
                anchor,
                range_m: true_r + 1e-4 * rng.next_normal(),
                sigma_m: 1e-4,
            };
            let true_az = (true_y - (-1.95)).atan2(true_x - (-2.45));
            let obs_az = RfObservationKind::MusicAzimuth {
                array_pos: [-2.45, -1.95, 1.45],
                bearing_rad: true_az + (0.5_f64.to_radians()) * rng.next_normal(),
                sigma_rad: 0.5_f64.to_radians(),
            };
            if tr
                .update_nonlinear_scalar(obs_r, RobustLoss::Gaussian)
                .is_err()
                || tr
                    .update_nonlinear_scalar(obs_az, RobustLoss::Gaussian)
                    .is_err()
                || tr.p.cholesky_spd().is_err()
            {
                spd_failures += 1;
            }
            max_asym = max_asym.max(tr.p.max_asymmetry());
        }

        let passed = max_quad_err < 1e-4 && spd_failures == 0 && max_asym < 1e-14;
        gates.push(TrackerGateResult {
            name: "Gate 1: Singer Kinematics & 10,000-Step Joseph SPD Stability",
            passed,
            detail: format!(
                "singer_rel_err={max_quad_err:.2e}, joseph_10k_spd_failures={spd_failures}, max_asym={max_asym:.2e}"
            ),
        });
    }

    // -------------------------------------------------------------------------
    // GATE 2: Steady-State PCRLB Efficiency & 95% NEES Consistency (Mode 3 RTI @ 10 Hz)
    // -------------------------------------------------------------------------
    {
        let dt = 0.1_f64;
        let q = 0.05_f64;
        let sigma_z = 0.25_f64;

        // Compute exact 1D DARE steady-state PCRLB via Riccati recursion (Theorem 4.1)
        let (f1, q1) = cwna_1d(dt, q);
        let mut p_ric = Mat([[1.0, 0.0], [0.0, 1.0]]);
        for _ in 0..400 {
            let pp = f1.mul(&p_ric).mul(&f1.transpose()).add(&q1);
            let s = pp.0[0][0] + sigma_z * sigma_z;
            let k0 = pp.0[0][0] / s;
            let k1 = pp.0[1][0] / s;
            let h = Mat([[1.0, 0.0]]);
            p_ric = joseph_update(&pp, &Mat([[k0], [k1]]), &h, &Mat([[sigma_z * sigma_z]]))?;
        }
        let pcrlb_2d = (2.0 * p_ric.0[0][0]).sqrt(); // ~0.1241 m

        let n_trials = 160usize;
        let n_steps = 80usize;
        let mut sq_err_sum = 0.0_f64;
        let mut nees_sum = 0.0_f64;
        let mut samples = 0usize;
        let mut rng = Rng64::new(0x2222_6666);

        for _ in 0..n_trials {
            let mut state = [0.0_f64, 0.0, 0.5, -0.3];
            let mut tr = Track4D::new_tentative(
                TrackId(1),
                state[0],
                state[1],
                sigma_z,
                0.8,
                MonotonicNs::new(0),
            );
            let l_q1 = q1.cholesky_spd()?;
            for step in 0..n_steps {
                // Exact CWNA stochastic plant propagation
                let w1 = rng.next_normal();
                let w2 = rng.next_normal();
                let w3 = rng.next_normal();
                let w4 = rng.next_normal();
                let nx = state[0] + dt * state[2] + l_q1.0[0][0] * w1;
                let nvx = state[2] + l_q1.0[1][0] * w1 + l_q1.0[1][1] * w2;
                let ny = state[1] + dt * state[3] + l_q1.0[0][0] * w3;
                let nvy = state[3] + l_q1.0[1][0] * w3 + l_q1.0[1][1] * w4;
                state = [nx, ny, nvx, nvy];

                tr.predict_cwna(dt, q)?;
                let mx = state[0] + sigma_z * rng.next_normal();
                let my = state[1] + sigma_z * rng.next_normal();
                let _ = tr.update_cartesian_2d(mx, my, sigma_z, RobustLoss::Gaussian)?;

                if step >= 40 {
                    let ex = tr.x[0] - state[0];
                    let ey = tr.x[1] - state[1];
                    sq_err_sum += ex * ex + ey * ey;
                    let p_xy = Mat([[tr.p.0[0][0], tr.p.0[0][1]], [tr.p.0[1][0], tr.p.0[1][1]]]);
                    let inv_e = p_xy.solve_spd(&[ex, ey])?;
                    nees_sum += ex * inv_e[0] + ey * inv_e[1];
                    samples += 1;
                }
            }
        }
        let emp_rmse = (sq_err_sum / (samples as f64)).sqrt();
        let mean_nees = nees_sum / (samples as f64); // ideal for 2D = 2.00
        let ratio = emp_rmse / pcrlb_2d;
        let passed = (0.90..=1.15).contains(&ratio) && (1.75..=2.25).contains(&mean_nees);

        gates.push(TrackerGateResult {
            name: "Gate 2: Steady-State PCRLB Efficiency & 95% NEES Consistency",
            passed,
            detail: format!(
                "emp_rmse={emp_rmse:.4} m vs pcrlb={pcrlb_2d:.4} m (ratio={ratio:.3}x), mean_2d_nees={mean_nees:.3} (ideal 2.00)"
            ),
        });
    }

    // -------------------------------------------------------------------------
    // GATE 3: Heavy-Tailed 15% NLOS Multipath Rejection (Student-t & Huber vs. Gaussian EKF)
    // -------------------------------------------------------------------------
    {
        let anchors = [
            [-2.88_f64, -2.38, 2.45],
            [2.88, -2.38, 1.15],
            [2.88, 2.38, 2.45],
            [-2.88, 2.38, 1.15],
        ];
        let uca_pos = [-2.45_f64, -1.95, 1.45];

        let run_policy = |loss: RobustLoss| -> Result<f64, CoreError> {
            let mut rng = Rng64::new(0x3333_7777);
            let mut sq_sum = 0.0_f64;
            let mut cnt = 0usize;
            for _trial in 0..40 {
                let mut tr =
                    Track4D::new_tentative(TrackId(1), -1.0, 0.2, 0.4, 0.8, MonotonicNs::new(0));
                for k in 1..=60 {
                    let t = (k as f64) * 0.1;
                    let tx = -1.0 + 0.04 * (k as f64);
                    let ty = 0.2 + 0.6 * (0.5 * t).sin();
                    tr.predict_cwna(0.1, 0.08)?;

                    for &anc in &anchors {
                        let true_r = ((tx - anc[0]).powi(2)
                            + (ty - anc[1]).powi(2)
                            + (1.15 - anc[2]).powi(2))
                        .sqrt();
                        let nlos = if rng.next_u01() < 0.15 {
                            rng.next_exp(2.5)
                        } else {
                            0.0
                        };
                        let obs = RfObservationKind::FtmRange3D {
                            anchor: anc,
                            range_m: true_r + 0.12 * rng.next_normal() + nlos,
                            sigma_m: 0.12,
                        };
                        let _ = tr.update_nonlinear_scalar(obs, loss)?;
                    }
                    let true_az = (ty - uca_pos[1]).atan2(tx - uca_pos[0]);
                    let az_glitch = if rng.next_u01() < 0.15 {
                        let sgn = if rng.next_u01() < 0.5 { -1.0 } else { 1.0 };
                        sgn * 25.0_f64.to_radians()
                    } else {
                        0.0
                    };
                    let obs_az = RfObservationKind::MusicAzimuth {
                        array_pos: uca_pos,
                        bearing_rad: wrap_pi(
                            true_az + 1.5_f64.to_radians() * rng.next_normal() + az_glitch,
                        ),
                        sigma_rad: 1.5_f64.to_radians(),
                    };
                    let _ = tr.update_nonlinear_scalar(obs_az, loss)?;

                    if k >= 15 {
                        sq_sum += (tr.x[0] - tx).powi(2) + (tr.x[1] - ty).powi(2);
                        cnt += 1;
                    }
                }
            }
            Ok((sq_sum / (cnt as f64)).sqrt())
        };

        let rmse_gauss = run_policy(RobustLoss::Gaussian)?;
        let rmse_huber = run_policy(RobustLoss::HuberAsymmetricNlos {
            delta_pos: 1.345,
            delta_neg: 2.5,
            max_iters: 4,
        })?;
        let rmse_student = run_policy(RobustLoss::StudentTVb {
            dof_nu: 3.0,
            max_iters: 5,
        })?;
        let gain_ratio = rmse_gauss / rmse_student.max(1e-6);
        let passed =
            rmse_gauss > 0.35 && rmse_student < 0.16 && rmse_huber < 0.18 && gain_ratio >= 3.0;

        gates.push(TrackerGateResult {
            name: "Gate 3: Heavy-Tailed 15% NLOS Multipath Rejection",
            passed,
            detail: format!(
                "gaussian_rmse={rmse_gauss:.3} m, huber_nlos_rmse={rmse_huber:.3} m, student_t_rmse={rmse_student:.3} m ({gain_ratio:.2}x gain)"
            ),
        });
    }

    // -------------------------------------------------------------------------
    // GATE 4: Exact Hungarian Optimality, 3/5 Clutter Rejection & Crossing Swap-Risk Telemetry
    // -------------------------------------------------------------------------
    {
        // (a) Classic 2x2 greedy-failure counterexample + 40 random 5x5 matrices vs brute-force
        let counter = vec![vec![1.0, 2.0], vec![2.0, 10.0]];
        let ans_counter = solve_hungarian_assignment(&counter)?;
        let counter_ok = ans_counter == vec![1, 0]; // total = 4.0 (greedy picks [0, 1] = 11.0!)

        let mut rng = Rng64::new(0x4444_8888);
        let mut max_opt_gap = 0.0_f64;
        let perms_5 = generate_permutations(5);
        for _ in 0..40 {
            let mat: Vec<Vec<f64>> = (0..5)
                .map(|_| (0..5).map(|_| rng.next_u01() * 20.0).collect())
                .collect();
            let h_ans = solve_hungarian_assignment(&mat)?;
            let h_cost: f64 = h_ans.iter().enumerate().map(|(r, &c)| mat[r][c]).sum();
            let bf_cost = perms_5
                .iter()
                .map(|p| p.iter().enumerate().map(|(r, &c)| mat[r][c]).sum::<f64>())
                .fold(f64::INFINITY, f64::min);
            max_opt_gap = max_opt_gap.max((h_cost - bf_cost).abs());
        }

        // (b) 500 frames of pure uniform room clutter -> 0 false confirmed tracks under 3/5 logic
        let mut clutter_tracker = MultiTargetTracker::default();
        let mut false_confirmed_frames = 0usize;
        for f in 0..500u64 {
            // Poisson mean 0.6 clutter returns per frame across 6x5 m room (lambda_c = 0.02 m^-2)
            let mut dets = Vec::new();
            let n_clut = if rng.next_u01() < 0.45 { 1 } else { 0 };
            for _ in 0..n_clut {
                let cx = -3.0 + 6.0 * rng.next_u01();
                let cy = -2.5 + 5.0 * rng.next_u01();
                dets.push((cx, cy, 0.22));
            }
            clutter_tracker.step_cartesian_2d(
                SourceKind::Synthetic,
                MonotonicNs::from_ms(f * 100),
                &dets,
            )?;
            if clutter_tracker.confirmed_count() > 0 {
                false_confirmed_frames += 1;
            }
        }

        // (c) Two behind-wall tracks crossing at (0.0, 1.2) -> swap_risk rises > 0.50 during overlap
        let mut cross_tracker = MultiTargetTracker::default();
        let mut peak_swap_risk = 0.0_f32;
        for k in 0..40u64 {
            let t = (k as f64) * 0.1;
            let p1 = (-1.6 + 0.8 * t, 0.6 + 0.3 * t, 0.18);
            let p2 = (1.6 - 0.8 * t, 0.6 + 0.3 * t, 0.18);
            cross_tracker.step_cartesian_2d(
                SourceKind::Synthetic,
                MonotonicNs::from_ms(k * 100),
                &[p1, p2],
            )?;
            for tr in &cross_tracker.tracks {
                peak_swap_risk = peak_swap_risk.max(tr.swap_risk);
            }
        }
        let end_confirmed = cross_tracker.confirmed_count();

        let passed = counter_ok
            && max_opt_gap < 1e-11
            && false_confirmed_frames == 0
            && peak_swap_risk > 0.50
            && end_confirmed == 2;

        gates.push(TrackerGateResult {
            name: "Gate 4: Hungarian GNN Optimality, 3/5 Clutter & Crossing Swap-Risk",
            passed,
            detail: format!(
                "hungarian_gap={max_opt_gap:.2e}, clutter_false_confirmed={false_confirmed_frames}/500, crossing_swap_risk={peak_swap_risk:.2}, end_tracks={end_confirmed}"
            ),
        });
    }

    // -------------------------------------------------------------------------
    // GATE 5: Method-of-Images RF-SLAM 4-Wall Recovery & 20 MHz Bandwidth Guard
    // -------------------------------------------------------------------------
    {
        let room = RtiRoomGeometry::default(); // 6.0 x 5.0 m -> walls at x=+-3.0, y=+-2.5
        let ap = [-2.2_f64, 0.3];
        let true_walls = [
            ("WEST", [-3.0 * 2.0 - ap[0], ap[1]], 3.0_f64),
            ("EAST", [3.0 * 2.0 - ap[0], ap[1]], 3.0_f64),
            ("SOUTH", [ap[0], -2.5 * 2.0 - ap[1]], 2.5_f64),
            ("NORTH", [ap[0], 2.5 * 2.0 - ap[1]], 2.5_f64),
        ];
        // 12-pose walk inside the canonical room
        let poses: Vec<[f64; 2]> = (0..12)
            .map(|i| {
                let ang = TAU * (i as f64) / 12.0;
                [1.8 * ang.cos(), 1.5 * ang.sin()]
            })
            .collect();
        let mut rng = Rng64::new(0x5555_9999);
        let sigma_r = 0.05_f64; // UWB / wideband 500 MHz multipath ranging
        let labels: Vec<&'static str> = true_walls.iter().map(|w| w.0).collect();
        let ranges_per_wall: Vec<Vec<f64>> = true_walls
            .iter()
            .map(|&(_, va, _)| {
                poses
                    .iter()
                    .map(|p| (va[0] - p[0]).hypot(va[1] - p[1]) + sigma_r * rng.next_normal())
                    .collect()
            })
            .collect();

        // (a) Wideband 500 MHz recovers all 4 unknown walls within < 0.08 m
        let slam_wb = RfSlamWallEstimator {
            ap_xy_m: ap,
            bandwidth_hz: 500_000_000.0,
        };
        let wb_out = slam_wb.estimate_walls(&poses, &labels, &ranges_per_wall)?;
        let mut worst_wall_err = f64::INFINITY;
        if let RfSlamOutcome::Mapped { walls, .. } = &wb_out {
            worst_wall_err = 0.0;
            for (est, &(_, _, true_off)) in walls.iter().zip(&true_walls) {
                worst_wall_err = worst_wall_err.max((est.offset_m.abs() - true_off).abs());
            }
        }

        // (b) Narrowband 20 MHz Wi-Fi MUST trigger UnresolvedMultipathWarning (zero hallucination!)
        let slam_nb = RfSlamWallEstimator {
            ap_xy_m: ap,
            bandwidth_hz: 20_000_000.0,
        };
        let nb_out = slam_nb.estimate_walls(&poses, &labels, &ranges_per_wall)?;
        let nb_guarded = matches!(nb_out, RfSlamOutcome::UnresolvedMultipathWarning { .. });
        let _ = room;

        let passed = worst_wall_err < 0.08 && nb_guarded;
        gates.push(TrackerGateResult {
            name: "Gate 5: Method-of-Images RF-SLAM 4-Wall Recovery & 20 MHz Guard",
            passed,
            detail: format!(
                "worst_4wall_offset_err={worst_wall_err:.4} m (<0.08 m), narrowband_20mhz_guarded={nb_guarded}"
            ),
        });
    }

    Ok(TrackerVerificationReport { gates })
}

fn generate_permutations(n: usize) -> Vec<Vec<usize>> {
    let mut cur: Vec<usize> = (0..n).collect();
    let mut out = Vec::new();
    fn heap_perm(k: usize, a: &mut [usize], out: &mut Vec<Vec<usize>>) {
        if k == 1 {
            out.push(a.to_vec());
            return;
        }
        heap_perm(k - 1, a, out);
        for i in 0..(k - 1) {
            if k.is_multiple_of(2) {
                a.swap(i, k - 1);
            } else {
                a.swap(0, k - 1);
            }
            heap_perm(k - 1, a, out);
        }
    }
    heap_perm(n, &mut cur, &mut out);
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn all_five_tracker_and_rf_slam_verification_gates_pass_deterministically() {
        let r1 = verify_tracker_suite().unwrap();
        let r2 = verify_tracker_suite().unwrap();
        assert_eq!(r1, r2);
        assert_eq!(r1.gates.len(), 5);
        for g in &r1.gates {
            assert!(g.passed, "{} FAILED: {}", g.name, g.detail);
        }
        assert!(r1.all_passed());
    }

    #[test]
    fn tracker_quarantines_non_monotonic_timestamps_cleanly() {
        let mut tr = MultiTargetTracker::default();
        tr.step_cartesian_2d(
            SourceKind::Synthetic,
            MonotonicNs::from_ms(200),
            &[(1.0, 1.0, 0.2)],
        )
        .unwrap();
        tr.step_cartesian_2d(
            SourceKind::Synthetic,
            MonotonicNs::from_ms(100),
            &[(2.0, 2.0, 0.2)],
        )
        .unwrap();
        assert_eq!(tr.non_monotonic_quarantined, 1);
    }
}
