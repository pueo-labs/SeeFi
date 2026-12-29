//! Finds several people at once in the losses of a radio mesh.
//!
//! The image solver in [`crate::rti`] spreads every loss over many pixels, so two people blur
//! into ghosts. This module places people instead of pixels: each person explains a loss that
//! falls off with distance from the straight line of a link. People are added one at a time
//! (orthogonal matching pursuit), and after each addition all strengths are fitted together and
//! every person is placed again with the others held still.
//!
//! The number of people is the one with the lowest Bayesian information criterion (Schwarz, 1978),
//! among those where everyone clearly exceeds the noise.
//!
//! The settings were chosen on published recordings (docs/field-evidence.md, section 7).

use crate::error::CoreError;

/// Largest number of people looked for.
pub const MAX_PEOPLE: usize = 5;
/// Candidate widths of a person's effect across a link, as extra path in meters.
const WIDTHS_M: [f64; 5] = [0.06, 0.10, 0.15, 0.22, 0.33];
/// How far a real link strays from the model, in dB.
const MODEL_DB: f64 = 2.0;
/// People are at least this far apart, in meters.
const APART_M: f64 = 0.5;
/// Keeps the fit defined when nobody crosses a link.
const RIDGE: f64 = 1e-3;
/// Rounds in which every person is placed again.
const ROUNDS: usize = 2;

/// A person must cost the links this much, in dB.
const MIN_LOSS_DB: f64 = 1.0;
/// Links are not independent; this multiplies the leftover error when people are counted.
const COUNT_TEMPER: f64 = 2.5;
/// Limits of the assumed error while counting, as a share of the variance of [`MODEL_DB`]. The
/// lower one keeps slow drift in an empty room from looking like a person.
const COUNT_LIMITS: (f64, f64) = (0.4, 1.0);
/// A person must stand this many standard deviations above what noise alone produces.
const MIN_SIGMAS: f64 = 5.0;

/// Links are not independent; this divides the evidence for a position.
const TEMPER: f64 = 4.0;
/// Position spread is measured within this distance of the person, in meters.
const RING_REACH_M: f64 = 1.8;
/// Error that no reading reveals: body size and imperfect physics, in meters.
const RING_FLOOR_M: f64 = 0.4;
/// Multiplier converting cross-width RMS displacement into a 90% radial contribution.
const RING_SCALE: f64 = 1.5;
/// Target cumulative posterior mass for the empirical 2D uncertainty ring.
const RING_QUANTILE: f64 = 0.90;
/// Maximum Gram-matrix variance inflation factor applied when people overlap on shared links.
const MAX_PROXIMITY_VIF: f64 = 4.0;
/// Maximum local degrees-of-freedom leverage factor for sparse active-link counts.
const MAX_LOCAL_DOF_FACTOR: f64 = 2.0;

/// One person found in a reading.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Person {
    /// X position in the coordinates of the nodes, in meters.
    pub x_m: f64,
    /// Y position in the coordinates of the nodes, in meters.
    pub y_m: f64,
    /// Loss on a link that passes straight through, in dB.
    pub loss_db: f64,
    /// Radius of the uncalibrated uncertainty ring, in meters.
    pub ring_m: f64,
}

/// Breakdown of the physical and statistical error terms inside one person's uncertainty ring.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RingErrorBudget {
    /// Irreducible body-size and physical-model floor, in meters.
    pub floor_m: f64,
    /// Empirical 90th-percentile posterior radius under local residual mismatch and Gram coupling.
    pub posterior_r90_m: f64,
    /// Weighted RMS displacement of the person's position across plausible Fresnel widths, in meters.
    pub width_spread_m: f64,
    /// Room-wide residual variance (`fit.cost / freedom`).
    pub global_residual_var: f64,
    /// Local active-link residual variance around this person, correcting quiet-link dilution.
    pub local_residual_var: f64,
    /// Kish effective count of links sensitive to this person.
    pub effective_active_links: f64,
    /// Gram-matrix variance inflation factor `(G^-1)_ii * G_ii` from nearby people (`>= 1.0`).
    pub proximity_vif: f64,
    /// Whether this ring has been calibrated on a sealed unseen multi-person dataset (`false`).
    pub calibrated: bool,
}

/// One detected person together with its [`RingErrorBudget`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PersonEstimate {
    /// Position, fitted attenuation, and combined uncertainty ring radius.
    pub person: Person,
    /// Per-source uncertainty decomposition used to compute `person.ring_m`.
    pub budget: RingErrorBudget,
}

/// Finds people for one arrangement of nodes and links.
#[derive(Debug, Clone)]
pub struct PersonFinder {
    /// Candidate positions.
    grid: Vec<(f64, f64)>,
    /// Extra path of each link through each candidate: `links` rows of `grid.len()`.
    excess: Vec<f32>,
    links: usize,
}

/// People tried for one reading, before the count is decided.
#[derive(Debug, Clone)]
struct Fit {
    width: usize,
    at: Vec<usize>,
    loss: Vec<f64>,
    cost: f64,
}

