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
/// How far above noise-only fluctuation a hotspot must stand when link noise is known.
pub const NULL_SIGMAS: f32 = 5.0;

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

/// Linear map from readings to image for one noise level, and its detection threshold.
pub(crate) struct NoiseOperator {
    rows: Vec<f32>,
    alert_threshold: f32,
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
        self.solve(source, observed_deltas, None)
    }

    /// Masked reconstruction that knows how noisy each link is.
    ///
    /// Noisy links get less weight, a hotspot must exceed [`NULL_SIGMAS`] standard deviations of
    /// what noise alone produces, and each ring follows from noise and peak curvature.
    pub fn reconstruct_with_noise(
        &self,
        source: SourceKind,
        observed_deltas: &[Option<f32>],
        link_std_db: &[f32],
    ) -> Result<RtiReconstruction, CoreError> {
        if link_std_db.len() != self.links.len()
            || link_std_db.iter().any(|s| !s.is_finite() || *s < 0.0)
        {
            return Err(CoreError::Render(
                "RTI link noise needs one non-negative value per link".to_owned(),
            ));
        }
        self.solve(source, observed_deltas, Some(link_std_db))
    }

    /// Precompute what [`Self::reconstruct_with_noise`] derives from the noise alone, for many
    /// readings with all links online.
    pub(crate) fn noise_operator(&self, link_std_db: &[f32]) -> Result<NoiseOperator, CoreError> {
        let m = self.links.len();
        let mut gram = self.gram_a.clone();
        for (i, std) in link_std_db.iter().enumerate() {
            gram[i * m + i] += f64::from(std * std - self.reg_alpha).max(0.0);
        }
        let chol = cholesky_lower(&gram, m)?;
        let mut rows = Vec::with_capacity(self.cw_t.len());
        let mut worst = 0.0f64;
        for row in self.cw_t.chunks_exact(m) {
            let row: Vec<f64> = row.iter().copied().map(f64::from).collect();
            let sol = cholesky_solve(&chol, m, &row);
            let var = sol.iter().zip(link_std_db);
            worst = worst.max(var.map(|(s, d)| (s * f64::from(*d)).powi(2)).sum());
            rows.extend(sol.iter().map(|s| *s as f32));
        }
        Ok(NoiseOperator {
            rows,
            alert_threshold: MIN_ALERT.max(NULL_SIGMAS * worst.sqrt() as f32),
        })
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
        let rows = op.rows.chunks_exact(self.links.len());
        let field: Vec<f32> = rows
            .map(|row| {
                row.iter()
                    .zip(deltas)
                    .map(|(r, d)| r * d)
                    .sum::<f32>()
                    .max(0.0)
            })
            .collect();
        self.extract_hotspots(&field, &self.posterior_std, op.alert_threshold)
    }

    fn solve(
        &self,
        source: SourceKind,
        observed_deltas: &[Option<f32>],
        link_std_db: Option<&[f32]>,
    ) -> Result<RtiReconstruction, CoreError> {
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
            return self.reconstruct(source, &dense);
        }

        let p = self.nx * self.ny;
        let mut alert_threshold = MIN_ALERT;
        if mo == 0 {
            return Ok(RtiReconstruction {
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
            });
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
        // Noise mode: response of each pixel to one standard deviation of noise on each link.
        let mut noise_rows: Vec<f64> = Vec::new();
        let mut worst_null_var = 0.0_f64;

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
                let sol = cholesky_solve(&l_oo, mo, &b_row);
                let mut var = 0.0;
                for (s, &li) in sol.iter().zip(&online) {
                    let v = s * f64::from(std[li]);
                    var += v * v;
                    noise_rows.push(v);
                }
                worst_null_var = worst_null_var.max(var);
            }
        }

        if link_std_db.is_some() {
            alert_threshold = alert_threshold.max(NULL_SIGMAS * worst_null_var.sqrt() as f32);
        }
        let mut hotspots = self.extract_hotspots(&field, &post_std, alert_threshold);
        if link_std_db.is_some() {
            for h in &mut hotspots {
                h.uncertainty_radius_m = self.ring_from_noise(&field, &noise_rows, mo, h);
            }
        }
        let link_deltas_db = observed_deltas.iter().map(|v| v.unwrap_or(0.0)).collect();

        Ok(RtiReconstruction {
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
        })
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

    fn extract_hotspots(
        &self,
        field: &[f32],
        post_std: &[f32],
        alert_threshold: f32,
    ) -> Vec<RtiHotspot> {
        let mut candidates: Vec<(usize, usize, f32)> = Vec::new();
        for iy in 1..(self.ny - 1) {
            for ix in 1..(self.nx - 1) {
                let v = field[iy * self.nx + ix];
                if v < alert_threshold {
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
                    candidates.push((ix, iy, v));
                }
            }
        }
        candidates.sort_by(|a, b| b.2.total_cmp(&a.2));

        let mut hotspots: Vec<RtiHotspot> = Vec::new();
        for (ix, iy, peak) in candidates {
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
    for i in (0..n).rev() {
        let mut sum = y[i];
        for k in (i + 1)..n {
            sum -= l[k * n + i] * x[k];
        }
        x[i] = sum / l[i * n + i];
    }
    x
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::{RtiRoomGeometry, RtiSolver, canonical_rti_scatterers};
    use crate::provenance::SourceKind;

    #[test]
    fn precomputed_noise_operator_agrees_with_the_full_solution() {
        let solver = RtiSolver::build_default(RtiRoomGeometry::default()).unwrap();
        let std: Vec<f32> = (0..66).map(|i| 0.1 + 0.01 * i as f32).collect();
        let op = solver.noise_operator(&std).unwrap();
        for (i, t) in [0.0, 1.0, 2.5].into_iter().enumerate() {
            // Strong targets, so that hotspots survive the noisier links.
            let mut targets = canonical_rti_scatterers(t);
            targets
                .iter_mut()
                .for_each(|s| s.attenuation_db_per_m *= 4.0);
            let y = solver.simulate_link_deltas(&targets, 0.3, i as u64);
            let observed: Vec<_> = y.iter().copied().map(Some).collect();
            let full = solver
                .reconstruct_with_noise(SourceKind::Synthetic, &observed, &std)
                .unwrap();
            assert!((full.alert_threshold - op.alert_threshold).abs() < 1e-4);
            let first = full.hotspots.first().map(|h| (h.x_m, h.y_m));
            assert!(first.is_some());
            assert_eq!(solver.strongest_hotspot(&op, &y), first);
        }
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
