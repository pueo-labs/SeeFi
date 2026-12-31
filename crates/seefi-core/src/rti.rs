//! Real multi-node Radio Tomographic Imaging (RTI) through-wall inverse solver.
//!
//! Implements the Wilson–Patwari (IEEE TMC 2010) regularized Gaussian-process / Tikhonov
//! tomographic reconstruction using the exact Representer Theorem dual formulation:
//!
//!   `x_hat = C * W^T * (W * C * W^T + alpha * I_M)^{-1} * delta_y`
//!
//! where `W` is the `M x P` First-Fresnel-Zone elliptical link weight matrix across `M = N(N-1)/2`
//! bidirectional RF links and `C` is the exponential spatial covariance prior
//! `C_{i,j} = sigma_x^2 * exp(-||r_i - r_j|| / delta_c)`.
//!
//! Solving the `M x M` symmetric positive-definite system via pure-Rust Cholesky factorization
//! yields both the exact linear reconstruction operator `Pi = C * W^T * A^{-1}` (sub-millisecond
//! real-time frame updates) and the exact pixel-wise posterior uncertainty variance.
//!
//! Epistemic boundary: RTI reconstructs *RF attenuation perturbations* caused by dielectric
//! scatterers crossing link Fresnel zones; it does not produce optical silhouettes or prove
//! a room is empty when `delta_y ~ 0`.

use crate::error::CoreError;
use crate::people::{Person, PersonFinder};
use crate::provenance::SourceKind;

/// Smallest reconstructed attenuation reported as a hotspot.
const MIN_ALERT: f32 = 0.72;
/// Maximum standard-deviation multiple applied to per-pixel noise under the random-field CFAR bound.
pub const NULL_SIGMAS: f32 = 5.0;
/// Lower floor on the random-field z-score threshold so sparse 1-link geometries stay conservative.
pub const MIN_CFAR_SIGMAS: f32 = 3.5;
/// Target empty-room family-wise false-hotspot probability under Gaussian link noise (0.01%).
///
/// Leaving a 100x buffer below the 1-in-100 empty-room limit absorbs finite calibration noise
/// estimation, whole-dB quantization, mild heavy tails, and weak secondary sidelobe residuals.
pub const TARGET_NULL_FWER: f64 = 0.0001;

/// Physical 2D/3D room geometry and optional interior partition wall for RTI.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RtiRoomGeometry {
    /// Room width along X in meters (`[-width_m/2, +width_m/2]`).
    pub width_m: f32,
    /// Room depth along Y in meters (`[-depth_m/2, +depth_m/2]`).
    pub depth_m: f32,
    /// Room ceiling height along Z in meters.
    pub height_m: f32,
    /// Interior drywall partition Y coordinate in meters.
    pub partition_y_m: f32,
    /// Interior drywall partition X span `[x_min, x_max]` in meters (leaving a doorway gap).
    pub partition_x_span: (f32, f32),
    /// Nominal static through-wall attenuation of the drywall partition in dB.
    pub partition_loss_db: f32,
    /// Height of the perimeter transceiver ring above floor in meters.
    pub sensor_z_m: f32,
}

impl Default for RtiRoomGeometry {
    fn default() -> Self {
        Self {
            width_m: 6.0,
            depth_m: 5.0,
            height_m: 2.8,
            partition_y_m: 0.15,
            partition_x_span: (-3.0, 2.05),
            partition_loss_db: 3.2,
            sensor_z_m: 1.15,
        }
    }
}

/// One perimeter RF transceiver node (e.g., ESP32-S3 / ESP32-C5 mesh participant).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RtiNode {
    /// Node index (`0..N`).
    pub id: usize,
    /// X position in meters.
    pub x_m: f32,
    /// Y position in meters.
    pub y_m: f32,
    /// Z height in meters.
    pub z_m: f32,
}

/// One bidirectional RF link between two perimeter nodes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RtiLink {
    /// Source node index.
    pub a: usize,
    /// Destination node index.
    pub b: usize,
    /// Euclidean link length in meters.
    pub length_m: f32,
    /// True if the straight-line LOS ray passes through the interior drywall partition.
    pub crosses_wall: bool,
}

/// Synthetic dielectric scatterer (e.g., moving torso-scale cylinder) for forward verification.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SyntheticScatterer {
    /// True center X in meters.
    pub x_m: f32,
    /// True center Y in meters.
    pub y_m: f32,
    /// Effective RF shadowing radius in meters (`~0.35 m` for human torso).
    pub radius_m: f32,
    /// Peak attenuation density in `dB / m`.
    pub attenuation_db_per_m: f32,
    /// True if located behind the interior partition wall (`y > partition_y_m`).
    pub behind_wall: bool,
}

/// Reconstructed local attenuation hotspot extracted from the RTI inverse field.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RtiHotspot {
    /// Estimated X coordinate in meters.
    pub x_m: f32,
    /// Estimated Y coordinate in meters.
    pub y_m: f32,
    /// Peak reconstructed attenuation perturbation in `dB` equivalent units. In a live mesh, the
    /// loss on a link straight through the person, in dB.
    pub peak_attenuation: f32,
    /// Uncertainty radius in meters: a nominal radius from posterior variance, widened by
    /// measured link noise when that is known. Its coverage is not calibrated. On published
    /// measurements of real people it held the true position less often than 90% of the time
    /// (docs/field-evidence.md).
    pub uncertainty_radius_m: f32,
    /// Whether the reconstructed hotspot lies behind the interior drywall partition.
    pub behind_wall: bool,
}

/// Complete output of one RTI tomographic reconstruction frame.
#[derive(Debug, Clone, PartialEq)]
pub struct RtiReconstruction {
    /// Provenance of the link measurements (`Synthetic`, `Replay`, or `Live`).
    pub source: SourceKind,
    /// Grid columns along X.
    pub nx: usize,
    /// Grid rows along Y.
    pub ny: usize,
    /// Reconstructed attenuation perturbation field (`nx * ny`, row-major `iy * nx + ix`).
    pub field: Vec<f32>,
    /// Exact posterior standard deviation per pixel (`nx * ny`) from Gaussian-process covariance.
    pub posterior_std: Vec<f32>,
    /// Measured link attenuation deltas `delta_y` (`M` links, positive = increased shadowing).
    pub link_deltas_db: Vec<f32>,
    /// Extracted distinct hotspots above the statistical detection threshold.
    pub hotspots: Vec<RtiHotspot>,
    /// Maximum reconstructed voxel value across the room.
    pub max_value: f32,
    /// Detection threshold used for hotspot extraction.
    pub alert_threshold: f32,
    /// Number of online links contributing to this reconstruction frame (`<= solver.links.len()`).
    pub online_links: usize,
    /// Log/gateway monotonic timestamp in milliseconds when reconstructed from a mesh stream.
    pub log_ts_ms: Option<u64>,
}

/// Diagnostics for per-pixel Constant False Alarm Rate (CFAR) and Adler-Taylor random-field
/// excursion thresholding computed from the measured empty-room link noise.
#[derive(Debug, Clone, PartialEq)]
pub struct RtiCfarDiagnostics {
    /// Random-field standardized z-score threshold solved from the Adler-Taylor expected Euler
    /// characteristic at [`TARGET_NULL_FWER`] (clamped to `[MIN_CFAR_SIGMAS, NULL_SIGMAS]`).
    pub z_threshold: f32,
    /// 1D boundary Lipschitz-Killing curvature `L1` of the interior noise-response manifold.
    pub lipschitz_l1: f64,
    /// 2D area Lipschitz-Killing curvature `L2` (effective resolution elements) of the interior field.
    pub lipschitz_l2: f64,
    /// Target Gaussian empty-room family-wise false-hotspot rate used to solve `z_threshold`.
    pub target_null_fwer: f64,
    /// Smallest per-pixel detection threshold across the interior imaging lattice, in dB units.
    pub pixel_threshold_min: f32,
    /// Median per-pixel detection threshold across the interior imaging lattice, in dB units.
    pub pixel_threshold_median: f32,
    /// Largest per-pixel detection threshold across the interior imaging lattice, in dB units.
    pub pixel_threshold_max: f32,
    /// Legacy room-wide flat threshold (`MIN_ALERT.max(NULL_SIGMAS * worst_null_std)`), in dB units.
    pub legacy_worst_threshold: f32,
    /// Exact per-pixel detection thresholds (`nx * ny`, row-major `iy * nx + ix`).
    pub pixel_thresholds: Vec<f32>,
}

/// Precomputed exact Tikhonov-MAP Radio Tomographic Imaging solver (`Pi = C W^T (W C W^T + alpha I)^-1`).
#[derive(Debug, Clone)]
pub struct RtiSolver {
    /// Room geometry.
    pub room: RtiRoomGeometry,
    /// Perimeter nodes.
    pub nodes: Vec<RtiNode>,
    /// Undirected RF links (`N * (N - 1) / 2`).
    pub links: Vec<RtiLink>,
    /// Grid resolution along X.
    pub nx: usize,
    /// Grid resolution along Y.
    pub ny: usize,
    /// Pixel center X coordinates (`nx`).
    pub xs: Vec<f32>,
    /// Pixel center Y coordinates (`ny`).
    pub ys: Vec<f32>,
    /// Diagonal regularization already present in `gram_a`.
    reg_alpha: f32,
    /// Forward elliptical Fresnel weight matrix `W` (`links.len() * (nx * ny)`).
    weights: Vec<f32>,
    /// Precomputed exact linear inversion matrix `Pi` (`(nx * ny) * links.len()`).
    proj: Vec<f32>,
    /// Precomputed pixel-wise posterior standard deviation (`nx * ny`).
    posterior_std: Vec<f32>,
    /// Retained cross-covariance matrix `C * W^T` (`P x M`) for fast masked dropped-link inversion.
    cw_t: Vec<f32>,
    /// Retained `M x M` SPD Gram matrix `A = W C W^T + alpha I` for exact `A_OO` sub-Cholesky.
    gram_a: Vec<f64>,
}

/// Linear map from readings to image for one noise level, with per-pixel CFAR thresholds.
pub(crate) struct NoiseOperator {
    rows: Vec<f32>,
    pixel_thresholds: Vec<f32>,
    alert_threshold: f32,
    use_gp_clean: bool,
}

impl RtiSolver {
    /// Build a 12-node (`66`-link) perimeter RTI solver for `room` on a `36 x 30` voxel grid.
    pub fn build_default(room: RtiRoomGeometry) -> Result<Self, CoreError> {
        let nodes = default_perimeter_nodes(room);
        Self::build(room, nodes, 36, 30, 0.14, 0.85, 0.22)
    }