/// One reading, weighted, against one width.
struct Problem<'a> {
    finder: &'a PersonFinder,
    /// Weighted model: one row of the grid per link.
    model: Vec<f32>,
    reading: &'a [f64],
    /// Reading and squared length of each candidate, projected on the model.
    projected: Vec<f64>,
    energy: Vec<f64>,
    /// Overlap of chosen candidates with every other, computed once.
    overlap: Vec<(usize, Vec<f64>)>,
}

/// Solve a small symmetric positive-definite system in place.
fn solve(mut a: Vec<Vec<f64>>, mut b: Vec<f64>) -> Vec<f64> {
    let n = b.len();
    for i in 0..n {
        for j in i + 1..n {
            let f = a[j][i] / a[i][i];
            let (top, bottom) = a.split_at_mut(j);
            for (x, y) in bottom[0][i..].iter_mut().zip(&top[i][i..]) {
                *x -= f * y;
            }
            b[j] -= f * b[i];
        }
    }
    for i in (0..n).rev() {
        let known: f64 = (i + 1..n).map(|j| a[i][j] * b[j]).sum();
        b[i] = (b[i] - known) / a[i][i];
    }
    b
}

fn argmax(values: impl Iterator<Item = f64>) -> usize {
    values
        .enumerate()
        .fold((0, f64::NEG_INFINITY), |best, (i, v)| {
            if v > best.1 { (i, v) } else { best }
        })
        .0
}

impl Problem<'_> {
    fn row(&self, link: usize) -> &[f32] {
        let n = self.finder.grid.len();
        &self.model[link * n..(link + 1) * n]
    }

    fn learn(&mut self, at: usize) {
        if self.overlap.iter().any(|(k, _)| *k == at) {
            return;
        }
        let mut sum = vec![0.0; self.finder.grid.len()];
        for link in 0..self.reading.len() {
            let row = self.row(link);
            let here = f64::from(row[at]);
            if here > 1e-9 {
                for (s, v) in sum.iter_mut().zip(row) {
                    *s += here * f64::from(*v);
                }
            }
        }
        self.overlap.push((at, sum));
    }

    fn with(&self, at: usize) -> &[f64] {
        self.overlap
            .iter()
            .find(|(k, _)| *k == at)
            .map_or(&[], |(_, v)| v)
    }

    /// Fitted losses of the people at `at`, together.
    fn losses(&self, at: &[usize]) -> Vec<f64> {
        let gram = at
            .iter()
            .enumerate()
            .map(|(i, &p)| {
                let mut row: Vec<f64> = at.iter().map(|&q| self.with(p)[q]).collect();
                row[i] += RIDGE;
                row
            })
            .collect();
        solve(gram, at.iter().map(|&p| self.projected[p]).collect())
    }

    /// What one more person at each candidate would explain once `others` are taken away.
    fn gains(&self, others: &[usize]) -> Vec<f64> {
        let mut left = self.projected.clone();
        for (&p, loss) in others.iter().zip(self.losses(others)) {
            for (l, o) in left.iter_mut().zip(self.with(p)) {
                *l -= loss.max(0.0) * o;
            }
        }
        left.iter()
            .zip(&self.energy)
            .map(|(l, e)| l.max(0.0).powi(2) / (e + RIDGE))
            .collect()
    }

    /// The best candidate at least [`APART_M`] from everyone in `others`.
    fn place(&mut self, others: &[usize]) -> usize {
        let gains = self.gains(others);
        let grid = &self.finder.grid;
        let at = argmax(gains.iter().zip(grid).map(|(g, a)| {
            let free = others.iter().all(|&o| distance(*a, grid[o]) >= APART_M);
            if free { *g } else { 0.0 }
        }));
        self.learn(at);
        at
    }

    /// Place 1, 2, … people. Entry `k` holds `k + 1` of them.
    fn fits(&mut self, width: usize, most: usize) -> Vec<Fit> {
        let mut greedy: Vec<usize> = Vec::new();
        (0..most)
            .map(|_| {
                let next = self.place(&greedy);
                greedy.push(next);
                let mut at = greedy.clone();
                for _ in 0..ROUNDS {
                    for i in 0..at.len() {
                        let mut others = at.clone();
                        others.remove(i);
                        at[i] = self.place(&others);
                    }
                }
                let loss = self.losses(&at);
                let cost = (0..self.reading.len())
                    .map(|link| {
                        let row = self.row(link);
                        let explained: f64 = at
                            .iter()
                            .zip(&loss)
                            .map(|(&p, l)| f64::from(row[p]) * l.max(0.0))
                            .sum();
                        (self.reading[link] - explained).powi(2)
                    })
                    .sum();
                Fit {
                    width,
                    at,
                    loss,
                    cost,
                }
            })
            .collect()
    }
}

fn distance(a: (f64, f64), b: (f64, f64)) -> f64 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

/// The usable links of one reading: index, positive loss, noise and weight.
struct Used {
    link: usize,
    loss: f64,
    noise: f64,
    weight: f64,
}