    /// Build an exact Tikhonov-MAP RTI solver with custom perimeter nodes and prior parameters.
    ///
    /// - `excess_path_m`: Fresnel elliptical excess path width (`lambda_ex` in meters).
    /// - `corr_len_m`: spatial correlation length `delta_c` of the exponential prior `C`.
    /// - `reg_alpha`: Tikhonov regularization ratio `alpha = sigma_n^2 / sigma_x^2`.
    pub fn build(
        room: RtiRoomGeometry,
        nodes: Vec<RtiNode>,
        nx: usize,
        ny: usize,
        excess_path_m: f32,
        corr_len_m: f32,
        reg_alpha: f32,
    ) -> Result<Self, CoreError> {
        if nodes.len() < 4 || nx < 8 || ny < 8 {
            return Err(CoreError::Render(
                "RTI solver requires >= 4 nodes and >= 8x8 grid".to_owned(),
            ));
        }

        let mut links = Vec::new();
        for i in 0..nodes.len() {
            for j in (i + 1)..nodes.len() {
                let a = nodes[i];
                let b = nodes[j];
                let len = (b.x_m - a.x_m).hypot(b.y_m - a.y_m);
                if len > 0.25 {
                    let crosses_wall = segment_crosses_partition(
                        a.x_m,
                        a.y_m,
                        b.x_m,
                        b.y_m,
                        room.partition_y_m,
                        room.partition_x_span,
                    );
                    links.push(RtiLink {
                        a: i,
                        b: j,
                        length_m: len,
                        crosses_wall,
                    });
                }
            }
        }

        let m = links.len();
        let p = nx * ny;
        let dx = room.width_m / (nx as f32);
        let dy = room.depth_m / (ny as f32);
        let hx = room.width_m * 0.5;
        let hy = room.depth_m * 0.5;

        let xs: Vec<f32> = (0..nx).map(|ix| -hx + ((ix as f32) + 0.5) * dx).collect();
        let ys: Vec<f32> = (0..ny).map(|iy| -hy + ((iy as f32) + 0.5) * dy).collect();

        // 1. Assemble M x P elliptical First-Fresnel weight matrix W
        let mut weights = vec![0.0_f32; m * p];
        for (li, link) in links.iter().enumerate() {
            let na = nodes[link.a];
            let nb = nodes[link.b];
            let d = link.length_m;
            let inv_sqrt_d = 1.0 / d.sqrt().max(0.2);
            let mut row_sum = 0.0_f32;
            for iy in 0..ny {
                let py = ys[iy];
                for ix in 0..nx {
                    let px = xs[ix];
                    let da = (px - na.x_m).hypot(py - na.y_m);
                    let db = (px - nb.x_m).hypot(py - nb.y_m);
                    let excess = (da + db) - d;
                    if excess < excess_path_m {
                        let w = inv_sqrt_d * (1.0 - 0.45 * (excess / excess_path_m).max(0.0));
                        weights[li * p + iy * nx + ix] = w;
                        row_sum += w;
                    }
                }
            }
            // Normalize row so integral over the ellipse matches path length in meters
            if row_sum > 1e-6 {
                let scale = d / row_sum;
                for v in &mut weights[li * p..(li + 1) * p] {
                    *v *= scale;
                }
            }
        }

        // 2. Compute B = C * W^T (P x M) directly without materializing full P x P matrix C!
        //    B[j, m] = sum_k C(r_j, r_k) * W[m, k] over nonzero entries of W[m, :].
        let inv_corr = 1.0 / corr_len_m.max(0.1);
        let mut cw_t = vec![0.0_f64; p * m];
        for li in 0..m {
            let mut active: Vec<(usize, f32, f32, f64)> = Vec::new();
            for (iy, &ky) in ys.iter().enumerate() {
                for (ix, &kx) in xs.iter().enumerate() {
                    let k = iy * nx + ix;
                    let wk = weights[li * p + k];
                    if wk > 0.0 {
                        active.push((k, kx, ky, f64::from(wk)));
                    }
                }
            }
            for (iy, &py) in ys.iter().enumerate() {
                for (ix, &px) in xs.iter().enumerate() {
                    let j = iy * nx + ix;
                    let mut sum = 0.0_f64;
                    for &(_, kx, ky, wk) in &active {
                        let dist = (px - kx).hypot(py - ky);
                        if dist < corr_len_m * 4.5 {
                            sum += f64::from((-dist * inv_corr).exp()) * wk;
                        }
                    }
                    cw_t[j * m + li] = sum;
                }
            }
        }

        // 3. Assemble M x M symmetric positive-definite Gram matrix A = W * (C * W^T) + alpha * I
        let mut a_mat = vec![0.0_f64; m * m];
        for i in 0..m {
            for j in i..m {
                let mut dot = 0.0_f64;
                for k in 0..p {
                    let wi = f64::from(weights[i * p + k]);
                    if wi != 0.0 {
                        dot += wi * cw_t[k * m + j];
                    }
                }
                if i == j {
                    dot += f64::from(reg_alpha);
                }
                a_mat[i * m + j] = dot;
                a_mat[j * m + i] = dot;
            }
        }

        // 4. Pure-Rust Cholesky factorization A = L * L^T
        let l_chol = cholesky_lower(&a_mat, m)?;

        // 5. Solve A * X_j = (C * W^T)_j^T for every pixel j -> exact linear operator Pi[j, :]
        //    and exact posterior variance Var(x_j | y) = 1.0 - (C W^T)_j * A^{-1} * (W C)_j.
        let mut proj = vec![0.0_f32; p * m];
        let mut posterior_std = vec![0.0_f32; p];
        let mut rhs = vec![0.0_f64; m];
        for j in 0..p {
            rhs.copy_from_slice(&cw_t[j * m..(j + 1) * m]);
            let sol = cholesky_solve(&l_chol, m, &rhs);
            let mut explained_var = 0.0_f64;
            for li in 0..m {
                proj[j * m + li] = sol[li] as f32;
                explained_var += cw_t[j * m + li] * sol[li];
            }
            let post_var = (1.0 - explained_var).clamp(0.02, 1.0);
            posterior_std[j] = post_var.sqrt() as f32;
        }

        let cw_t_f32: Vec<f32> = cw_t.iter().map(|&v| v as f32).collect();

        Ok(Self {
            room,
            nodes,
            links,
            nx,
            ny,
            xs,
            ys,
            reg_alpha,
            weights,
            proj,
            posterior_std,
            cw_t: cw_t_f32,
            gram_a: a_mat,
        })
    }

    /// Forward physical simulator: compute realistic baseline-differenced link attenuation deltas
    /// `delta_y` (in dB) for a set of dielectric scatterers plus deterministic measurement noise.
    #[must_use]
    pub fn simulate_link_deltas(
        &self,
        scatterers: &[SyntheticScatterer],
        noise_std_db: f32,
        seed: u64,
    ) -> Vec<f32> {
        let p = self.nx * self.ny;
        let mut true_field = vec![0.0_f32; p];
        for iy in 0..self.ny {
            let py = self.ys[iy];
            for ix in 0..self.nx {
                let px = self.xs[ix];
                let mut val = 0.0_f32;
                for s in scatterers {
                    let r = (px - s.x_m).hypot(py - s.y_m);
                    let sigma = (s.radius_m * 0.72).max(0.12);
                    let g = (-0.5 * (r / sigma).powi(2)).exp();
                    val += s.attenuation_db_per_m * g;
                }
                true_field[iy * self.nx + ix] = val;
            }
        }

        let mut rng_state = seed ^ 0x9E37_79B9_7F4A_7C15;
        let mut next_normal = || -> f32 {
            // Deterministic SplitMix64 + Box-Muller
            let mut next_u = || -> f64 {
                rng_state = rng_state.wrapping_add(0x9E37_79B9_7F4A_7C15);
                let mut z = rng_state;
                z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                z ^= z >> 31;
                ((z >> 11) as f64 + 0.5) / ((1u64 << 53) as f64)
            };
            let u1 = next_u().clamp(1e-12, 1.0);
            let u2 = next_u();
            ((-2.0 * u1.ln()).sqrt() * (core::f64::consts::TAU * u2).cos()) as f32
        };

        let m = self.links.len();
        let mut deltas = Vec::with_capacity(m);
        for (li, link) in self.links.iter().enumerate() {
            let mut y = 0.0_f32;
            let row = &self.weights[li * p..(li + 1) * p];
            for (w, &x) in row.iter().zip(&true_field) {
                y += (*w) * x;
            }
            // Wall-crossing links experience realistic extra thermal/multipath jitter
            let sigma = if link.crosses_wall {
                noise_std_db * 1.35
            } else {
                noise_std_db
            };
            deltas.push(y + sigma * next_normal());
        }
        deltas
    }

    /// Reconstruct the 2D/3D RF attenuation perturbation field & hotspots from `link_deltas_db`.
    pub fn reconstruct(
        &self,
        source: SourceKind,
        link_deltas_db: &[f32],
    ) -> Result<RtiReconstruction, CoreError> {
        let m = self.links.len();
        if link_deltas_db.len() != m {
            return Err(CoreError::Render(
                "RTI link_deltas_db length must match solver.links.len()".to_owned(),
            ));
        }

        let p = self.nx * self.ny;
        let mut field = vec![0.0_f32; p];
        let mut max_val = 0.0_f32;

        for (j, slot) in field.iter_mut().enumerate().take(p) {
            let row = &self.proj[j * m..(j + 1) * m];
            let mut sum = 0.0_f32;
            for (&pi, &dy) in row.iter().zip(link_deltas_db) {
                sum += pi * dy;
            }
            let clamped = sum.max(0.0);
            *slot = clamped;
            if clamped > max_val {
                max_val = clamped;
            }
        }

        let alert_threshold = MIN_ALERT;
        let hotspots = self.extract_hotspots(&field, &self.posterior_std, alert_threshold);

        Ok(RtiReconstruction {
            source,
            nx: self.nx,
            ny: self.ny,
            field,
            posterior_std: self.posterior_std.clone(),
            link_deltas_db: link_deltas_db.to_vec(),
            hotspots,
            max_value: max_val,
            alert_threshold,
            online_links: m,
            log_ts_ms: None,
        })
    }

    /// A person finder for the same room and links.
    pub(crate) fn person_finder(&self) -> Result<PersonFinder, CoreError> {
        let nodes: Vec<(f64, f64)> = self
            .nodes
            .iter()
            .map(|n| (f64::from(n.x_m), f64::from(n.y_m)))
            .collect();
        let links: Vec<(usize, usize)> = self.links.iter().map(|l| (l.a, l.b)).collect();
        let half = (
            f64::from(self.room.width_m) / 2.0,
            f64::from(self.room.depth_m) / 2.0,
        );
        // Large rooms get a coarser grid, so that live drawing keeps up.
        let step = (4.0 * half.0 * half.1 / 6_000.0).sqrt().max(0.1);
        PersonFinder::new(&nodes, &links, (-half.0, -half.1), half, step)
    }

    /// The marker for one person that the finder reports.
    pub(crate) fn marker(&self, p: &Person) -> RtiHotspot {
        RtiHotspot {
            x_m: p.x_m as f32,
            y_m: p.y_m as f32,
            peak_attenuation: p.loss_db as f32,
            uncertainty_radius_m: p.ring_m as f32,
            behind_wall: p.y_m as f32 > self.room.partition_y_m,
        }
    }

    /// Look up the undirected link index joining two node IDs (`tx_id != rx_id`).
    #[must_use]
    pub fn find_link_by_node_ids(&self, tx_id: usize, rx_id: usize) -> Option<usize> {
        if tx_id == rx_id {
            return None;
        }
        self.links.iter().position(|link| {
            let ida = self.nodes[link.a].id;
            let idb = self.nodes[link.b].id;
            (ida == tx_id && idb == rx_id) || (ida == rx_id && idb == tx_id)
        })
    }

    /// Exact masked dual Gaussian-Process reconstruction under missing / dropped links (Monograph #11).
    ///
    /// Unlike naive zero-filling (which suffers MNAR target erasure when a shadowing body causes
    /// packet loss), this extracts the online link index set $\mathcal{O}$, factors the exact SPD
    /// submatrix $A_{\mathcal{O}\mathcal{O}}$, computes the exact conditional posterior mean
    /// $\hat{\mathbf{x}}_{\mathcal{O}}$, and inflates posterior variance wherever links dropped.
    pub fn reconstruct_masked(
        &self,
        source: SourceKind,
        observed_deltas: &[Option<f32>],
    ) -> Result<RtiReconstruction, CoreError> {
        self.solve(source, observed_deltas, None, false)
            .map(|(recon, _)| recon)
    }

    /// Masked reconstruction that knows how noisy each link is.
    ///
    /// Noisy links get less weight, each pixel is gated by its own Constant False Alarm Rate
    /// (CFAR) null standard deviation scaled by the Adler-Taylor 2D random-field excursion
    /// threshold (bounded above by [`NULL_SIGMAS`] at [`TARGET_NULL_FWER`]), and each ring follows
    /// from noise and peak curvature.
    pub fn reconstruct_with_noise(
        &self,
        source: SourceKind,
        observed_deltas: &[Option<f32>],
        link_std_db: &[f32],
    ) -> Result<RtiReconstruction, CoreError> {
        self.reconstruct_with_noise_diagnostics(source, observed_deltas, link_std_db)
            .map(|(recon, _)| recon)
    }

    /// Like [`Self::reconstruct_with_noise`], also returning the exact per-pixel CFAR and
    /// Adler-Taylor random-field diagnostics for the active link set.
    pub fn reconstruct_with_noise_diagnostics(
        &self,
        source: SourceKind,
        observed_deltas: &[Option<f32>],
        link_std_db: &[f32],
    ) -> Result<(RtiReconstruction, RtiCfarDiagnostics), CoreError> {
        self.validate_link_std(link_std_db)?;
        let (recon, diag) = self.solve(source, observed_deltas, Some(link_std_db), false)?;
        let diag = diag.unwrap_or_else(|| RtiCfarDiagnostics::fallback(self.nx * self.ny));
        Ok((recon, diag))
    }

    /// Compute the per-pixel CFAR and Adler-Taylor random-field diagnostics when all links are
    /// online with measured empty-room standard deviations `link_std_db`.
    pub fn cfar_diagnostics(&self, link_std_db: &[f32]) -> Result<RtiCfarDiagnostics, CoreError> {
        self.validate_link_std(link_std_db)?;
        let (_, diag) = self.build_noise_operator_and_diag(link_std_db)?;
        Ok(diag)
    }

    /// Legacy room-wide flat threshold (`NULL_SIGMAS * max_j null_std[j]`) reconstruction on the
    /// same noise-weighted inverse field, exposed for offline A/B regression benchmarks.
    pub fn reconstruct_with_legacy_global_noise(
        &self,
        source: SourceKind,
        observed_deltas: &[Option<f32>],
        link_std_db: &[f32],
    ) -> Result<RtiReconstruction, CoreError> {
        self.validate_link_std(link_std_db)?;
        self.solve(source, observed_deltas, Some(link_std_db), true)
            .map(|(recon, _)| recon)
    }

    fn validate_link_std(&self, link_std_db: &[f32]) -> Result<(), CoreError> {
        if link_std_db.len() != self.links.len()
            || link_std_db.iter().any(|s| !s.is_finite() || *s < 0.0)
        {
            return Err(CoreError::Render(
                "RTI link noise needs one non-negative value per link".to_owned(),
            ));
        }
        Ok(())
    }

    fn build_noise_operator_and_diag(
        &self,
        link_std_db: &[f32],
    ) -> Result<(NoiseOperator, RtiCfarDiagnostics), CoreError> {
        let m = self.links.len();
        let p = self.nx * self.ny;
        let mut gram = self.gram_a.clone();
        for (i, std) in link_std_db.iter().enumerate() {
            gram[i * m + i] += f64::from(std * std - self.reg_alpha).max(0.0);
        }
        let chol = cholesky_lower(&gram, m)?;
        let mut rows = Vec::with_capacity(self.cw_t.len());
        let mut noise_rows = Vec::with_capacity(p * m);
        let mut row_buf = vec![0.0_f64; m];
        for row in self.cw_t.chunks_exact(m) {
            for (dst, &src) in row_buf.iter_mut().zip(row) {
                *dst = f64::from(src);
            }
            let sol = cholesky_solve(&chol, m, &row_buf);
            for (&s, &d) in sol.iter().zip(link_std_db) {
                noise_rows.push(s * f64::from(d));
                rows.push(s as f32);
            }
        }
        let diag = compute_cfar_from_noise_rows(self.nx, self.ny, m, &noise_rows);
        let op = NoiseOperator {
            rows,
            alert_threshold: diag.pixel_threshold_median,
            pixel_thresholds: diag.pixel_thresholds.clone(),
            use_gp_clean: true,
        };
        Ok((op, diag))
    }

    /// Precompute what [`Self::reconstruct_with_noise`] derives from the noise alone, for many
    /// readings with all links online.
    pub(crate) fn noise_operator(&self, link_std_db: &[f32]) -> Result<NoiseOperator, CoreError> {
        self.validate_link_std(link_std_db)?;
        self.build_noise_operator_and_diag(link_std_db)
            .map(|(op, _)| op)
    }

    /// Position of the strongest hotspot in one complete reading, if any.
    pub(crate) fn strongest_hotspot(
        &self,
        op: &NoiseOperator,
        deltas: &[f32],
    ) -> Option<(f32, f32)> {
        let spots = self.hotspots_with(op, deltas);
        spots.first().map(|h| (h.x_m, h.y_m))
    }

    /// Hotspots in one complete reading, strongest first.
    pub(crate) fn hotspots_with(&self, op: &NoiseOperator, deltas: &[f32]) -> Vec<RtiHotspot> {
        let m = self.links.len();
        let field = project_field(&op.rows, m, deltas);
        if op.use_gp_clean {
            let online: Vec<usize> = (0..m).collect();
            self.extract_hotspots_cfar_clean(
                field,
                deltas,
                &online,
                &op.rows,
                &self.posterior_std,
                &op.pixel_thresholds,
                None,
            )
        } else {
            self.extract_hotspots_with_thresholds(
                &field,
                &self.posterior_std,
                None,
                op.alert_threshold,
            )
        }
    }