impl PersonFinder {
    /// Prepare for `nodes` and `links` (pairs of node indices), looking in the rectangle from
    /// `low` to `high` at `step_m` spacing.
    pub fn new(
        nodes: &[(f64, f64)],
        links: &[(usize, usize)],
        low: (f64, f64),
        high: (f64, f64),
        step_m: f64,
    ) -> Result<Self, CoreError> {
        let bad = |what: &str| CoreError::Format(format!("person finder: {what}"));
        let count = |a: f64, b: f64| ((b - a) / step_m).round();
        let (nx, ny) = (count(low.0, high.0), count(low.1, high.1));
        // Also refuses NaN.
        if !(nx >= 1.0 && ny >= 1.0 && nx * ny <= 100_000.0) {
            return Err(bad("the area needs 1 to 100,000 candidate positions"));
        }
        if links.is_empty() || links.len() > 2_000 {
            return Err(bad("between 1 and 2,000 links are supported"));
        }
        let grid: Vec<(f64, f64)> = (0..ny as usize)
            .flat_map(|j| {
                (0..nx as usize).map(move |i| {
                    (
                        low.0 + (i as f64 + 0.5) * step_m,
                        low.1 + (j as f64 + 0.5) * step_m,
                    )
                })
            })
            .collect();
        let mut excess = Vec::with_capacity(links.len() * grid.len());
        for &(a, b) in links {
            let (Some(&a), Some(&b)) = (nodes.get(a), nodes.get(b)) else {
                return Err(bad("a link names a missing node"));
            };
            let direct = distance(a, b);
            if !direct.is_finite() {
                return Err(bad("a node has no valid position"));
            }
            excess.extend(
                grid.iter()
                    .map(|&p| (distance(p, a) + distance(p, b) - direct).max(0.0) as f32),
            );
        }
        Ok(Self {
            grid,
            excess,
            links: links.len(),
        })
    }

    /// Find the people in one reading, strongest first.
    ///
    /// `loss_db` is how much weaker each link is than in the empty room, `None` when it was not
    /// received. `noise_db` is the standard deviation of each link in the empty room. An empty
    /// answer means that nothing stood out, not that the room is empty.
    pub fn find(
        &self,
        loss_db: &[Option<f32>],
        noise_db: &[f32],
    ) -> Result<Vec<Person>, CoreError> {
        Ok(self
            .search_estimates(loss_db, noise_db, None)?
            .into_iter()
            .map(|e| e.person)
            .collect())
    }

    /// Like [`Self::find`], with the number of people given.
    pub fn find_exactly(
        &self,
        loss_db: &[Option<f32>],
        noise_db: &[f32],
        people: usize,
    ) -> Result<Vec<Person>, CoreError> {
        Ok(self
            .search_estimates(loss_db, noise_db, Some(people))?
            .into_iter()
            .map(|e| e.person)
            .collect())
    }

    /// Like [`Self::find`], returning each person's [`RingErrorBudget`] breakdown.
    pub fn find_with_diagnostics(
        &self,
        loss_db: &[Option<f32>],
        noise_db: &[f32],
    ) -> Result<Vec<PersonEstimate>, CoreError> {
        self.search_estimates(loss_db, noise_db, None)
    }

    /// Like [`Self::find_exactly`], returning each person's [`RingErrorBudget`] breakdown.
    pub fn find_exactly_with_diagnostics(
        &self,
        loss_db: &[Option<f32>],
        noise_db: &[f32],
        people: usize,
    ) -> Result<Vec<PersonEstimate>, CoreError> {
        self.search_estimates(loss_db, noise_db, Some(people))
    }

    fn search_estimates(
        &self,
        loss_db: &[Option<f32>],
        noise_db: &[f32],
        people: Option<usize>,
    ) -> Result<Vec<PersonEstimate>, CoreError> {
        if loss_db.len() != self.links || noise_db.len() != self.links {
            return Err(CoreError::Format(
                "person finder: one loss and one noise value per link are needed".to_owned(),
            ));
        }
        let used: Vec<Used> = loss_db
            .iter()
            .zip(noise_db)
            .enumerate()
            .filter_map(|(link, (loss, noise))| {
                let loss = f64::from(loss.filter(|v| v.is_finite())?).max(0.0);
                let noise = f64::from(*noise);
                let usable = noise.is_finite() && noise >= 0.0;
                usable.then(|| Used {
                    link,
                    loss,
                    noise,
                    weight: 1.0 / noise.hypot(MODEL_DB),
                })
            })
            .collect();
        // Each person takes three numbers to describe.
        let most = people.unwrap_or(MAX_PEOPLE).min(MAX_PEOPLE);
        let most = most.min(used.len().saturating_sub(1) / 3);
        if most == 0 {
            return Ok(Vec::new());
        }
        let reading: Vec<f64> = used.iter().map(|u| u.loss * u.weight).collect();
        let mut problems: Vec<Problem<'_>> = WIDTHS_M
            .iter()
            .map(|&width| self.problem(&used, &reading, width))
            .collect();
        let mut best: Vec<Fit> = Vec::new();
        let mut fits_by_count: Vec<Vec<Fit>> = vec![Vec::with_capacity(WIDTHS_M.len()); most];
        for (w, problem) in problems.iter_mut().enumerate() {
            for (k, fit) in problem.fits(w, most).into_iter().enumerate() {
                match best.get_mut(k) {
                    Some(b) if fit.cost < b.cost => *b = fit.clone(),
                    Some(_) => {}
                    None => best.push(fit.clone()),
                }
                if let Some(bucket) = fits_by_count.get_mut(k) {
                    bucket.push(fit);
                }
            }
        }
        let count = match people {
            Some(_) => most,
            None => {
                // Rooms differ in how far links stray from the model. What the largest fit leaves
                // over shows it.
                let freedom = (reading.len() as f64 - 3.0 * most as f64).max(1.0);
                let left = best.last().map_or(1.0, |fit| fit.cost / freedom);
                let error = (COUNT_TEMPER * left).clamp(COUNT_LIMITS.0, COUNT_LIMITS.1);
                let price = 3.0 * (reading.len() as f64).ln() * error;
                let nobody: f64 = reading.iter().map(|v| v * v).sum();
                best.iter()
                    .enumerate()
                    .filter(|(_, fit)| problems[fit.width].stands_out(fit, &used))
                    .map(|(k, fit)| (k + 1, fit.cost + price * (k + 1) as f64))
                    .fold(
                        (0, nobody),
                        |best, new| if new.1 < best.1 { new } else { best },
                    )
                    .0
            }
        };
        let Some(k_idx) = count.checked_sub(1) else {
            return Ok(Vec::new());
        };
        let Some(fit) = best.get(k_idx) else {
            return Ok(Vec::new());
        };
        let width_fits = fits_by_count.get(k_idx).map_or(&[][..], Vec::as_slice);
        let mut found = problems[fit.width].describe(fit, width_fits);
        found.sort_by(|a, b| b.person.loss_db.total_cmp(&a.person.loss_db));
        Ok(found)
    }