    fn solve(
        &self,
        source: SourceKind,
        observed_deltas: &[Option<f32>],
        link_std_db: Option<&[f32]>,
        legacy_global_threshold: bool,
    ) -> Result<(RtiReconstruction, Option<RtiCfarDiagnostics>), CoreError> {
        let m = self.links.len();
        if observed_deltas.len() != m {
            return Err(CoreError::Render(
                "RTI observed_deltas length must match solver.links.len()".to_owned(),
            ));
        }

        let online: Vec<usize> = observed_deltas
            .iter()
            .enumerate()
            .filter_map(|(i, v)| v.and_then(|x| x.is_finite().then_some(i)))
            .collect();
        let mo = online.len();

        // Fast path: all links online -> reuse precomputed linear operator Pi
        if mo == m && link_std_db.is_none() {
            let dense: Vec<f32> = observed_deltas.iter().map(|v| v.unwrap_or(0.0)).collect();
            return Ok((self.reconstruct(source, &dense)?, None));
        }

        let p = self.nx * self.ny;
        let mut alert_threshold = MIN_ALERT;
        if mo == 0 {
            let diag = link_std_db.map(|_| RtiCfarDiagnostics::fallback(p));
            return Ok((
                RtiReconstruction {
                    source,
                    nx: self.nx,
                    ny: self.ny,
                    field: vec![0.0_f32; p],
                    posterior_std: vec![1.0_f32; p],
                    link_deltas_db: vec![0.0_f32; m],
                    hotspots: Vec::new(),
                    max_value: 0.0,
                    alert_threshold,
                    online_links: 0,
                    log_ts_ms: None,
                },
                diag,
            ));
        }

        // 1. Slice exact SPD submatrix A_OO (mo x mo) and observed vector y_O
        let mut a_oo = vec![0.0_f64; mo * mo];
        let mut y_o = vec![0.0_f64; mo];
        for (r, &li) in online.iter().enumerate() {
            y_o[r] = f64::from(observed_deltas[li].unwrap_or(0.0));
            for (c, &lj) in online.iter().enumerate() {
                a_oo[r * mo + c] = self.gram_a[li * m + lj];
            }
            // The Gram diagonal already holds `reg_alpha`; raise it to the measured variance.
            if let Some(std) = link_std_db {
                a_oo[r * mo + r] += f64::from(std[li] * std[li] - self.reg_alpha).max(0.0);
            }
        }

        // 2. Factor A_OO = L_OO * L_OO^T and solve A_OO * z = y_O
        let l_oo = cholesky_lower(&a_oo, mo)?;
        let z_vec = cholesky_solve(&l_oo, mo, &y_o);

        // 3. Evaluate exact masked posterior mean x_hat_O = (C W^T)_{:, O} * z_vec
        //    and exact inflated posterior std sqrt(1 - ||L_OO^{-1} (C W^T)_{j, O}^T||^2)
        let mut field = vec![0.0_f32; p];
        let mut post_std = vec![1.0_f32; p];
        let mut max_val = 0.0_f32;
        let mut b_row = vec![0.0_f64; mo];
        let mut u_buf = vec![0.0_f64; mo];
        let mut sol_buf = vec![0.0_f64; mo];
        // Noise mode: response of each pixel to one standard deviation of noise on each link.
        let mut noise_rows: Vec<f64> = if link_std_db.is_some() {
            Vec::with_capacity(p * mo)
        } else {
            Vec::new()
        };
        let mut pi_rows: Vec<f32> = if link_std_db.is_some() && !legacy_global_threshold {
            Vec::with_capacity(p * mo)
        } else {
            Vec::new()
        };

        for j in 0..p {
            let mut sum = 0.0_f64;
            let row_off = j * m;
            for (r, &li) in online.iter().enumerate() {
                let b_val = f64::from(self.cw_t[row_off + li]);
                b_row[r] = b_val;
                sum += b_val * z_vec[r];
            }
            let clamped = (sum as f32).max(0.0);
            field[j] = clamped;
            if clamped > max_val {
                max_val = clamped;
            }

            // Forward substitution L_OO * u = b_row -> ||u||^2 = b^T A_OO^{-1} b
            let mut explained = 0.0_f64;
            for r in 0..mo {
                let mut acc = b_row[r];
                for c in 0..r {
                    acc -= l_oo[r * mo + c] * u_buf[c];
                }
                let val = acc / l_oo[r * mo + r];
                u_buf[r] = val;
                explained += val * val;
            }
            post_std[j] = (1.0 - explained).clamp(0.02, 1.0).sqrt() as f32;

            if let Some(std) = link_std_db {
                // Reuse u_buf = L_OO^{-1} b_row for backward substitution L_OO^T * sol = u_buf.
                cholesky_solve_upper_into(&l_oo, mo, &u_buf, &mut sol_buf);
                for (&s, &li) in sol_buf.iter().zip(&online) {
                    noise_rows.push(s * f64::from(std[li]));
                    if !legacy_global_threshold {
                        pi_rows.push(s as f32);
                    }
                }
            }
        }

        let diag = if link_std_db.is_some() {
            let d = compute_cfar_from_noise_rows(self.nx, self.ny, mo, &noise_rows);
            alert_threshold = if legacy_global_threshold {
                d.legacy_worst_threshold
            } else {
                d.pixel_threshold_median
            };
            Some(d)
        } else {
            None
        };

        let hotspots = match (&diag, legacy_global_threshold) {
            (Some(d), false) => {
                let y_f32: Vec<f32> = y_o.iter().map(|&v| v as f32).collect();
                self.extract_hotspots_cfar_clean(
                    field.clone(),
                    &y_f32,
                    &online,
                    &pi_rows,
                    &post_std,
                    &d.pixel_thresholds,
                    Some(&noise_rows),
                )
            }
            _ => {
                let mut spots =
                    self.extract_hotspots_with_thresholds(&field, &post_std, None, alert_threshold);
                if link_std_db.is_some() {
                    for h in &mut spots {
                        h.uncertainty_radius_m = self.ring_from_noise(&field, &noise_rows, mo, h);
                    }
                }
                spots
            }
        };
        let link_deltas_db = observed_deltas.iter().map(|v| v.unwrap_or(0.0)).collect();

        Ok((
            RtiReconstruction {
                source,
                nx: self.nx,
                ny: self.ny,
                field,
                posterior_std: post_std,
                link_deltas_db,
                hotspots,
                max_value: max_val,
                alert_threshold,
                online_links: mo,
                log_ts_ms: None,
            },
            diag,
        ))
    }

    /// Nominal radius widened by noise, which moves a maximum by its gradient over the curvature.
    fn ring_from_noise(&self, field: &[f32], rows: &[f64], mo: usize, h: &RtiHotspot) -> f32 {
        let nearest = |axis: &[f32], v: f32| axis.iter().position(|&a| a == v).unwrap_or(1);
        let j = nearest(&self.ys, h.y_m) * self.nx + nearest(&self.xs, h.x_m);
        let axis_var = |step: usize, spacing: f32| {
            let d = f64::from(spacing);
            let (lo, hi) = (j - step, j + step);
            let curvature = f64::from(2.0 * field[j] - field[lo] - field[hi]).max(1e-6) / (d * d);
            let gradient_var: f64 = rows[lo * mo..(lo + 1) * mo]
                .iter()
                .zip(&rows[hi * mo..(hi + 1) * mo])
                .map(|(a, b)| ((b - a) / (2.0 * d)).powi(2))
                .sum();
            gradient_var / (curvature * curvature)
        };
        let dx = self.xs[1] - self.xs[0];
        let dy = self.ys[1] - self.ys[0];
        // sqrt(-2 ln 0.1) = 2.146 is the 90% radius of a round 2D Gaussian per unit sigma.
        let noise = 2.146 * (0.5 * (axis_var(1, dx) + axis_var(self.nx, dy))).sqrt();
        let limit = f64::from(0.5 * self.room.width_m.hypot(self.room.depth_m));
        noise.hypot(f64::from(h.uncertainty_radius_m)).min(limit) as f32
    }

    /// Per-pixel CFAR peak extraction with iterative GP-CLEAN sidelobe deconvolution.
    ///
    /// After accepting the strongest CFAR-significant peak at pixel `p`, subtracts the exact
    /// Gaussian-process prior template `a * (C W^T)_{p, O}` from the link residual and
    /// re-projects the field. Deterministic Tikhonov streak sidelobes along shadowed links vanish
    /// while genuine secondary people remain above their local CFAR thresholds.
    #[allow(clippy::too_many_arguments)]
    fn extract_hotspots_cfar_clean(
        &self,
        mut current_field: Vec<f32>,
        y_online: &[f32],
        online: &[usize],
        pi_rows: &[f32],
        post_std: &[f32],
        pixel_thresholds: &[f32],
        noise_rows: Option<&[f64]>,
    ) -> Vec<RtiHotspot> {
        let mo = online.len();
        let mut residual_y = y_online.to_vec();
        let mut hotspots: Vec<RtiHotspot> = Vec::new();

        for _ in 0..4 {
            let mut best: Option<(usize, usize, f32, f32)> = None;
            for iy in 1..(self.ny - 1) {
                for ix in 1..(self.nx - 1) {
                    let idx = iy * self.nx + ix;
                    let v = current_field[idx];
                    let thr = pixel_thresholds[idx];
                    if v < thr {
                        continue;
                    }
                    let mut is_local_max = true;
                    'nbr: for dy in -1i32..=1 {
                        for dx in -1i32..=1 {
                            if dx == 0 && dy == 0 {
                                continue;
                            }
                            let ny_i = (iy as i32 + dy) as usize;
                            let nx_i = (ix as i32 + dx) as usize;
                            if current_field[ny_i * self.nx + nx_i] > v {
                                is_local_max = false;
                                break 'nbr;
                            }
                        }
                    }
                    if !is_local_max {
                        continue;
                    }
                    let cx = self.xs[ix];
                    let cy = self.ys[iy];
                    if hotspots
                        .iter()
                        .any(|h| (h.x_m - cx).hypot(h.y_m - cy) < 0.95)
                    {
                        continue;
                    }
                    let rank = v / thr.max(1e-6);
                    let better = match best {
                        None => true,
                        Some((_, _, b_peak, b_rank)) => {
                            rank > b_rank || (rank == b_rank && v > b_peak)
                        }
                    };
                    if better {
                        best = Some((ix, iy, v, rank));
                    }
                }
            }

            let Some((ix, iy, peak, _)) = best else {
                break;
            };
            let idx = iy * self.nx + ix;
            let std_here = post_std[idx];
            let mut spot = RtiHotspot {
                x_m: self.xs[ix],
                y_m: self.ys[iy],
                peak_attenuation: peak,
                uncertainty_radius_m: (0.28 + 0.42 * std_here).clamp(0.28, 0.85),
                behind_wall: self.ys[iy] > self.room.partition_y_m,
            };
            if let Some(rows) = noise_rows {
                spot.uncertainty_radius_m = self.ring_from_noise(&current_field, rows, mo, &spot);
            }
            hotspots.push(spot);
            if hotspots.len() >= 4 || mo == 0 {
                break;
            }

            // Subtract compact torso-scale Fresnel link template (r <= 0.30 m) using the exact
            // forward weight matrix W, scaled by its reconstructed response at `idx`. Unlike the
            // wide spatial prior C*W^T, this only touches links physically crossing this person.
            let p = self.nx * self.ny;
            let px0 = self.xs[ix];
            let py0 = self.ys[iy];
            let mut h_local = vec![0.0_f64; mo];
            for ny_k in iy.saturating_sub(3)..=(iy + 3).min(self.ny - 1) {
                let dy = self.ys[ny_k] - py0;
                for nx_k in ix.saturating_sub(3)..=(ix + 3).min(self.nx - 1) {
                    let dx = self.xs[nx_k] - px0;
                    let r2 = dx * dx + dy * dy;
                    if r2 > 0.30 * 0.30 {
                        continue;
                    }
                    let g = f64::from((-0.5 * r2 / (0.16 * 0.16)).exp());
                    let k = ny_k * self.nx + nx_k;
                    for (r, &li) in online.iter().enumerate() {
                        let w = self.weights[li * p + k];
                        if w > 0.0 {
                            h_local[r] += g * f64::from(w);
                        }
                    }
                }
            }
            let pi_row = &pi_rows[idx * mo..(idx + 1) * mo];
            let mut denom = 0.0_f64;
            for (r, &h) in h_local.iter().enumerate() {
                denom += f64::from(pi_row[r]) * h;
            }
            if !denom.is_finite() || denom <= 1e-9 {
                break;
            }
            let amp = (f64::from(peak) / denom) as f32;
            for (r, &h) in h_local.iter().enumerate() {
                residual_y[r] -= amp * (h as f32);
            }
            current_field = project_field(pi_rows, mo, &residual_y);
        }

        hotspots
    }

    fn extract_hotspots(
        &self,
        field: &[f32],
        post_std: &[f32],
        alert_threshold: f32,
    ) -> Vec<RtiHotspot> {
        self.extract_hotspots_with_thresholds(field, post_std, None, alert_threshold)
    }

    fn extract_hotspots_with_thresholds(
        &self,
        field: &[f32],
        post_std: &[f32],
        pixel_thresholds: Option<&[f32]>,
        scalar_threshold: f32,
    ) -> Vec<RtiHotspot> {
        // Tuple: (ix, iy, attenuation_peak, ranking_score)
        let mut candidates: Vec<(usize, usize, f32, f32)> = Vec::new();
        for iy in 1..(self.ny - 1) {
            for ix in 1..(self.nx - 1) {
                let idx = iy * self.nx + ix;
                let v = field[idx];
                let thr = pixel_thresholds.map_or(scalar_threshold, |t| t[idx]);
                if v < thr {
                    continue;
                }
                let mut is_local_max = true;
                'nbr: for dy in -1i32..=1 {
                    for dx in -1i32..=1 {
                        if dx == 0 && dy == 0 {
                            continue;
                        }
                        let ny_i = (iy as i32 + dy) as usize;
                        let nx_i = (ix as i32 + dx) as usize;
                        if field[ny_i * self.nx + nx_i] > v {
                            is_local_max = false;
                            break 'nbr;
                        }
                    }
                }
                if is_local_max {
                    // Under per-pixel CFAR, rank peaks by excess ratio above their local threshold
                    // so genuine interior detections beat borderline noisy-corner peaks.
                    let rank = if pixel_thresholds.is_some() {
                        v / thr.max(1e-6)
                    } else {
                        v
                    };
                    candidates.push((ix, iy, v, rank));
                }
            }
        }
        candidates.sort_by(|a, b| b.3.total_cmp(&a.3).then_with(|| b.2.total_cmp(&a.2)));

        let mut hotspots: Vec<RtiHotspot> = Vec::new();
        for (ix, iy, peak, _) in candidates {
            let cx = self.xs[ix];
            let cy = self.ys[iy];
            if hotspots
                .iter()
                .any(|h| (h.x_m - cx).hypot(h.y_m - cy) < 0.95)
            {
                continue;
            }
            let std_here = post_std[iy * self.nx + ix];
            let unc_r = (0.28 + 0.42 * std_here).clamp(0.28, 0.85);
            hotspots.push(RtiHotspot {
                x_m: cx,
                y_m: cy,
                peak_attenuation: peak,
                uncertainty_radius_m: unc_r,
                behind_wall: cy > self.room.partition_y_m,
            });
            if hotspots.len() >= 4 {
                break;
            }
        }
        hotspots
    }
}

fn project_field(pi_rows: &[f32], mo: usize, deltas: &[f32]) -> Vec<f32> {
    pi_rows
        .chunks_exact(mo)
        .map(|row| {
            row.iter()
                .zip(deltas)
                .map(|(r, d)| r * d)
                .sum::<f32>()
                .max(0.0)
        })
        .collect()
}

impl RtiCfarDiagnostics {
    fn fallback(pixels: usize) -> Self {
        Self {
            z_threshold: MIN_CFAR_SIGMAS,
            lipschitz_l1: 0.0,
            lipschitz_l2: 0.0,
            target_null_fwer: TARGET_NULL_FWER,
            pixel_threshold_min: MIN_ALERT,
            pixel_threshold_median: MIN_ALERT,
            pixel_threshold_max: MIN_ALERT,
            legacy_worst_threshold: MIN_ALERT,
            pixel_thresholds: vec![MIN_ALERT; pixels],
        }
    }
}

/// Upper tail probability `P(Z > z)` of a standard normal random variable for `z >= 0`.
///
/// Uses Abramowitz & Stegun 7.1.26 for `erfc(z / sqrt(2))` (max absolute error `< 1.5e-7`).
fn normal_upper_tail(z: f64) -> f64 {
    if z <= 0.0 {
        return 0.5;
    }
    let x = z * core::f64::consts::FRAC_1_SQRT_2;
    let t = 1.0 / (1.0 + 0.327_591_1 * x);
    let poly = t
        * (0.254_829_592
            + t * (-0.284_496_736
                + t * (1.421_413_741 + t * (-1.453_152_027 + t * 1.061_405_429))));
    (0.5 * poly * (-x * x).exp()).clamp(0.0, 0.5)
}

/// Adler-Taylor / Worsley 2D expected Euler characteristic upper bound on `P(sup Z > t)`
/// for a unit-variance smooth Gaussian random field with Lipschitz-Killing curvatures `l1`, `l2`.
fn expected_euler_2d(t: f64, l1: f64, l2: f64) -> f64 {
    let tail = normal_upper_tail(t);
    let exp_term = (-0.5 * t * t).exp();
    let inv_two_pi = 1.0 / core::f64::consts::TAU;
    let inv_two_pi_3_2 = inv_two_pi / core::f64::consts::TAU.sqrt();
    tail + l1 * inv_two_pi * exp_term + l2 * inv_two_pi_3_2 * t * exp_term
}