    fn problem<'a>(&'a self, used: &[Used], reading: &'a [f64], width: f64) -> Problem<'a> {
        let n = self.grid.len();
        let mut model = Vec::with_capacity(used.len() * n);
        let mut projected = vec![0.0; n];
        let mut energy = vec![0.0; n];
        for (u, y) in used.iter().zip(reading) {
            let (scale, weight) = (-1.0 / width as f32, u.weight as f32);
            let start = model.len();
            let excess = &self.excess[u.link * n..(u.link + 1) * n];
            model.extend(excess.iter().map(|e| weight * (e * scale).exp()));
            for ((p, e), v) in projected.iter_mut().zip(&mut energy).zip(&model[start..]) {
                let v = f64::from(*v);
                *p += y * v;
                *e += v * v;
            }
        }
        Problem {
            finder: self,
            model,
            reading,
            projected,
            energy,
            overlap: Vec::new(),
        }
    }
}

impl Problem<'_> {
    /// Whether everyone in `fit` is strong enough to be a person.
    fn stands_out(&self, fit: &Fit, used: &[Used]) -> bool {
        let k = fit.at.len();
        (0..k).all(|i| {
            if fit.loss[i] < MIN_LOSS_DB {
                return false;
            }
            // How this person's loss answers to each link, and so to the noise on it.
            let gram = (0..k)
                .map(|a| {
                    let mut row: Vec<f64> =
                        fit.at.iter().map(|&q| self.with(fit.at[a])[q]).collect();
                    row[a] += RIDGE;
                    row
                })
                .collect();
            let unit = (0..k).map(|j| f64::from(u8::from(i == j))).collect();
            let answer = solve(gram, unit);
            let variance: f64 = used
                .iter()
                .enumerate()
                .map(|(l, u)| {
                    let row = self.row(l);
                    let sum: f64 = fit
                        .at
                        .iter()
                        .zip(&answer)
                        .map(|(&p, a)| a * f64::from(row[p]))
                        .sum();
                    (sum * u.weight * u.noise).powi(2)
                })
                .sum();
            fit.loss[i] >= MIN_SIGMAS * variance.sqrt()
        })
    }

    /// Local active-link residual variance and Kish effective active-link count for person `i`.
    ///
    /// In sparse or single-person rooms, untouched quiet links dilute `fit.cost / freedom`
    /// even when the links crossing the person carry strong diffraction or path-loss mismatch.
    /// Weighting each link's squared residual by `model[l, p]^2` isolates local model error.
    fn local_residual_variance(
        &self,
        fit: &Fit,
        person_idx: usize,
        residuals_sq: &[f64],
    ) -> (f64, f64) {
        let p = fit.at[person_idx];
        let (mut sum_w, mut sum_w2, mut sum_wr2) = (0.0, 0.0, 0.0);
        for (link, &r2) in residuals_sq.iter().enumerate() {
            let m = f64::from(self.row(link)[p]);
            let w = m * m;
            if w > 1e-12 {
                sum_w += w;
                sum_w2 += w * w;
                sum_wr2 += w * r2;
            }
        }
        if sum_w <= 1e-12 || sum_w2 <= 1e-24 {
            return (0.0, 0.0);
        }
        let n_eff = (sum_w * sum_w) / sum_w2;
        let dof_factor = (n_eff / (n_eff - 2.0).max(0.5 * n_eff)).clamp(1.0, MAX_LOCAL_DOF_FACTOR);
        ((sum_wr2 / sum_w) * dof_factor, n_eff)
    }

    /// Gram-matrix variance inflation factor `(G^-1)_ii * G_ii` capturing overlap with other people.
    fn proximity_vif(&self, fit: &Fit, person_idx: usize) -> f64 {
        let k = fit.at.len();
        if k <= 1 {
            return 1.0;
        }
        let gram: Vec<Vec<f64>> = (0..k)
            .map(|a| {
                let mut row: Vec<f64> = fit.at.iter().map(|&q| self.with(fit.at[a])[q]).collect();
                row[a] += RIDGE;
                row
            })
            .collect();
        let diag = gram[person_idx][person_idx];
        if !diag.is_finite() || diag <= 0.0 {
            return 1.0;
        }
        let unit = (0..k)
            .map(|j| f64::from(u8::from(person_idx == j)))
            .collect();
        let inv_col = solve(gram, unit);
        let vif = inv_col[person_idx] * diag;
        if vif.is_finite() {
            vif.clamp(1.0, MAX_PROXIMITY_VIF)
        } else {
            1.0
        }
    }

    /// Weighted RMS displacement across candidate Fresnel widths for person `here`.
    fn width_spread_m(
        &self,
        here: (f64, f64),
        best_cost: f64,
        width_fits: &[Fit],
        temp: f64,
    ) -> f64 {
        if width_fits.len() <= 1 || !temp.is_finite() || temp <= 0.0 {
            return 0.0;
        }
        let grid = &self.finder.grid;
        let (mut sum_w, mut sum_wd2) = (0.0, 0.0);
        for wf in width_fits {
            let nearest = wf
                .at
                .iter()
                .map(|&idx| distance(grid[idx], here))
                .fold(f64::INFINITY, f64::min);
            if !nearest.is_finite() {
                continue;
            }
            let d = nearest.min(RING_REACH_M);
            let delta = (wf.cost - best_cost).max(0.0);
            let w = (-delta / temp).exp();
            sum_w += w;
            sum_wd2 += w * d * d;
        }
        if sum_w > 1e-12 {
            (sum_wd2 / sum_w).sqrt()
        } else {
            0.0
        }
    }

    fn describe(&self, fit: &Fit, width_fits: &[Fit]) -> Vec<PersonEstimate> {
        let grid = &self.finder.grid;
        let k = fit.at.len();
        let freedom = (self.reading.len() - 3 * k).max(1) as f64;
        let global_var = (fit.cost / freedom).max(1e-9);
        let residuals_sq: Vec<f64> = (0..self.reading.len())
            .map(|link| {
                let row = self.row(link);
                let explained: f64 = fit
                    .at
                    .iter()
                    .zip(&fit.loss)
                    .map(|(&p, l)| f64::from(row[p]) * l.max(0.0))
                    .sum();
                (self.reading[link] - explained).powi(2)
            })
            .collect();
        let width_temp = 2.0 * TEMPER * global_var;

        (0..k)
            .map(|i| {
                let here = grid[fit.at[i]];
                let (local_var, n_eff) = self.local_residual_variance(fit, i, &residuals_sq);
                let effective_var = global_var.max(local_var);
                let vif = self.proximity_vif(fit, i);
                let scale = 2.0 * TEMPER * effective_var * vif;

                let mut others = fit.at.clone();
                others.remove(i);
                let gains = self.gains(&others);
                let mut near: Vec<(f64, f64)> = grid
                    .iter()
                    .zip(&gains)
                    .map(|(p, g)| (distance(*p, here), *g))
                    .filter(|(d, _)| *d <= RING_REACH_M)
                    .collect();
                let top = near.iter().map(|(_, g)| *g).fold(0.0, f64::max);
                let mut weighted: Vec<(f64, f64)> = near
                    .drain(..)
                    .map(|(d, g)| (d, ((g - top) / scale).exp()))
                    .collect();
                weighted.sort_by(|a, b| a.0.total_cmp(&b.0));
                let total: f64 = weighted.iter().map(|(_, w)| *w).sum();
                let target_mass = RING_QUANTILE * total;
                let mut cumulative = 0.0;
                let mut r90 = 0.0;
                for (d, w) in weighted {
                    cumulative += w;
                    if cumulative >= target_mass {
                        r90 = d;
                        break;
                    }
                }

                let width_spread = self.width_spread_m(here, fit.cost, width_fits, width_temp);
                let width_term = RING_SCALE * width_spread;
                let ring_m = RING_FLOOR_M.hypot(r90.hypot(width_term));

                PersonEstimate {
                    person: Person {
                        x_m: here.0,
                        y_m: here.1,
                        loss_db: fit.loss[i].max(0.0),
                        ring_m,
                    },
                    budget: RingErrorBudget {
                        floor_m: RING_FLOOR_M,
                        posterior_r90_m: r90,
                        width_spread_m: width_spread,
                        global_residual_var: global_var,
                        local_residual_var: local_var,
                        effective_active_links: n_eff,
                        proximity_vif: vif,
                        calibrated: false,
                    },
                }
            })
            .collect()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::layout::Normal;

    type Nodes = Vec<(f64, f64)>;
    type Links = Vec<(usize, usize)>;

    /// Twelve nodes around a 6 x 5 m room, and all links between them.
    fn room() -> (PersonFinder, Nodes, Links) {
        let nodes: Vec<(f64, f64)> = (0..12)
            .map(|i| match i {
                0..=3 => (f64::from(i) * 2.0, 0.0),
                4..=5 => (6.0, f64::from(i - 3) * 5.0 / 3.0),
                6..=9 => (6.0 - f64::from(i - 6) * 2.0, 5.0),
                _ => (0.0, 5.0 - f64::from(i - 9) * 5.0 / 3.0),
            })
            .collect();
        let links: Vec<(usize, usize)> = (0..12)
            .flat_map(|a| (a + 1..12).map(move |b| (a, b)))
            .collect();
        let finder = PersonFinder::new(&nodes, &links, (0.0, 0.0), (6.0, 5.0), 0.1).unwrap();
        (finder, nodes, links)
    }

    /// Losses for people of 6 dB, with a different shape than the finder assumes, plus noise.
    fn reading(people: &[(f64, f64)], normal: &mut Normal) -> Vec<Option<f32>> {
        let (_, nodes, links) = room();
        links
            .iter()
            .map(|&(a, b)| {
                let (a, b) = (nodes[a], nodes[b]);
                let loss: f64 = people
                    .iter()
                    .map(|&p| {
                        let e = distance(p, a) + distance(p, b) - distance(a, b);
                        6.0 * (-(e / 0.12).powi(2)).exp()
                    })
                    .sum();
                Some(loss as f32 + 0.4 * normal.next())
            })
            .collect()
    }

    #[test]
    fn one_two_and_three_people_are_counted_and_placed() {
        let (finder, ..) = room();
        let mut normal = Normal(7);
        let all = [(1.2, 1.4), (4.5, 1.9), (2.8, 3.9)];
        for n in 1..=3 {
            let people = &all[..n];
            let (mut counted, mut inside) = (0, 0);
            for _ in 0..10 {
                let found = finder
                    .find(&reading(people, &mut normal), &[0.4; 66])
                    .unwrap();
                counted += usize::from(found.len() == n);
                inside += people
                    .iter()
                    .filter(|p| {
                        found
                            .iter()
                            .any(|f| distance((f.x_m, f.y_m), **p) <= f.ring_m)
                    })
                    .count();
            }
            assert!(counted >= 8, "{n} people counted in {counted} of 10");
            assert!(inside >= 9 * n, "{n} people: {inside} inside a ring");
        }
    }

    #[test]
    fn noise_alone_shows_nobody() {
        let (finder, ..) = room();
        let mut normal = Normal(9);
        for _ in 0..40 {
            let found = finder.find(&reading(&[], &mut normal), &[0.4; 66]).unwrap();
            assert_eq!(found, []);
        }
    }

    #[test]
    fn lost_links_are_left_out_and_too_few_give_no_answer() {
        let (finder, ..) = room();
        let mut losses = reading(&[(3.0, 2.0)], &mut Normal(3));
        for l in losses.iter_mut().step_by(3) {
            *l = None;
        }
        losses[1] = Some(f32::NAN);
        let found = finder.find_exactly(&losses, &[0.4; 66], 1).unwrap();
        assert!(distance((found[0].x_m, found[0].y_m), (3.0, 2.0)) < 0.5);
        for l in losses.iter_mut().skip(3) {
            *l = None;
        }
        assert_eq!(finder.find(&losses, &[0.4; 66]).unwrap(), []);
        assert!(finder.find(&losses, &[0.4; 65]).is_err());
    }

    #[test]
    fn impossible_rooms_are_refused() {
        let n = [(0.0, 0.0), (1.0, 0.0)];
        let make = |links: &[(usize, usize)], high, step| {
            PersonFinder::new(&n, links, (0.0, 0.0), high, step)
        };
        assert!(make(&[(0, 1)], (1.0, 1.0), 0.1).is_ok());
        assert!(make(&[(0, 2)], (1.0, 1.0), 0.1).is_err());
        assert!(make(&[], (1.0, 1.0), 0.1).is_err());
        assert!(make(&[(0, 1)], (1.0, f64::NAN), 0.1).is_err());
        assert!(make(&[(0, 1)], (1.0, 1.0), 0.0).is_err());
    }

    /// Fifteen nodes around an 8 x 6 m office (Antwerp-scale link sparsity) with broad sub-GHz
    /// diffraction and asymmetric multipath bias.
    fn sparse_subghz_office() -> (PersonFinder, Nodes, Links) {
        let nodes: Vec<(f64, f64)> = vec![
            (0.0, 0.0),
            (2.0, 0.0),
            (4.0, 0.0),
            (6.0, 0.0),
            (8.0, 0.0),
            (8.0, 2.0),
            (8.0, 4.0),
            (8.0, 6.0),
            (6.0, 6.0),
            (4.0, 6.0),
            (2.0, 6.0),
            (0.0, 6.0),
            (0.0, 4.5),
            (0.0, 3.0),
            (0.0, 1.5),
        ];
        let links: Vec<(usize, usize)> = (0..nodes.len())
            .flat_map(|a| (a + 1..nodes.len()).map(move |b| (a, b)))
            .collect();
        let finder = PersonFinder::new(&nodes, &links, (0.0, 0.0), (8.0, 6.0), 0.1).unwrap();
        (finder, nodes, links)
    }

    #[test]
    fn local_mismatch_and_width_spread_fix_sparse_single_person_undercoverage() {
        let (finder, nodes, links) = sparse_subghz_office();
        let noise = vec![0.45_f32; links.len()];
        let spots = [
            (1.6, 1.5),
            (3.2, 1.7),
            (5.1, 1.6),
            (6.4, 2.1),
            (2.0, 3.1),
            (4.0, 3.0),
            (6.1, 3.3),
            (1.9, 4.6),
            (3.9, 4.5),
            (5.9, 4.7),
            (2.7, 2.4),
            (4.9, 4.1),
        ];
        let mut normal = Normal(433);
        let mut total_cases = 0usize;
        let mut covered_new = 0usize;
        let mut local_exceeded_global = 0usize;
        let mut rings = Vec::new();

        for (s_idx, &(tx, ty)) in spots.iter().enumerate() {
            // Simulate broad sub-GHz diffraction + link-specific multipath shadow mismatch
            // (different from the exponential kernel assumed by PersonFinder).
            for trial in 0..4 {
                let offset_x = if (s_idx + trial) % 2 == 0 {
                    0.22
                } else {
                    -0.22
                };
                let offset_y = if trial % 2 == 0 { 0.18 } else { -0.18 };
                let scatter = (tx + offset_x, ty + offset_y);
                let losses: Vec<Option<f32>> = links
                    .iter()
                    .enumerate()
                    .map(|(li, &(a, b))| {
                        let (pa, pb) = (nodes[a], nodes[b]);
                        let direct = distance(pa, pb);
                        let e_true =
                            (distance((tx, ty), pa) + distance((tx, ty), pb) - direct).max(0.0);
                        let e_scat =
                            (distance(scatter, pa) + distance(scatter, pb) - direct).max(0.0);
                        let body = 4.2 * (-e_true / 0.42).exp();
                        let multipath = 2.6 * (-e_scat / 0.26).exp();
                        let ripple = if e_true < 0.8 {
                            1.3 * (((li as f64) * 1.7 + (s_idx as f64)).sin())
                        } else {
                            0.0
                        };
                        Some((body + multipath + ripple + 0.45 * f64::from(normal.next())) as f32)
                    })
                    .collect();
                let est = finder
                    .find_exactly_with_diagnostics(&losses, &noise, 1)
                    .unwrap();
                assert_eq!(est.len(), 1);
                let e = est[0];
                assert!(!e.budget.calibrated);
                let err_m = distance((e.person.x_m, e.person.y_m), (tx, ty));
                total_cases += 1;
                if err_m <= e.person.ring_m {
                    covered_new += 1;
                }
                if e.budget.local_residual_var > e.budget.global_residual_var {
                    local_exceeded_global += 1;
                }
                rings.push(e.person.ring_m);
            }
        }
        rings.sort_by(f64::total_cmp);
        let median_ring = rings[rings.len() / 2];
        let coverage = covered_new as f64 / total_cases as f64;
        assert!(
            local_exceeded_global * 2 >= total_cases,
            "expected local residual variance to exceed diluted global variance on majority of sparse single-person cases: {local_exceeded_global}/{total_cases}"
        );
        assert!(
            coverage >= 0.88,
            "sparse sub-GHz 1-person coverage too low: {:.1}% ({covered_new}/{total_cases}, median ring {:.2} m)",
            coverage * 100.0,
            median_ring
        );
        assert!(
            median_ring <= 1.0,
            "median ring must remain useful (<= 1.0 m), got {:.2} m",
            median_ring
        );
    }

    #[test]
    fn close_proximity_pairs_inflate_vif_and_keep_multi_person_ring_coverage() {
        let (finder, ..) = room();
        let mut normal = Normal(17);

        let far_est = finder
            .find_exactly_with_diagnostics(
                &reading(&[(1.2, 1.2), (4.8, 3.8)], &mut normal),
                &[0.4; 66],
                2,
            )
            .unwrap();
        let close_est = finder
            .find_exactly_with_diagnostics(
                &reading(&[(2.6, 2.5), (3.4, 2.5)], &mut normal),
                &[0.4; 66],
                2,
            )
            .unwrap();
        let max_far_vif = far_est
            .iter()
            .map(|e| e.budget.proximity_vif)
            .fold(1.0, f64::max);
        let max_close_vif = close_est
            .iter()
            .map(|e| e.budget.proximity_vif)
            .fold(1.0, f64::max);
        assert!(
            max_close_vif > max_far_vif,
            "close pair should inflate Gram VIF more than far pair (close={max_close_vif:.3}, far={max_far_vif:.3})"
        );

        let configs: [&[(f64, f64)]; 3] = [
            &[(2.4, 2.1)],
            &[(2.1, 2.1), (3.4, 2.6)],
            &[(1.6, 1.5), (2.7, 2.4), (4.4, 3.5)],
        ];
        // Optimal 1-to-1 pairing matching `field_people::pair` (handles k = 1, 2, 3).
        let best_pairs = |est: &[PersonEstimate], truth: &[(f64, f64)]| -> Vec<(f64, f64)> {
            match truth.len() {
                1 => vec![(
                    distance((est[0].person.x_m, est[0].person.y_m), truth[0]),
                    est[0].person.ring_m,
                )],
                2 => {
                    let a = [
                        (
                            distance((est[0].person.x_m, est[0].person.y_m), truth[0]),
                            est[0].person.ring_m,
                        ),
                        (
                            distance((est[1].person.x_m, est[1].person.y_m), truth[1]),
                            est[1].person.ring_m,
                        ),
                    ];
                    let b = [
                        (
                            distance((est[0].person.x_m, est[0].person.y_m), truth[1]),
                            est[0].person.ring_m,
                        ),
                        (
                            distance((est[1].person.x_m, est[1].person.y_m), truth[0]),
                            est[1].person.ring_m,
                        ),
                    ];
                    if a[0].0 + a[1].0 <= b[0].0 + b[1].0 {
                        a.to_vec()
                    } else {
                        b.to_vec()
                    }
                }
                3 => {
                    let perms = [
                        [0, 1, 2],
                        [0, 2, 1],
                        [1, 0, 2],
                        [1, 2, 0],
                        [2, 0, 1],
                        [2, 1, 0],
                    ];
                    perms
                        .into_iter()
                        .map(|p| {
                            (0..3)
                                .map(|i| {
                                    (
                                        distance(
                                            (est[i].person.x_m, est[i].person.y_m),
                                            truth[p[i]],
                                        ),
                                        est[i].person.ring_m,
                                    )
                                })
                                .collect::<Vec<_>>()
                        })
                        .min_by(|a, b| {
                            a.iter()
                                .map(|x| x.0)
                                .sum::<f64>()
                                .total_cmp(&b.iter().map(|x| x.0).sum::<f64>())
                        })
                        .unwrap()
                }
                _ => unreachable!(),
            }
        };
        for truth in configs {
            let mut inside = 0usize;
            let mut total = 0usize;
            let mut rings = Vec::new();
            for _ in 0..12 {
                let est = finder
                    .find_exactly_with_diagnostics(
                        &reading(truth, &mut normal),
                        &[0.4; 66],
                        truth.len(),
                    )
                    .unwrap();
                for (err_m, ring_m) in best_pairs(&est, truth) {
                    total += 1;
                    if err_m <= ring_m {
                        inside += 1;
                    }
                    rings.push(ring_m);
                }
            }
            rings.sort_by(f64::total_cmp);
            let median_ring = rings[rings.len() / 2];
            let cov = inside as f64 / total as f64;
            assert!(
                cov >= 0.90,
                "{} people coverage {:.1}% < 90% ({inside}/{total}, median_ring={median_ring:.2}m)",
                truth.len(),
                cov * 100.0
            );
            assert!(
                median_ring <= 1.0,
                "{} people median ring {:.2} m > 1.0 m",
                truth.len(),
                median_ring
            );
        }
    }

    #[test]
    fn empty_room_false_hotspot_rate_stays_below_one_percent() {
        let (finder, ..) = room();
        let mut normal = Normal(99);
        let mut false_readings = 0usize;
        let trials = 200usize;
        for step in 0..trials {
            // Mix independent link noise with a small room-wide slow drift.
            let drift = 0.25 * ((step as f64) * 0.08).sin() as f32;
            let losses: Vec<Option<f32>> =
                (0..66).map(|_| Some(drift + 0.4 * normal.next())).collect();
            if !finder.find(&losses, &[0.4; 66]).unwrap().is_empty() {
                false_readings += 1;
            }
        }
        assert!(
            false_readings * 100 <= trials,
            "empty-room false detections exceeded 1%: {false_readings}/{trials}"
        );
    }

    #[test]
    fn ring_diagnostics_always_report_uncalibrated_and_finite_budget() {
        let (finder, ..) = room();
        let mut normal = Normal(21);
        let est = finder
            .find_with_diagnostics(&reading(&[(2.9, 2.3)], &mut normal), &[0.4; 66])
            .unwrap();
        assert_eq!(est.len(), 1);
        let b = est[0].budget;
        assert!(!b.calibrated);
        assert_eq!(b.floor_m, RING_FLOOR_M);
        assert!(b.posterior_r90_m.is_finite() && b.posterior_r90_m >= 0.0);
        assert!(b.width_spread_m.is_finite() && b.width_spread_m >= 0.0);
        assert!(b.global_residual_var.is_finite() && b.global_residual_var > 0.0);
        assert!(b.local_residual_var.is_finite() && b.local_residual_var >= 0.0);
        assert!(b.effective_active_links.is_finite() && b.effective_active_links >= 1.0);
        assert!(b.proximity_vif >= 1.0 && b.proximity_vif <= MAX_PROXIMITY_VIF);
        assert!(est[0].person.ring_m >= RING_FLOOR_M);
    }
}