/// Solve `expected_euler_2d(z, l1, l2) <= target_fwer` on `[MIN_CFAR_SIGMAS, NULL_SIGMAS]`.
fn solve_random_field_z_threshold(l1: f64, l2: f64, target_fwer: f64) -> f32 {
    let mut lo = f64::from(MIN_CFAR_SIGMAS);
    let mut hi = f64::from(NULL_SIGMAS);
    if expected_euler_2d(lo, l1, l2) <= target_fwer {
        return MIN_CFAR_SIGMAS;
    }
    if expected_euler_2d(hi, l1, l2) >= target_fwer {
        return NULL_SIGMAS;
    }
    for _ in 0..56 {
        let mid = 0.5 * (lo + hi);
        if expected_euler_2d(mid, l1, l2) > target_fwer {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    hi as f32
}

fn unit_chord_len(u_rows: &[f64], mo: usize, a: usize, b: usize) -> f64 {
    let ua = &u_rows[a * mo..(a + 1) * mo];
    let ub = &u_rows[b * mo..(b + 1) * mo];
    let mut sum_sq = 0.0_f64;
    for (&x, &y) in ua.iter().zip(ub) {
        let d = y - x;
        sum_sq += d * d;
    }
    sum_sq.sqrt()
}

fn unit_triangle_area(u_rows: &[f64], mo: usize, p: usize, q: usize, r: usize) -> f64 {
    let up = &u_rows[p * mo..(p + 1) * mo];
    let uq = &u_rows[q * mo..(q + 1) * mo];
    let ur = &u_rows[r * mo..(r + 1) * mo];
    let mut e1_sq = 0.0_f64;
    let mut e2_sq = 0.0_f64;
    let mut dot = 0.0_f64;
    for i in 0..mo {
        let e1 = uq[i] - up[i];
        let e2 = ur[i] - up[i];
        e1_sq += e1 * e1;
        e2_sq += e2 * e2;
        dot += e1 * e2;
    }
    0.5 * (e1_sq * e2_sq - dot * dot).max(0.0).sqrt()
}

/// Compute per-pixel CFAR thresholds and exact Lipschitz-Killing curvatures from `noise_rows`
/// (`(nx * ny) x mo`, where `noise_rows[j * mo + r] = Pi_{j,r} * std_r`).
fn compute_cfar_from_noise_rows(
    nx: usize,
    ny: usize,
    mo: usize,
    noise_rows: &[f64],
) -> RtiCfarDiagnostics {
    let p = nx * ny;
    if mo == 0 || noise_rows.len() != p * mo {
        return RtiCfarDiagnostics::fallback(p);
    }

    let mut null_std = vec![0.0_f64; p];
    let mut unit_rows = vec![0.0_f64; p * mo];
    let mut valid = vec![false; p];
    let mut worst_null_std = 0.0_f64;
    let mut any_valid_interior = false;

    for j in 0..p {
        let row = &noise_rows[j * mo..(j + 1) * mo];
        let var: f64 = row.iter().map(|&v| v * v).sum();
        let std = var.sqrt();
        null_std[j] = std;
        worst_null_std = worst_null_std.max(std);
        if std > 1e-12 {
            let inv = 1.0 / std;
            let dst = &mut unit_rows[j * mo..(j + 1) * mo];
            for (d, &v) in dst.iter_mut().zip(row) {
                *d = v * inv;
            }
            valid[j] = true;
            let ix = j % nx;
            let iy = j / nx;
            if ix >= 1 && ix + 1 < nx && iy >= 1 && iy + 1 < ny {
                any_valid_interior = true;
            }
        }
    }

    let legacy_worst_threshold = MIN_ALERT.max(NULL_SIGMAS * worst_null_std as f32);
    if !any_valid_interior || nx < 3 || ny < 3 {
        let mut fallback = RtiCfarDiagnostics::fallback(p);
        fallback.legacy_worst_threshold = legacy_worst_threshold;
        return fallback;
    }

    // 2D area Lipschitz-Killing curvature L2 on the interior detection lattice [1..nx-1) x [1..ny-1).
    let mut l2 = 0.0_f64;
    for iy in 1..(ny - 2) {
        for ix in 1..(nx - 2) {
            let a = iy * nx + ix;
            let b = a + 1;
            let c = a + nx;
            let d = c + 1;
            if valid[a] && valid[b] && valid[c] {
                l2 += unit_triangle_area(&unit_rows, mo, a, b, c);
            }
            if valid[d] && valid[c] && valid[b] {
                l2 += unit_triangle_area(&unit_rows, mo, d, c, b);
            }
        }
    }

    // 1D boundary Lipschitz-Killing curvature L1 = half the perimeter of the interior lattice.
    let mut perim = 0.0_f64;
    let top_y = 1;
    let bot_y = ny - 2;
    let left_x = 1;
    let right_x = nx - 2;
    for ix in left_x..right_x {
        let a = top_y * nx + ix;
        let b = a + 1;
        if valid[a] && valid[b] {
            perim += unit_chord_len(&unit_rows, mo, a, b);
        }
        let c = bot_y * nx + ix;
        let d = c + 1;
        if valid[c] && valid[d] {
            perim += unit_chord_len(&unit_rows, mo, c, d);
        }
    }
    for iy in top_y..bot_y {
        let a = iy * nx + left_x;
        let b = a + nx;
        if valid[a] && valid[b] {
            perim += unit_chord_len(&unit_rows, mo, a, b);
        }
        let c = iy * nx + right_x;
        let d = c + nx;
        if valid[c] && valid[d] {
            perim += unit_chord_len(&unit_rows, mo, c, d);
        }
    }
    let l1 = 0.5 * perim;
    let z_threshold = solve_random_field_z_threshold(l1, l2, TARGET_NULL_FWER);

    let pixel_thresholds: Vec<f32> = null_std
        .iter()
        .map(|&s| MIN_ALERT.max(z_threshold * s as f32))
        .collect();

    let mut interior: Vec<f32> = Vec::with_capacity((nx - 2) * (ny - 2));
    for iy in 1..(ny - 1) {
        for ix in 1..(nx - 1) {
            interior.push(pixel_thresholds[iy * nx + ix]);
        }
    }
    interior.sort_by(f32::total_cmp);
    let pixel_threshold_min = interior.first().copied().unwrap_or(MIN_ALERT);
    let pixel_threshold_median = interior
        .get(interior.len() / 2)
        .copied()
        .unwrap_or(MIN_ALERT);
    let pixel_threshold_max = interior.last().copied().unwrap_or(MIN_ALERT);

    RtiCfarDiagnostics {
        z_threshold,
        lipschitz_l1: l1,
        lipschitz_l2: l2,
        target_null_fwer: TARGET_NULL_FWER,
        pixel_threshold_min,
        pixel_threshold_median,
        pixel_threshold_max,
        legacy_worst_threshold,
        pixel_thresholds,
    }
}

/// Canonical animated synthetic through-wall RTI scenario (`t_sec` advances target paths).
#[must_use]
pub fn canonical_rti_scatterers(t_sec: f32) -> Vec<SyntheticScatterer> {
    // Target A: walking in the back room strictly BEHIND the interior drywall partition (Y > 0.15 m)
    let ax = -1.10 + 1.05 * (t_sec * 0.42).sin();
    let ay = 1.32 + 0.42 * (t_sec * 0.27).cos();

    // Target B: secondary mover in the front-right quadrant (Y < 0.15 m)
    let bx = 1.45 - 0.65 * (t_sec * 0.35 + 0.8).sin();
    let by = -1.15 + 0.48 * (t_sec * 0.48).cos();

    vec![
        SyntheticScatterer {
            x_m: ax,
            y_m: ay,
            radius_m: 0.38,
            attenuation_db_per_m: 3.1,
            behind_wall: true,
        },
        SyntheticScatterer {
            x_m: bx,
            y_m: by,
            radius_m: 0.36,
            attenuation_db_per_m: 2.5,
            behind_wall: false,
        },
    ]
}

/// Place 12 ESP32-class transceivers evenly around the room perimeter at `sensor_z_m`.
fn default_perimeter_nodes(room: RtiRoomGeometry) -> Vec<RtiNode> {
    let hx = room.width_m * 0.5;
    let hy = room.depth_m * 0.5;
    let z = room.sensor_z_m;
    let coords = [
        // Front wall (Y = -hy)
        (-2.25, -hy),
        (-0.75, -hy),
        (0.75, -hy),
        (2.25, -hy),
        // Right wall (X = +hx)
        (hx, -0.85),
        (hx, 0.85),
        // Back wall (Y = +hy)
        (2.25, hy),
        (0.75, hy),
        (-0.75, hy),
        (-2.25, hy),
        // Left wall (X = -hx)
        (-hx, 0.85),
        (-hx, -0.85),
    ];
    coords
        .iter()
        .enumerate()
        .map(|(id, &(x_m, y_m))| RtiNode {
            id,
            x_m,
            y_m,
            z_m: z,
        })
        .collect()
}

fn segment_crosses_partition(
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    wall_y: f32,
    wall_x_span: (f32, f32),
) -> bool {
    let dy0 = y0 - wall_y;
    let dy1 = y1 - wall_y;
    if (dy0 > 0.0 && dy1 > 0.0) || (dy0 < 0.0 && dy1 < 0.0) || (dy1 - dy0).abs() < 1e-6 {
        return false;
    }
    let t = (-dy0) / (dy1 - dy0);
    if !(0.0..=1.0).contains(&t) {
        return false;
    }
    let x_hit = x0 + t * (x1 - x0);
    x_hit >= wall_x_span.0 && x_hit <= wall_x_span.1
}

/// Pure-Rust Cholesky factorization `A = L * L^T` for symmetric positive-definite `n x n` matrix.
fn cholesky_lower(a: &[f64], n: usize) -> Result<Vec<f64>, CoreError> {
    let mut l = vec![0.0_f64; n * n];
    for i in 0..n {
        for j in 0..=i {
            let mut sum = a[i * n + j];
            for k in 0..j {
                sum -= l[i * n + k] * l[j * n + k];
            }
            if i == j {
                if sum <= 1e-12 || !sum.is_finite() {
                    return Err(CoreError::Render(
                        "RTI Gram matrix is not positive definite".to_owned(),
                    ));
                }
                l[i * n + j] = sum.sqrt();
            } else {
                l[i * n + j] = sum / l[j * n + j];
            }
        }
    }
    Ok(l)
}

/// Solve `(L * L^T) * x = b` via forward + backward substitution.
fn cholesky_solve(l: &[f64], n: usize, b: &[f64]) -> Vec<f64> {
    let mut y = vec![0.0_f64; n];
    for i in 0..n {
        let mut sum = b[i];
        for k in 0..i {
            sum -= l[i * n + k] * y[k];
        }
        y[i] = sum / l[i * n + i];
    }
    let mut x = vec![0.0_f64; n];
    cholesky_solve_upper_into(l, n, &y, &mut x);
    x
}

/// Solve `L^T * x = y` in place given lower Cholesky factor `L`.
fn cholesky_solve_upper_into(l: &[f64], n: usize, y: &[f64], x: &mut [f64]) {
    for i in (0..n).rev() {
        let mut sum = y[i];
        for k in (i + 1)..n {
            sum -= l[k * n + i] * x[k];
        }
        x[i] = sum / l[i * n + i];
    }
}

/// Offline synthetic A/B comparison of per-pixel CFAR vs legacy room-wide flat thresholding
/// for single-reading RTI detection and empty-room false-hotspot control (#8).
#[derive(Debug, Clone, PartialEq)]
pub struct SingleReadingCfarReport {
    /// Provenance of the benchmark fixtures (always [`SourceKind::Synthetic`]).
    pub source: SourceKind,
    /// Solved Adler-Taylor z-score threshold for the 16-link UWB-style square room.
    pub uwb_z_threshold: f32,
    /// Solved Adler-Taylor z-score threshold for the 12-node 66-link through-wall room.
    pub mesh12_z_threshold: f32,
    /// Legacy global-worst threshold (dB) on the heterogeneous 16-link fixture.
    pub uwb_legacy_threshold: f32,
    /// Median per-pixel CFAR threshold (dB) on the heterogeneous 16-link fixture.
    pub uwb_cfar_median_threshold: f32,
    /// Single-reading detection recall under legacy global-worst threshold (16-link fixture).
    pub uwb_legacy_recall: f64,
    /// Single-reading detection recall under per-pixel CFAR (16-link fixture).
    pub uwb_cfar_recall: f64,
    /// Single-reading detection recall under legacy global-worst threshold (12-node fixture).
    pub mesh12_legacy_recall: f64,
    /// Single-reading detection recall under per-pixel CFAR (12-node fixture).
    pub mesh12_cfar_recall: f64,
    /// Empty-room images with any false hotspot out of `empty_trials_per_regime` (ideal Gaussian).
    pub empty_gaussian_alarms: usize,
    /// Empty-room images with any false hotspot (4x heterogeneous link noise).
    pub empty_hetero_alarms: usize,
    /// Empty-room images with any false hotspot (whole-dB quantized ESP32-like RSS).
    pub empty_quantized_alarms: usize,
    /// Empty-room images with any false hotspot (heavy-tailed Student-t nu=12 + finite N=100 cal).
    pub empty_heavy_tail_alarms: usize,
    /// Number of empty-room images evaluated per stress regime.
    pub empty_trials_per_regime: usize,
}

impl SingleReadingCfarReport {
    /// True when every empty-room stress regime stays at or below 1 in 100 images (`<= 1%`).
    #[must_use]
    pub fn empty_room_gate_passed(&self) -> bool {
        let cap = self.empty_trials_per_regime / 100;
        self.empty_gaussian_alarms <= cap
            && self.empty_hetero_alarms <= cap
            && self.empty_quantized_alarms <= cap
            && self.empty_heavy_tail_alarms <= cap
    }
}

/// Deterministic PRNG for synthetic single-reading CFAR verification (SplitMix64 + Box-Muller).
struct CfarRng(u64);

impl CfarRng {
    fn next_u01(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        ((z >> 11) as f64 + 0.5) / ((1u64 << 53) as f64)
    }

    fn next_normal(&mut self) -> f64 {
        let u1 = self.next_u01().clamp(1e-12, 1.0);
        let u2 = self.next_u01();
        (-2.0 * u1.ln()).sqrt() * (core::f64::consts::TAU * u2).cos()
    }

    /// Unit-variance Student-t variate with `df = 12` degrees of freedom (`Var = 1.0`).
    fn next_unit_student_t12(&mut self) -> f64 {
        let z = self.next_normal();
        let mut chi2 = 0.0_f64;
        for _ in 0..12 {
            let g = self.next_normal();
            chi2 += g * g;
        }
        // Raw t_12 has variance df / (df - 2) = 12 / 10 = 1.2; scale by sqrt(10 / 12) for unit var.
        let scale = (10.0_f64 / 12.0_f64).sqrt();
        z / (chi2 / 12.0).sqrt() * scale
    }
}

/// Evaluate single-reading per-pixel CFAR detection against the legacy room-wide flat threshold
/// across synthetic 16-link UWB-style and 12-node through-wall fixtures plus four empty-room
/// stress regimes (`SourceKind::Synthetic`; does not claim unseen real-room calibration).
pub fn verify_single_reading_cfar_suite() -> Result<SingleReadingCfarReport, CoreError> {
    // 1. 16-link UWB-style 3m x 3m geometry (4 TX on y=-1.5m, 4 RX on y=+1.5m) with realistic
    //    heterogeneous link RSS noise (0.55..2.15 dB across links).
    let uwb_room = RtiRoomGeometry {
        width_m: 3.0,
        depth_m: 3.0,
        partition_y_m: 3.0,
        partition_loss_db: 0.0,
        ..RtiRoomGeometry::default()
    };
    let uwb_nodes: Vec<RtiNode> = (0..8)
        .map(|id| RtiNode {
            id,
            x_m: (id % 4) as f32 - 1.5,
            y_m: if id < 4 { -1.5 } else { 1.5 },
            z_m: uwb_room.sensor_z_m,
        })
        .collect();
    let uwb_solver = RtiSolver::build(uwb_room, uwb_nodes, 30, 30, 0.14, 0.85, 0.22)?;
    let uwb_std: Vec<f32> = uwb_solver
        .links
        .iter()
        .enumerate()
        .map(|(i, l)| {
            // Same-side links are inactive (high noise, like UWB TX-RX only); cross links vary 1.1..3.5 dB.
            let same_side = (l.a < 4 && l.b < 4) || (l.a >= 4 && l.b >= 4);
            if same_side {
                1e3
            } else {
                1.1 + 0.15 * ((i * 7) % 17) as f32
            }
        })
        .collect();
    let (uwb_op, uwb_diag) = uwb_solver.build_noise_operator_and_diag(&uwb_std)?;
    let uwb_legacy_op = NoiseOperator {
        rows: uwb_op.rows.clone(),
        pixel_thresholds: vec![uwb_diag.legacy_worst_threshold; uwb_solver.nx * uwb_solver.ny],
        alert_threshold: uwb_diag.legacy_worst_threshold,
        use_gp_clean: false,
    };

    // Single-reading 1-, 2-, and 3-person scenes using the published person_loss model
    // (6 scenes x 25 realizations = 150 single readings, 275 total person instances).
    let uwb_scenes: [&[(f32, f32)]; 6] = [
        &[(-0.7, -0.5)],
        &[(0.0, 0.0)],
        &[(0.7, 0.5)],
        &[(-0.8, -0.5), (0.8, 0.5)],
        &[(-0.6, 0.6), (0.7, -0.6)],
        &[(-0.9, -0.6), (0.0, 0.1), (0.9, 0.6)],
    ];
    let mut rng = CfarRng(0xCF48_0001);
    let (mut uwb_cfar_hits, mut uwb_legacy_hits, mut uwb_total) = (0usize, 0usize, 0usize);
    for targets in uwb_scenes {
        let link_models: Vec<(f32, f32)> = uwb_solver
            .links
            .iter()
            .zip(&uwb_std)
            .map(|(l, &s)| {
                if s > 500.0 {
                    (0.0, 0.0)
                } else {
                    let a = &uwb_solver.nodes[l.a];
                    let b = &uwb_solver.nodes[l.b];
                    let mut loss = 0.0_f32;
                    let mut spread_sq = 0.0_f32;
                    for &p in targets {
                        let (dl, ds) = crate::layout::person_loss(a, b, p);
                        loss += dl;
                        spread_sq += ds * ds;
                    }
                    (loss, spread_sq.sqrt())
                }
            })
            .collect();
        for _ in 0..25 {
            let noisy: Vec<f32> = link_models
                .iter()
                .zip(&uwb_std)
                .map(|(&(loss, spread), &s)| {
                    if s > 500.0 {
                        0.0
                    } else {
                        loss + spread * rng.next_normal() as f32 + s * rng.next_normal() as f32
                    }
                })
                .collect();
            let count_hits = |spots: &[RtiHotspot]| -> usize {
                let used = &spots[..spots.len().min(targets.len())];
                targets
                    .iter()
                    .filter(|&&(tx, ty)| {
                        used.iter().any(|h| (h.x_m - tx).hypot(h.y_m - ty) <= 0.90)
                    })
                    .count()
            };
            uwb_cfar_hits += count_hits(&uwb_solver.hotspots_with(&uwb_op, &noisy));
            uwb_legacy_hits += count_hits(&uwb_solver.hotspots_with(&uwb_legacy_op, &noisy));
            uwb_total += targets.len();
        }
    }

    // 2. 12-node 66-link through-wall room with heterogeneous wall/corner noise (1.4..4.2 dB).
    let mesh12 = RtiSolver::build_default(RtiRoomGeometry::default())?;
    let mesh12_std: Vec<f32> = mesh12
        .links
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let base = if l.crosses_wall { 2.0 } else { 1.4 };
            if i % 6 == 0 { base + 2.2 } else { base }
        })
        .collect();
    let (mesh12_op, mesh12_diag) = mesh12.build_noise_operator_and_diag(&mesh12_std)?;
    let mesh12_legacy_op = NoiseOperator {
        rows: mesh12_op.rows.clone(),
        pixel_thresholds: vec![mesh12_diag.legacy_worst_threshold; mesh12.nx * mesh12.ny],
        alert_threshold: mesh12_diag.legacy_worst_threshold,
        use_gp_clean: false,
    };

    let mesh12_positions = [
        (-1.4, -1.0),
        (0.0, -1.1),
        (1.3, -0.9),
        (-1.1, 1.2),
        (0.8, 1.3),
    ];
    let (mut m12_cfar_hits, mut m12_legacy_hits, mut m12_total) = (0usize, 0usize, 0usize);
    for &(tx, ty) in &mesh12_positions {
        let link_models: Vec<(f32, f32)> = mesh12
            .links
            .iter()
            .map(|l| crate::layout::person_loss(&mesh12.nodes[l.a], &mesh12.nodes[l.b], (tx, ty)))
            .collect();
        for _ in 0..24 {
            let noisy: Vec<f32> = link_models
                .iter()
                .zip(&mesh12_std)
                .map(|(&(loss, spread), &s)| {
                    loss + spread * rng.next_normal() as f32 + s * rng.next_normal() as f32
                })
                .collect();
            let hit =
                |spots: &[RtiHotspot]| spots.iter().any(|h| (h.x_m - tx).hypot(h.y_m - ty) <= 0.90);
            m12_cfar_hits += usize::from(hit(&mesh12.hotspots_with(&mesh12_op, &noisy)));
            m12_legacy_hits += usize::from(hit(&mesh12.hotspots_with(&mesh12_legacy_op, &noisy)));
            m12_total += 1;
        }
    }

    // 3. Four empty-room false-hotspot stress regimes (300 images each = 1,200 empty images).
    let trials = 300usize;
    let uniform_std = vec![1.0_f32; mesh12.links.len()];
    let uniform_op = mesh12.noise_operator(&uniform_std)?;

    let mut empty_gaussian_alarms = 0usize;
    for _ in 0..trials {
        let y: Vec<f32> = uniform_std
            .iter()
            .map(|&s| s * rng.next_normal() as f32)
            .collect();
        if !mesh12.hotspots_with(&uniform_op, &y).is_empty() {
            empty_gaussian_alarms += 1;
        }
    }

    let mut empty_hetero_alarms = 0usize;
    for _ in 0..trials {
        let y: Vec<f32> = mesh12_std
            .iter()
            .map(|&s| s * rng.next_normal() as f32)
            .collect();
        if !mesh12.hotspots_with(&mesh12_op, &y).is_empty() {
            empty_hetero_alarms += 1;
        }
    }

    // Whole-dB quantized ESP32-like readings (baseline calibrated from 100 empty frames).
    let mut empty_quantized_alarms = 0usize;
    {
        let n_cal = 100usize;
        let m = mesh12.links.len();
        let mut cal_frames: Vec<Vec<f32>> = Vec::with_capacity(n_cal);
        for _ in 0..n_cal {
            cal_frames.push(
                (0..m)
                    .map(|_| (-62.0 + 1.1 * rng.next_normal() as f32).round())
                    .collect(),
            );
        }
        let mut means = vec![0.0_f32; m];
        let mut est_std = vec![0.0_f32; m];
        for l in 0..m {
            let mean = cal_frames.iter().map(|f| f[l]).sum::<f32>() / n_cal as f32;
            means[l] = mean;
            let ss: f32 = cal_frames.iter().map(|f| (f[l] - mean).powi(2)).sum();
            est_std[l] = (ss / (n_cal - 1) as f32).sqrt().max(0.5);
        }
        let quant_op = mesh12.noise_operator(&est_std)?;
        for _ in 0..trials {
            let y: Vec<f32> = (0..m)
                .map(|l| means[l] - (-62.0 + 1.1 * rng.next_normal() as f32).round())
                .collect();
            if !mesh12.hotspots_with(&quant_op, &y).is_empty() {
                empty_quantized_alarms += 1;
            }
        }
    }

    // Heavy-tailed Student-t (df = 12) + finite-sample N=100 calibration on 16-link UWB geometry.
    let mut empty_heavy_tail_alarms = 0usize;
    {
        let n_cal = 100usize;
        let m = uwb_solver.links.len();
        let mut cal_frames: Vec<Vec<f32>> = Vec::with_capacity(n_cal);
        for _ in 0..n_cal {
            cal_frames.push(
                uwb_std
                    .iter()
                    .map(|&s| {
                        if s > 500.0 {
                            0.0
                        } else {
                            s * rng.next_unit_student_t12() as f32
                        }
                    })
                    .collect(),
            );
        }
        let mut means = vec![0.0_f32; m];
        let mut est_std = vec![1e3_f32; m];
        for l in 0..m {
            if uwb_std[l] > 500.0 {
                continue;
            }
            let mean = cal_frames.iter().map(|f| f[l]).sum::<f32>() / n_cal as f32;
            means[l] = mean;
            let ss: f32 = cal_frames.iter().map(|f| (f[l] - mean).powi(2)).sum();
            est_std[l] = (ss / (n_cal - 1) as f32).sqrt().max(0.25);
        }
        let ht_op = uwb_solver.noise_operator(&est_std)?;
        for _ in 0..trials {
            let y: Vec<f32> = (0..m)
                .map(|l| {
                    if uwb_std[l] > 500.0 {
                        0.0
                    } else {
                        uwb_std[l] * rng.next_unit_student_t12() as f32 - means[l]
                    }
                })
                .collect();
            if !uwb_solver.hotspots_with(&ht_op, &y).is_empty() {
                empty_heavy_tail_alarms += 1;
            }
        }
    }

    Ok(SingleReadingCfarReport {
        source: SourceKind::Synthetic,
        uwb_z_threshold: uwb_diag.z_threshold,
        mesh12_z_threshold: mesh12_diag.z_threshold,
        uwb_legacy_threshold: uwb_diag.legacy_worst_threshold,
        uwb_cfar_median_threshold: uwb_diag.pixel_threshold_median,
        uwb_legacy_recall: uwb_legacy_hits as f64 / uwb_total as f64,
        uwb_cfar_recall: uwb_cfar_hits as f64 / uwb_total as f64,
        mesh12_legacy_recall: m12_legacy_hits as f64 / m12_total as f64,
        mesh12_cfar_recall: m12_cfar_hits as f64 / m12_total as f64,
        empty_gaussian_alarms,
        empty_hetero_alarms,
        empty_quantized_alarms,
        empty_heavy_tail_alarms,
        empty_trials_per_regime: trials,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::{
        MIN_ALERT, MIN_CFAR_SIGMAS, NULL_SIGMAS, RtiRoomGeometry, RtiSolver, SyntheticScatterer,
        TARGET_NULL_FWER, canonical_rti_scatterers, normal_upper_tail,
        verify_single_reading_cfar_suite,
    };
    use crate::provenance::SourceKind;

    #[test]
    fn normal_upper_tail_matches_tabulated_values() {
        let cases = [
            (0.0, 0.5),
            (1.0, 0.158_655_25),
            (2.0, 0.022_750_13),
            (3.0, 0.001_349_90),
            (4.0, 0.000_031_67),
            (5.0, 0.000_000_29),
        ];
        for (z, expected) in cases {
            let got = normal_upper_tail(z);
            assert!(
                (got - expected).abs() < 1e-6,
                "normal_upper_tail({z}) = {got}, expected {expected}"
            );
        }
    }

    #[test]
    fn precomputed_noise_operator_agrees_with_the_full_solution() {
        let solver = RtiSolver::build_default(RtiRoomGeometry::default()).unwrap();
        let std: Vec<f32> = (0..66).map(|i| 0.1 + 0.01 * i as f32).collect();
        let op = solver.noise_operator(&std).unwrap();
        let diag = solver.cfar_diagnostics(&std).unwrap();
        assert!((diag.pixel_threshold_median - op.alert_threshold).abs() < 1e-5);
        for (i, t) in [0.0, 1.0, 2.5].into_iter().enumerate() {
            // Strong targets, so that hotspots survive the noisier links.
            let mut targets = canonical_rti_scatterers(t);
            targets
                .iter_mut()
                .for_each(|s| s.attenuation_db_per_m *= 4.0);
            let y = solver.simulate_link_deltas(&targets, 0.3, i as u64);
            let observed: Vec<_> = y.iter().copied().map(Some).collect();
            let (full, full_diag) = solver
                .reconstruct_with_noise_diagnostics(SourceKind::Synthetic, &observed, &std)
                .unwrap();
            assert!((full.alert_threshold - op.alert_threshold).abs() < 1e-4);
            assert!((full_diag.z_threshold - diag.z_threshold).abs() < 1e-4);
            let first = full.hotspots.first().map(|h| (h.x_m, h.y_m));
            assert!(first.is_some());
            assert_eq!(solver.strongest_hotspot(&op, &y), first);
            let op_spots: Vec<_> = solver
                .hotspots_with(&op, &y)
                .into_iter()
                .map(|h| (h.x_m, h.y_m))
                .collect();
            let full_spots: Vec<_> = full.hotspots.iter().map(|h| (h.x_m, h.y_m)).collect();
            assert_eq!(op_spots, full_spots);
        }
    }

    #[test]
    fn cfar_random_field_threshold_is_resolution_invariant_and_validates_inputs() {
        let room = RtiRoomGeometry::default();
        let coarse = RtiSolver::build_default(room).unwrap();
        let fine = RtiSolver::build(room, coarse.nodes.clone(), 54, 45, 0.14, 0.85, 0.22).unwrap();
        let std = vec![1.0_f32; coarse.links.len()];
        let d_coarse = coarse.cfar_diagnostics(&std).unwrap();
        let d_fine = fine.cfar_diagnostics(&std).unwrap();

        assert!((MIN_CFAR_SIGMAS..=NULL_SIGMAS).contains(&d_coarse.z_threshold));
        assert!((MIN_CFAR_SIGMAS..=NULL_SIGMAS).contains(&d_fine.z_threshold));
        assert!(d_coarse.lipschitz_l2 > 1.0 && d_coarse.lipschitz_l1 > 1.0);
        assert!(
            (d_coarse.z_threshold - d_fine.z_threshold).abs() < 0.12,
            "z_threshold drifted across 1.5x grid refinement: {} vs {}",
            d_coarse.z_threshold,
            d_fine.z_threshold
        );
        assert!(
            d_coarse.pixel_threshold_median < d_coarse.legacy_worst_threshold,
            "CFAR median threshold ({}) should beat legacy worst ({})",
            d_coarse.pixel_threshold_median,
            d_coarse.legacy_worst_threshold
        );
        assert_eq!(d_coarse.target_null_fwer, TARGET_NULL_FWER);

        // Zero link noise cleanly falls back to MIN_ALERT without NaN or panic.
        let zeros = vec![0.0_f32; coarse.links.len()];
        let d_zero = coarse.cfar_diagnostics(&zeros).unwrap();
        assert!((d_zero.pixel_threshold_median - MIN_ALERT).abs() < 1e-6);
        assert!(
            d_zero
                .pixel_thresholds
                .iter()
                .all(|&t| (t - MIN_ALERT).abs() < 1e-6)
        );

        // Negative, NaN, and wrong-length noise arrays must be refused fail-closed.
        let mut neg = std.clone();
        neg[0] = -0.1;
        assert!(coarse.cfar_diagnostics(&neg).is_err());
        let mut nan = std.clone();
        nan[1] = f32::NAN;
        assert!(coarse.cfar_diagnostics(&nan).is_err());
        assert!(coarse.cfar_diagnostics(&std[..10]).is_err());
    }

    #[test]
    fn per_pixel_cfar_preserves_quiet_zone_detection_when_far_links_are_noisy_or_dropped() {
        let solver = RtiSolver::build_default(RtiRoomGeometry::default()).unwrap();
        // Make links on the right half (x > 0) noisy while links on the left half stay quiet.
        let std: Vec<f32> = solver
            .links
            .iter()
            .map(|l| {
                let mid_x = 0.5 * (solver.nodes[l.a].x_m + solver.nodes[l.b].x_m);
                if mid_x > 0.25 { 2.6 } else { 0.45 }
            })
            .collect();
        let target = SyntheticScatterer {
            x_m: -1.4,
            y_m: -0.9,
            radius_m: 0.34,
            attenuation_db_per_m: 4.5,
            behind_wall: false,
        };
        let deltas = solver.simulate_link_deltas(&[target], 0.0, 0);
        // Drop 20% of links to verify masked CFAR under dropout.
        let observed: Vec<Option<f32>> = deltas
            .iter()
            .enumerate()
            .map(|(i, &v)| if i % 5 == 0 { None } else { Some(v) })
            .collect();

        let (cfar, diag) = solver
            .reconstruct_with_noise_diagnostics(SourceKind::Synthetic, &observed, &std)
            .unwrap();
        let legacy = solver
            .reconstruct_with_legacy_global_noise(SourceKind::Synthetic, &observed, &std)
            .unwrap();

        assert!(
            diag.pixel_threshold_min < diag.legacy_worst_threshold * 0.65,
            "expected quiet-zone CFAR threshold ({}) far below noisy-side legacy worst ({})",
            diag.pixel_threshold_min,
            diag.legacy_worst_threshold
        );
        assert!(
            cfar.hotspots
                .iter()
                .any(|h| (h.x_m - target.x_m).hypot(h.y_m - target.y_m) < 0.65),
            "per-pixel CFAR missed quiet-zone target: {:?}",
            cfar.hotspots
        );
        assert!(
            cfar.hotspots.len() >= legacy.hotspots.len(),
            "CFAR should recover at least as many true targets as legacy global threshold"
        );
    }

    #[test]
    fn single_reading_cfar_suite_improves_recall_and_keeps_empty_false_hotspots_under_one_percent()
    {
        let rep = verify_single_reading_cfar_suite().unwrap();
        assert_eq!(rep.source, SourceKind::Synthetic);
        assert!(
            rep.uwb_cfar_median_threshold < rep.uwb_legacy_threshold * 0.75,
            "expected >=25% median threshold reduction on 16-link UWB fixture: legacy={:.3} cfar={:.3}",
            rep.uwb_legacy_threshold,
            rep.uwb_cfar_median_threshold
        );
        assert!(
            rep.uwb_cfar_recall > rep.uwb_legacy_recall + 0.015,
            "expected single-reading recall gain on heterogeneous 16-link UWB fixture: legacy={:.1}% cfar={:.1}%",
            rep.uwb_legacy_recall * 100.0,
            rep.uwb_cfar_recall * 100.0
        );
        assert!(
            rep.mesh12_cfar_recall > rep.mesh12_legacy_recall + 0.04,
            "expected >4 pt single-reading recall gain on heterogeneous 12-node fixture: legacy={:.1}% cfar={:.1}%",
            rep.mesh12_legacy_recall * 100.0,
            rep.mesh12_cfar_recall * 100.0
        );
        assert!(
            rep.empty_room_gate_passed(),
            "empty-room false hotspots exceeded 1% cap (trials={}): gauss={}, hetero={}, quant={}, heavy_tail={}",
            rep.empty_trials_per_regime,
            rep.empty_gaussian_alarms,
            rep.empty_hetero_alarms,
            rep.empty_quantized_alarms,
            rep.empty_heavy_tail_alarms
        );
    }

    #[test]
    fn rti_recovers_through_wall_dual_targets_and_rejects_null_room() {
        let solver = RtiSolver::build_default(RtiRoomGeometry::default()).unwrap();
        assert_eq!(solver.nodes.len(), 12);
        assert_eq!(solver.links.len(), 66);
        assert!(solver.links.iter().any(|l| l.crosses_wall));

        // 1. Through-wall dual-target scenario at t = 0.0 s
        let targets = canonical_rti_scatterers(0.0);
        let deltas = solver.simulate_link_deltas(&targets, 0.18, 0x5EEF_1010);
        let recon = solver.reconstruct(SourceKind::Synthetic, &deltas).unwrap();

        assert!(
            recon.hotspots.len() >= 2,
            "expected both targets reconstructed, got {:?}",
            recon.hotspots
        );
        for target in &targets {
            let best_err = recon
                .hotspots
                .iter()
                .map(|h| (h.x_m - target.x_m).hypot(h.y_m - target.y_m))
                .fold(f32::INFINITY, f32::min);
            assert!(
                best_err < 0.45,
                "RTI localization error {best_err:.3} m exceeded 0.45 m for target ({:.2}, {:.2})",
                target.x_m,
                target.y_m
            );
        }
        assert!(
            recon.hotspots.iter().any(|h| h.behind_wall),
            "expected reconstructed hotspot behind drywall partition"
        );

        // 2. Null room (zero scatterers, pure link noise) must emit zero false hotspots
        let null_deltas = solver.simulate_link_deltas(&[], 0.18, 0x5EEF_0000);
        let null_recon = solver
            .reconstruct(SourceKind::Synthetic, &null_deltas)
            .unwrap();
        assert!(
            null_recon.hotspots.is_empty(),
            "expected zero false hotspots in null room, got {:?}",
            null_recon.hotspots
        );
    }
}
