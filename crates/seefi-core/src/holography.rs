//! Pure-Rust Wi-Fi Holography & Synthetic Aperture Backprojection engine (Mode 6).
//!
//! Implements the complete Maxwell / Fourier-optics reconstruction pipeline specified in
//! `docs/foundations/13-rf-holography-sar-and-passive-bistatic-radar.md` with zero external
//! crates and `#![forbid(unsafe_code)]`:
//!
//! 1. **Two-Antenna Cross-Correlation Holography (Holl & Reinhard, *PRL* 2017):**
//!    Eliminates free-running Wi-Fi router LO phase noise and random OFDM/QPSK symbol
//!    modulation via $H(\mathbf{p}_k) = \langle E_{\text{scan}}(\mathbf{p}_k, t) E_{\text{ref}}^*(t)\rangle$.
//! 2. **Exact Snell-Refracted Dielectric Wall Forward Physics (ITU-R P.2040-3):**
//!    Newton-solved Snell ray paths through interior drywall or 200 mm concrete slabs,
//!    preserving real wavefront curvature shifts ($-d(1 - 1/n)$) and bulk loss.
//! 3. **Solver A — Band-Limited Angular Spectrum Method (ASM, Matsushima & Shimobaba 2009):**
//!    Zero-padded radix-2 Cooley–Tukey 2D FFT wave backpropagation with radiation-circle
//!    truncation and optional k-space dielectric-slab phase compensation (< 2 ms CPU).
//! 4. **Solver B — Exact 3D Matched-Filter Time-Domain Backprojection (TDBP):**
//!    Arbitrary-trajectory 3D coherent matched filter supporting both one-way holography
//!    and two-way monostatic SAR.
//! 5. **Mandatory Physical Diagnostics & 6 Automated Verification Gates:**
//!    Exposes exact Rayleigh/Abbe resolution, depth of focus, Nyquist grating-lobe guard,
//!    Fraunhofer boundary, Ruze Strehl bound, and Rayleigh-speckle CFAR non-hallucination.

use core::f64::consts::{PI, TAU};
use core::ops::{Add, Mul, Sub};

use crate::error::CoreError;
use crate::provenance::SourceKind;
use crate::render3d::Vec3;

/// Speed of light in vacuum (m/s).
pub const SPEED_OF_LIGHT_MPS: f64 = 299_792_458.0;

/// Conservative Rayleigh-speckle CFAR threshold above mean intensity (`dB`).
///
/// For exponential speckle $I / \bar{I} \sim \mathrm{Exp}(1)$ over $N_{\text{eff}} \approx 10^3$
/// diffraction cells, $13.5\text{ dB}$ ($22.39\times$ mean) yields $p_{\text{FA}} < 2 \times 10^{-7}$.
pub const HOLOGRAM_CFAR_DB: f32 = 13.5;

/// Single-precision complex number for zero-dependency wavefield representation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Complex32 {
    /// Real part.
    pub re: f32,
    /// Imaginary part.
    pub im: f32,
}

impl Complex32 {
    /// Complex zero.
    pub const ZERO: Self = Self { re: 0.0, im: 0.0 };

    /// Construct a new complex number.
    #[inline]
    #[must_use]
    pub const fn new(re: f32, im: f32) -> Self {
        Self { re, im }
    }

    /// Construct `mag * exp(j * phase_rad)`.
    #[inline]
    #[must_use]
    pub fn from_polar(mag: f32, phase_rad: f32) -> Self {
        let (s, c) = phase_rad.sin_cos();
        Self {
            re: mag * c,
            im: mag * s,
        }
    }

    /// Complex conjugate.
    #[inline]
    #[must_use]
    pub fn conj(self) -> Self {
        Self::new(self.re, -self.im)
    }

    /// Real scalar multiplication.
    #[inline]
    #[must_use]
    pub fn scale(self, s: f32) -> Self {
        Self::new(self.re * s, self.im * s)
    }

    /// Squared magnitude `|z|^2`.
    #[inline]
    #[must_use]
    pub fn norm_sq(self) -> f32 {
        self.re * self.re + self.im * self.im
    }

    /// Magnitude `|z|`.
    #[inline]
    #[must_use]
    pub fn norm(self) -> f32 {
        self.norm_sq().sqrt()
    }

    /// Principal phase angle in `[-pi, pi]`.
    #[inline]
    #[must_use]
    pub fn arg(self) -> f32 {
        self.im.atan2(self.re)
    }
}

impl Add for Complex32 {
    type Output = Self;

    #[inline]
    fn add(self, o: Self) -> Self {
        Self::new(self.re + o.re, self.im + o.im)
    }
}

impl Sub for Complex32 {
    type Output = Self;

    #[inline]
    fn sub(self, o: Self) -> Self {
        Self::new(self.re - o.re, self.im - o.im)
    }
}

impl Mul for Complex32 {
    type Output = Self;

    #[inline]
    fn mul(self, o: Self) -> Self {
        Self::new(
            self.re * o.re - self.im * o.im,
            self.re * o.im + self.im * o.re,
        )
    }
}

/// Double-precision complex internal accumulator for FFT & exact phase calculations.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Complex64 {
    pub(crate) re: f64,
    pub(crate) im: f64,
}

impl Complex64 {
    pub(crate) const ZERO: Self = Self { re: 0.0, im: 0.0 };

    #[inline]
    pub(crate) const fn new(re: f64, im: f64) -> Self {
        Self { re, im }
    }

    #[inline]
    fn add(self, o: Self) -> Self {
        Self::new(self.re + o.re, self.im + o.im)
    }

    #[inline]
    fn sub(self, o: Self) -> Self {
        Self::new(self.re - o.re, self.im - o.im)
    }

    #[inline]
    fn mul(self, o: Self) -> Self {
        Self::new(
            self.re * o.re - self.im * o.im,
            self.re * o.im + self.im * o.re,
        )
    }
}

/// Physical phase-accumulation geometry of the synthetic aperture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApertureMode {
    /// Fixed Wi-Fi illuminator + scanning RX probe with stationary REF antenna (Holl & Reinhard 2017).
    /// Propagation phase multiplier $\alpha = 1$.
    OneWayHolography,
    /// Co-located moving TX/RX monostatic synthetic aperture radar ($\alpha = 2$, half wavelength pitch).
    TwoWayMonostaticSar,
}

impl ApertureMode {
    /// Phase propagation factor (`1.0` for one-way holography, `2.0` for monostatic SAR).
    #[inline]
    #[must_use]
    pub const fn phase_multiplier(self) -> f64 {
        match self {
            Self::OneWayHolography => 1.0,
            Self::TwoWayMonostaticSar => 2.0,
        }
    }

    /// Short human-readable badge.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::OneWayHolography => "1-WAY WI-FI HOLOGRAPHY",
            Self::TwoWayMonostaticSar => "2-WAY MONOSTATIC SAR",
        }
    }
}

/// Spatial aperture apodization window controlling PSF mainlobe vs. sidelobe trade-off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApertureWindow {
    /// Unweighted rectangular aperture (narrowest Rayleigh mainlobe, -13.3 dB first sidelobe).
    Rectangular,
    /// Separable 2D Hann taper (-31.5 dB sidelobes, slightly broader mainlobe).
    Hann2D,
}

/// Homogeneous dielectric wall slab model (ITU-R P.2040-3).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DielectricSlabModel {
    /// Slab center Y coordinate in room coordinates (meters).
    pub center_y_m: f32,
    /// Effective dielectric thickness (meters), e.g., `0.0254 m` for double 12.7 mm gypsum.
    pub thickness_m: f32,
    /// Real relative permittivity $\varepsilon_r'$ (`2.73` plasterboard, `5.24` concrete).
    pub eps_r_real: f32,
    /// Bulk conductivity $\sigma$ (S/m) for ITU-R P.2040-3 attenuation calculation.
    pub conductivity_s_per_m: f32,
}

impl DielectricSlabModel {
    /// Canonical interior double-gypsum drywall partition at `Y = 0.0 m` (ITU-R P.2040-3).
    #[must_use]
    pub const fn drywall_itu(center_y_m: f32) -> Self {
        Self {
            center_y_m,
            thickness_m: 0.0254,
            eps_r_real: 2.73,
            conductivity_s_per_m: 0.043,
        }
    }

    /// Canonical 200 mm concrete slab for dielectric refraction verification (Gate 6).
    #[must_use]
    pub const fn concrete_200mm_itu(center_y_m: f32) -> Self {
        Self {
            center_y_m,
            thickness_m: 0.20,
            eps_r_real: 5.24,
            conductivity_s_per_m: 0.145,
        }
    }

    /// Real refractive index $n = \sqrt{\varepsilon_r'}$.
    #[inline]
    #[must_use]
    pub fn refractive_index(self) -> f64 {
        f64::from(self.eps_r_real.max(1.0)).sqrt()
    }

    /// Low-loss plane-wave attenuation constant $\alpha \approx \frac{\sigma}{2} \sqrt{\frac{\mu_0}{\varepsilon_0 \varepsilon_r'}}$ (Np/m).
    #[inline]
    #[must_use]
    pub fn attenuation_nepers_per_m(self) -> f64 {
        const ETA_0: f64 = 376.730_313_668;
        0.5 * f64::from(self.conductivity_s_per_m.max(0.0)) * ETA_0 / self.refractive_index()
    }

    /// Normal-incidence one-way wall attenuation in dB (bulk conduction + approximate Fresnel mismatch).
    #[must_use]
    pub fn normal_loss_db(self) -> f32 {
        let n = self.refractive_index();
        let bulk_db = 8.685_889_6 * self.attenuation_nepers_per_m() * f64::from(self.thickness_m);
        // Two air-dielectric interface Fresnel power transmission coefficients T_12 * T_21
        let r0 = (n - 1.0) / (n + 1.0);
        let t_two_faces = (1.0 - r0 * r0).powi(2).max(1e-6);
        let mismatch_db = -10.0 * t_two_faces.log10();
        (bulk_db + mismatch_db) as f32
    }

    /// Paraxial free-space apparent depth shift $\Delta y_{\text{shift}} = -d(1 - 1/n)$ (meters).
    #[must_use]
    pub fn paraxial_apparent_shift_m(self) -> f32 {
        let n = self.refractive_index();
        -(f64::from(self.thickness_m) * (1.0 - 1.0 / n)) as f32
    }
}

/// Arbitrary 3D holographic aperture sample for matched-filter Time-Domain Backprojection (TDBP).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HologramSample {
    /// 3D scan probe position in world coordinates (meters).
    pub pos: Vec3,
    /// Quadrature / Voronoi area + apodization weight `w_k`.
    pub weight: f32,
    /// Complex cross-correlation hologram value `H(p_k) = <E_scan(p_k) E_ref^*>`.
    pub value: Complex32,
}

/// Coherent Huygens point scatterer used in deterministic wave-physics fixtures.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PointScatterer {
    /// World coordinates `(X, Y, Z)` in meters.
    pub pos: Vec3,
    /// Scattering magnitude (dimensionless relative amplitude).
    pub amplitude: f32,
    /// Intrinsic scattering phase offset in radians (`0.0` for uniform in-phase scatterers).
    pub phase_rad: f32,
}

/// Configuration for a planar 2D synthetic Wi-Fi hologram scan window (`X-Z` plane at `Y = scan_y_m`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HologramGridConfig {
    /// Carrier frequency in Hz (default `5.800 GHz` Wi-Fi 5/6 ISM / UNII-3).
    pub freq_hz: f64,
    /// One-way Wi-Fi holography or two-way monostatic SAR.
    pub mode: ApertureMode,
    /// Spatial apodization window applied prior to reconstruction.
    pub window: ApertureWindow,
    /// Number of horizontal (`X`) scan samples.
    pub nx: usize,
    /// Number of vertical (`Z`) scan samples.
    pub nz: usize,
    /// Physical aperture width $D_x$ in meters.
    pub aperture_width_m: f32,
    /// Physical aperture height $D_z$ in meters.
    pub aperture_height_m: f32,
    /// Scan plane `Y` coordinate in room coordinates (meters).
    pub scan_y_m: f32,
    /// Scan plane vertical center `Z` coordinate in meters.
    pub center_z_m: f32,
    /// Illuminating Wi-Fi router position in world coordinates (meters).
    pub tx_pos: Vec3,
    /// Stationary phase-reference antenna position in world coordinates (meters).
    pub ref_pos: Vec3,
    /// Optional intervening dielectric wall slab between scan plane and target.
    pub slab: Option<DielectricSlabModel>,
    /// Optional RMS probe position-tracking jitter $\sigma_p$ (meters) for Ruze Strehl diagnostic.
    pub position_jitter_m: f32,
}

impl Default for HologramGridConfig {
    fn default() -> Self {
        Self {
            freq_hz: 5_800_000_000.0,
            mode: ApertureMode::OneWayHolography,
            window: ApertureWindow::Hann2D,
            nx: 64,
            nz: 64,
            aperture_width_m: 1.50,
            aperture_height_m: 1.50,
            scan_y_m: -1.25,
            center_z_m: 1.40,
            tx_pos: Vec3::new(0.0, 2.25, 1.45),
            ref_pos: Vec3::new(1.25, -1.25, 1.40),
            slab: Some(DielectricSlabModel::drywall_itu(0.0)),
            position_jitter_m: 0.002,
        }
    }
}

impl HologramGridConfig {
    /// Canonical `2.437 GHz` (Wi-Fi Channel 6) `32 x 32` Nyquist-safe scan configuration.
    #[must_use]
    pub fn wifi_2437_ghz() -> Self {
        Self {
            freq_hz: 2_437_000_000.0,
            nx: 32,
            nz: 32,
            ..Self::default()
        }
    }

    /// Physical vacuum wavelength $\lambda = c / f$ in meters.
    #[inline]
    #[must_use]
    pub fn wavelength_m(self) -> f64 {
        SPEED_OF_LIGHT_MPS / self.freq_hz.max(1.0)
    }

    /// Effective propagation wavenumber $k_{\text{eff}} = \alpha \cdot 2\pi / \lambda$ (rad/m).
    #[inline]
    #[must_use]
    pub fn k_eff(self) -> f64 {
        self.mode.phase_multiplier() * TAU / self.wavelength_m()
    }

    /// Horizontal scan sample spacing $\Delta x$ in meters.
    #[inline]
    #[must_use]
    pub fn dx_m(self) -> f32 {
        if self.nx > 1 {
            self.aperture_width_m / ((self.nx - 1) as f32)
        } else {
            self.aperture_width_m
        }
    }

    /// Vertical scan sample spacing $\Delta z$ in meters.
    #[inline]
    #[must_use]
    pub fn dz_m(self) -> f32 {
        if self.nz > 1 {
            self.aperture_height_m / ((self.nz - 1) as f32)
        } else {
            self.aperture_height_m
        }
    }

    /// Compute mandatory physical diffraction, sampling, and Strehl diagnostics at `focus_range_m`.
    #[must_use]
    pub fn diagnostics(self, focus_range_m: f32) -> HologramDiagnostics {
        let lambda = self.wavelength_m();
        let alpha = self.mode.phase_multiplier();
        let r = f64::from(focus_range_m.max(0.05));
        let d = f64::from(self.aperture_width_m.min(self.aperture_height_m).max(0.05));
        let pitch = f64::from(self.dx_m().max(self.dz_m()));
        let nyquist = lambda / (2.0 * alpha);
        let sampling_ratio = pitch / nyquist;

        let half_d = 0.5 * d;
        let na = half_d / (half_d * half_d + r * r).sqrt();
        let rayleigh_dx = (lambda * r) / (alpha * d);
        let abbe_dx = lambda / (2.0 * alpha * na.max(1e-6));
        let rayleigh_dof_dy = (2.0 * lambda * (r / d) * (r / d)) / alpha;
        let fraunhofer = 2.0 * d * d / lambda;
        let sigma_phi = self.k_eff() * f64::from(self.position_jitter_m.max(0.0));
        let strehl = (-(sigma_phi * sigma_phi)).exp();

        HologramDiagnostics {
            wavelength_m: lambda as f32,
            pitch_m: pitch as f32,
            nyquist_pitch_m: nyquist as f32,
            sampling_ratio: sampling_ratio as f32,
            grating_lobe_warning: sampling_ratio > 1.000_1,
            rayleigh_dx_m: rayleigh_dx as f32,
            abbe_dx_m: abbe_dx as f32,
            rayleigh_dof_dy_m: rayleigh_dof_dy as f32,
            numerical_aperture: na as f32,
            fraunhofer_distance_m: fraunhofer as f32,
            fraunhofer_ratio: (r / fraunhofer) as f32,
            estimated_strehl: strehl as f32,
        }
    }
}

/// Explicit diffraction-limit, Nyquist sampling, and Strehl diagnostics exposed on every reconstruction.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HologramDiagnostics {
    /// Vacuum carrier wavelength $\lambda$ (meters).
    pub wavelength_m: f32,
    /// Worst-axis aperture sample spacing $\Delta p$ (meters).
    pub pitch_m: f32,
    /// Nyquist anti-aliasing sample pitch ($\lambda/2$ one-way, $\lambda/4$ two-way SAR).
    pub nyquist_pitch_m: f32,
    /// Sampling ratio $\Delta p / \Delta p_{\text{Nyquist}}$ (`<= 1.0` is grating-lobe-free).
    pub sampling_ratio: f32,
    /// `true` whenever spatial undersampling permits aliasing grating lobes.
    pub grating_lobe_warning: bool,
    /// Rayleigh cross-range diffraction limit $\Delta x_{\text{Ray}} = \lambda R / (\alpha D)$ (meters).
    pub rayleigh_dx_m: f32,
    /// Wide-angle Abbe diffraction limit $\lambda / (2 \alpha \, \mathrm{NA})$ (meters).
    pub abbe_dx_m: f32,
    /// Rayleigh axial depth of focus $\Delta y_{\text{Ray}} = 2 \lambda (R/D)^2 / \alpha$ (meters).
    pub rayleigh_dof_dy_m: f32,
    /// Geometric numerical aperture $\mathrm{NA} = \sin\theta_{\max}$.
    pub numerical_aperture: f32,
    /// Far-field Fraunhofer boundary $2 D^2 / \lambda$ (meters).
    pub fraunhofer_distance_m: f32,
    /// Ratio $R / R_{\text{Fraunhofer}}$ (`< 1` indicates true near-field spherical wavefront curvature).
    pub fraunhofer_ratio: f32,
    /// Ruze phase-jitter Strehl ratio $\exp(-(k_{\text{eff}}\sigma_p)^2)$.
    pub estimated_strehl: f32,
}

/// Measured or simulated complex 2D planar cross-correlation hologram $H(x, z)$.
#[derive(Debug, Clone)]
pub struct PlanarHologram {
    /// Provenance badge (`Synthetic`, `Replay`, or `Live`).
    pub source: SourceKind,
    /// Aperture & physical configuration.
    pub config: HologramGridConfig,
    /// Horizontal (`X`) scan coordinates in meters (length `config.nx`).
    pub xs: Vec<f32>,
    /// Vertical (`Z`) scan coordinates in meters (length `config.nz`).
    pub zs: Vec<f32>,
    /// Background-subtracted complex hologram samples `[iz * nx + ix]`.
    pub samples: Vec<Complex32>,
    /// Ratio of unreferenced single-antenna time-average coherence to cross-correlated coherence.
    /// Small (`< 0.1`) under free-running router LO phase, proving why the REF antenna is required.
    pub unreferenced_coherence: f32,
}

impl PlanarHologram {
    /// Convert planar grid samples into arbitrary 3D `HologramSample` records for TDBP.
    #[must_use]
    pub fn to_3d_samples(&self) -> Vec<HologramSample> {
        let nx = self.config.nx;
        let nz = self.config.nz;
        let mut out = Vec::with_capacity(nx * nz);
        for (iz, &z) in self.zs.iter().enumerate() {
            let wz = window_weight(self.config.window, iz, nz);
            for (ix, &x) in self.xs.iter().enumerate() {
                let wx = window_weight(self.config.window, ix, nx);
                out.push(HologramSample {
                    pos: Vec3::new(x, self.config.scan_y_m, z),
                    weight: wx * wz,
                    value: self.samples[iz * nx + ix],
                });
            }
        }
        out
    }
}

/// Reconstructed 2D reflectivity slice $|\hat{U}(x, z; y_0)|^2$ with honest physical diagnostics.
#[derive(Debug, Clone)]
pub struct HologramReconstruction {
    /// Mandatory provenance badge.
    pub source: SourceKind,
    /// Reconstruction solver identifier (`"ASM-2D"` or `"TDBP-3D"`).
    pub solver_name: &'static str,
    /// Propagation distance $R = y_{\text{target}} - y_{\text{scan}}$ (meters).
    pub focus_range_m: f32,
    /// World `Y` coordinate of the reconstructed focal slice (meters).
    pub target_y_m: f32,
    /// Whether dielectric-slab k-space phase compensation was enabled.
    pub slab_compensated: bool,
    /// Explicit Rayleigh, Abbe, Nyquist, Fraunhofer, and Strehl bounds.
    pub diagnostics: HologramDiagnostics,
    /// Grid columns (`X`).
    pub nx: usize,
    /// Grid rows (`Z`).
    pub nz: usize,
    /// World `X` coordinates of each column (meters).
    pub xs: Vec<f32>,
    /// World `Z` coordinates of each row (meters).
    pub zs: Vec<f32>,
    /// Linear reconstructed field intensity $|\hat{U}|^2$ (`nz * nx`).
    pub intensity: Vec<f32>,
    /// Relative reflectivity in `dB rel. peak` (`[-35.0, 0.0]`, never fabricated absolute RCS).
    pub db_rel_peak: Vec<f32>,
    /// Peak linear intensity on the slice.
    pub peak_intensity: f32,
    /// Mean linear intensity across the slice (speckle floor baseline).
    pub mean_intensity: f32,
    /// Peak-to-mean contrast ratio in dB (`10 log10(peak / mean)`).
    pub peak_to_mean_db: f32,
    /// Rayleigh-speckle CFAR threshold in dB.
    pub cfar_threshold_db: f32,
    /// `true` iff `peak_to_mean_db >= cfar_threshold_db`.
    pub target_detected: bool,
    /// World `X` coordinate of the global intensity maximum (meters).
    pub peak_x_m: f32,
    /// World `Z` coordinate of the global intensity maximum (meters).
    pub peak_z_m: f32,
}

/// Axial horizontal cut (`X` vs. depth `Y`) exposing true physical depth-of-focus elongation.
#[derive(Debug, Clone)]
pub struct AxialFocusSlice {
    /// Depth range coordinates $R_j = y_j - y_{\text{scan}}$ (meters, length `ny`).
    pub ranges_m: Vec<f32>,
    /// Horizontal coordinates $x_i$ (meters, length `nx`).
    pub xs: Vec<f32>,
    /// Linear intensity grid `[iy * nx + ix]` along midline `z = center_z`.
    pub intensity: Vec<f32>,
    /// Range $R$ of the global axial focus peak (meters).
    pub best_range_m: f32,
    /// Peak intensity across the axial cut.
    pub max_intensity: f32,
}

/// Summary report produced by the 6-gate physics verification suite (`seefi holo-verify`).
#[derive(Debug, Clone)]
pub struct HolographyVerifyReport {
    /// Gate 1: Cross-correlation phase RMSE vs. ideal noiseless field (rad).
    pub gate1_phase_rmse_rad: f32,
    /// Gate 1: Single-antenna unreferenced coherence ratio (`< 0.1` under free-running LO).
    pub gate1_unref_coherence: f32,
    /// Gate 2: Saddle dip (dB) between two points separated by `1.25 * Rayleigh_dx`.
    pub gate2_resolved_dip_db: f32,
    /// Gate 2: Number of resolved peaks when separated by `0.50 * Rayleigh_dx` (must be `1`).
    pub gate2_subrayleigh_peaks: usize,
    /// Gate 3: Peak coordinate agreement between ASM and TDBP (meters) at 2.437 & 5.800 GHz.
    pub gate3_peak_diff_24_m: f32,
    /// Gate 3: Peak coordinate agreement between ASM and TDBP (meters) at 5.800 GHz.
    pub gate3_peak_diff_58_m: f32,
    /// Gate 3: Relative FWHM difference between ASM and TDBP (`0.0..1.0`).
    pub gate3_fwhm_rel_diff: f32,
    /// Gate 4: Observed grating-lobe angle error vs. exact `arcsin(lambda / dp)` (degrees).
    pub gate4_grating_angle_err_deg: f32,
    /// Gate 5: Null-scene ($H_0$) peak-to-mean speckle ratio (dB, must stay below CFAR).
    pub gate5_null_peak_to_mean_db: f32,
    /// Gate 6: Free-space apparent depth shift behind 200 mm concrete slab (meters).
    pub gate6_free_space_shift_m: f32,
    /// Gate 6: Compensated depth error behind 200 mm concrete slab (meters).
    pub gate6_compensated_err_m: f32,
    /// Gate 6: Peak intensity Strehl boost factor from slab phase compensation.
    pub gate6_strehl_gain: f32,
}

/// In-place radix-2 Cooley–Tukey 1D FFT (`inverse = false` uses `-j`, `inverse = true` uses `+j` and scales by `1/N`).
pub fn fft1d_inplace(buf: &mut [Complex32], inverse: bool) -> Result<(), CoreError> {
    let n = buf.len();
    if n == 0 || !n.is_power_of_two() {
        return Err(CoreError::Render(format!(
            "FFT length must be a non-zero power of two, got {n}"
        )));
    }
    let mut work: Vec<Complex64> = buf
        .iter()
        .map(|c| Complex64::new(f64::from(c.re), f64::from(c.im)))
        .collect();
    fft1d_f64_inplace(&mut work, inverse);
    for (dst, src) in buf.iter_mut().zip(work.iter()) {
        *dst = Complex32::new(src.re as f32, src.im as f32);
    }
    Ok(())
}

/// In-place radix-2 Cooley–Tukey 2D FFT on a row-major `ny * nx` complex grid.
pub fn fft2d_inplace(
    grid: &mut [Complex32],
    nx: usize,
    ny: usize,
    inverse: bool,
) -> Result<(), CoreError> {
    if nx == 0 || ny == 0 || !nx.is_power_of_two() || !ny.is_power_of_two() {
        return Err(CoreError::Render(format!(
            "2D FFT dimensions must be powers of two, got {nx}x{ny}"
        )));
    }
    if grid.len() != nx.saturating_mul(ny) {
        return Err(CoreError::Render(format!(
            "2D FFT buffer length {} does not match {nx}x{ny}",
            grid.len()
        )));
    }
    let mut work: Vec<Complex64> = grid
        .iter()
        .map(|c| Complex64::new(f64::from(c.re), f64::from(c.im)))
        .collect();
    fft2d_f64_inplace(&mut work, nx, ny, inverse);
    for (dst, src) in grid.iter_mut().zip(work.iter()) {
        *dst = Complex32::new(src.re as f32, src.im as f32);
    }
    Ok(())
}

pub(crate) fn fft1d_f64_inplace(buf: &mut [Complex64], inverse: bool) {
    let n = buf.len();
    if n <= 1 {
        return;
    }
    // Bit-reversal permutation
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            buf.swap(i, j);
        }
    }

    let sign = if inverse { 1.0 } else { -1.0 };
    let mut len = 2usize;
    while len <= n {
        let half = len >> 1;
        let ang = sign * TAU / (len as f64);
        let wlen = Complex64::new(ang.cos(), ang.sin());
        let mut i = 0usize;
        while i < n {
            let mut w = Complex64::new(1.0, 0.0);
            for k in 0..half {
                let u = buf[i + k];
                let v = buf[i + k + half].mul(w);
                buf[i + k] = u.add(v);
                buf[i + k + half] = u.sub(v);
                w = w.mul(wlen);
            }
            i += len;
        }
        len <<= 1;
    }

    if inverse {
        let inv_n = 1.0 / (n as f64);
        for c in buf.iter_mut() {
            c.re *= inv_n;
            c.im *= inv_n;
        }
    }
}

fn fft2d_f64_inplace(grid: &mut [Complex64], nx: usize, ny: usize, inverse: bool) {
    // Transform rows
    for iy in 0..ny {
        let start = iy * nx;
        fft1d_f64_inplace(&mut grid[start..start + nx], inverse);
    }
    // Transform columns
    let mut col = vec![Complex64::ZERO; ny];
    for ix in 0..nx {
        for iy in 0..ny {
            col[iy] = grid[iy * nx + ix];
        }
        fft1d_f64_inplace(&mut col, inverse);
        for iy in 0..ny {
            grid[iy * nx + ix] = col[iy];
        }
    }
}

/// Exact geometric-optics Snell ray solver through a planar dielectric slab of thickness `d` and index `n`.
///
/// Solves $(R - d)\tan\theta_0 + d\tan\theta_1 = r_\perp$ with $\sin\theta_1 = \sin\theta_0 / n$
/// via damped Newton iterations, returning `(optical_path_m, slab_path_m, air_path_m)`.
#[must_use]
pub fn solve_snell_optical_path(
    r_perp: f64,
    total_range_m: f64,
    slab: DielectricSlabModel,
) -> (f64, f64, f64) {
    let d = f64::from(slab.thickness_m.max(0.0)).min(total_range_m.max(0.0));
    let l_air = (total_range_m - d).max(0.0);
    let n = slab.refractive_index();
    if d <= 1e-6 || n <= 1.000_1 {
        let dist = r_perp.hypot(total_range_m);
        return (dist, 0.0, dist);
    }
    if r_perp <= 1e-9 {
        return (l_air + n * d, d, l_air);
    }

    // Initial guess from paraxial equivalent range L_eff = l_air + d / n
    let l_eff = (l_air + d / n).max(1e-6);
    let mut s = (r_perp / r_perp.hypot(l_eff)).clamp(0.0, 0.995);
    let n2 = n * n;

    for _ in 0..8 {
        let c0 = (1.0 - s * s).max(1e-9).sqrt();
        let c1_n = (n2 - s * s).max(1e-9).sqrt();
        let f = l_air * (s / c0) + d * (s / c1_n) - r_perp;
        if f.abs() < 1e-10 {
            break;
        }
        let df = l_air / (c0 * c0 * c0) + d * n2 / (c1_n * c1_n * c1_n);
        s = (s - f / df.max(1e-9)).clamp(0.0, 0.999);
    }

    let c0 = (1.0 - s * s).max(1e-9).sqrt();
    let sin_t1 = s / n;
    let c1 = (1.0 - sin_t1 * sin_t1).max(1e-9).sqrt();
    let path_air = l_air / c0;
    let path_slab = d / c1;
    let optical_path = path_air + n * path_slab;
    (optical_path, path_slab, path_air)
}

/// Canonical behind-wall `0.80 m` metallic calibration cross (non-human aluminum test target).
///
/// Positioned at `Y = target_y_m` (`+0.75 m`, behind the `Y = 0.0 m` interior drywall partition),
/// centered at `(0.0, target_y_m, center_z_m)` with dense coherent Huygens scatterers along both arms.
#[must_use]
pub fn canonical_metallic_cross(target_y_m: f32, center_z_m: f32) -> Vec<PointScatterer> {
    let mut pts = Vec::new();
    let half_arm = 0.36_f32;
    let step = 0.036_f32;
    let n_half = (half_arm / step).round() as i32;

    // Horizontal bar (double thickness for metallic strip contrast)
    for ix in -n_half..=n_half {
        let x = (ix as f32) * step;
        pts.push(PointScatterer {
            pos: Vec3::new(x, target_y_m, center_z_m),
            amplitude: 1.0,
            phase_rad: 0.0,
        });
    }
    // Vertical bar (skip center to avoid double weight)
    for iz in -n_half..=n_half {
        if iz == 0 {
            continue;
        }
        let z = center_z_m + (iz as f32) * step;
        pts.push(PointScatterer {
            pos: Vec3::new(0.0, target_y_m, z),
            amplitude: 1.0,
            phase_rad: 0.0,
        });
    }
    pts
}

/// Deterministic two-antenna cross-correlation hologram forward simulator.
///
/// Synthesizes simultaneous `E_scan(p_k, n)` and `E_ref(n)` streams under:
/// - Independent per-sample free-running router LO phase $\phi_{\text{TX}}[n] \sim \mathcal{U}[-\pi, \pi)$
/// - Random unit-energy QPSK/OFDM modulation symbols $u[n]$
/// - Exact spherical-wave (or Snell-refracted dielectric-slab) propagation from every scatterer
/// - Independent complex circular Gaussian thermal noise `n_scan`, `n_ref`
///
/// Evaluates $H(\mathbf{p}_k) = \frac{1}{N_s} \sum_{n=0}^{N_s-1} E_{\text{scan}}(\mathbf{p}_k, n) E_{\text{ref}}^*(n)$
/// and returns both the background-subtracted hologram and the unreferenced single-antenna
/// coherence ratio (proving why the stationary reference antenna is physically indispensable).
pub fn simulate_cross_correlation_hologram(
    config: HologramGridConfig,
    scatterers: &[PointScatterer],
    n_time_samples: usize,
    noise_sigma: f32,
    seed: u64,
) -> Result<PlanarHologram, CoreError> {
    if config.nx < 4 || config.nz < 4 {
        return Err(CoreError::Render(
            "hologram aperture grid must be at least 4x4".to_owned(),
        ));
    }
    let n_s = n_time_samples.max(1);
    let xs = linspace(
        -0.5 * config.aperture_width_m,
        0.5 * config.aperture_width_m,
        config.nx,
    );
    let zs = linspace(
        config.center_z_m - 0.5 * config.aperture_height_m,
        config.center_z_m + 0.5 * config.aperture_height_m,
        config.nz,
    );

    let k_eff = config.k_eff();
    let alpha_wall = config
        .slab
        .map_or(0.0, DielectricSlabModel::attenuation_nepers_per_m);

    // Precompute deterministic free-running router carrier waveform s_tx[n] = u[n] * exp(j * phi_tx[n])
    // (unit modulus per sample so <|s_tx|^2> = 1.0 exactly)
    let mut rng = SplitMix64::new(seed);
    let mut tx_wave = Vec::with_capacity(n_s);
    for _ in 0..n_s {
        let phi = (rng.next_f64() * 2.0 - 1.0) * PI;
        let qpsk_quad = (rng.next_u64() & 3) as f64;
        let qpsk_ang = qpsk_quad * (PI * 0.5) + PI * 0.25;
        let total = phi + qpsk_ang;
        tx_wave.push(Complex64::new(total.cos(), total.sin()));
    }

    // Reference antenna direct field E_ref0 (normalized unit amplitude with constant geometric phase)
    let d_ref = f64::from((config.ref_pos - config.tx_pos).len().max(0.1));
    let ref_phase = -k_eff * d_ref;
    let e_ref0 = Complex64::new(ref_phase.cos(), ref_phase.sin());

    let mut samples = vec![Complex32::ZERO; config.nx * config.nz];
    let mut sum_corr_mag = 0.0_f64;
    let mut sum_unref_mag = 0.0_f64;
    let sigma = f64::from(noise_sigma.max(0.0));
    let inv_ns = 1.0 / (n_s as f64);

    // Normalize scatterer energy mildly so SNR is invariant to scatterer sampling density
    let norm_amp = if scatterers.is_empty() {
        1.0
    } else {
        1.0 / (scatterers.len() as f64).sqrt()
    };

    for (iz, &z) in zs.iter().enumerate() {
        for (ix, &x) in xs.iter().enumerate() {
            // Exact coherent scattered field at scan probe p_k
            let mut e_scat = Complex64::ZERO;
            for sc in scatterers {
                let dx = f64::from(x - sc.pos.x);
                let dz = f64::from(z - sc.pos.z);
                let dy = f64::from((sc.pos.y - config.scan_y_m).abs());
                let r_perp = dx.hypot(dz);

                let (opt_path, geom_dist, atten) = if let Some(slab) = config.slab {
                    let y_lo = config.scan_y_m.min(sc.pos.y);
                    let y_hi = config.scan_y_m.max(sc.pos.y);
                    if slab.center_y_m > y_lo && slab.center_y_m < y_hi {
                        let (op, p_slab, p_air) = solve_snell_optical_path(r_perp, dy, slab);
                        let n = slab.refractive_index();
                        let r0 = (n - 1.0) / (n + 1.0);
                        let t_amp = 1.0 - r0 * r0;
                        let loss = t_amp * (-alpha_wall * p_slab).exp();
                        (op, (p_air + p_slab).max(0.1), loss)
                    } else {
                        let dist = r_perp.hypot(dy).max(0.1);
                        (dist, dist, 1.0)
                    }
                } else {
                    let dist = r_perp.hypot(dy).max(0.1);
                    (dist, dist, 1.0)
                };

                let amp = f64::from(sc.amplitude) * norm_amp * atten / geom_dist;
                let phase = f64::from(sc.phase_rad) - k_eff * opt_path;
                e_scat.re += amp * phase.cos();
                e_scat.im += amp * phase.sin();
            }

            // Evaluate exact two-antenna time-averaged cross-correlation over n_s samples
            // (for noise_sigma == 0, E_ref0^* cancels the constant reference phase analytically
            // while still summing over the random tx_wave[n] to verify Gate 1 explicitly!)
            let mut acc_corr = Complex64::ZERO;
            let mut acc_unref = Complex64::ZERO;
            for &s_tx in &tx_wave {
                let sig_scan = e_scat.mul(s_tx);
                let sig_ref = e_ref0.mul(s_tx);
                let (e_scan_n, e_ref_n) = if sigma > 0.0 {
                    let n_sc = rng.next_complex_gaussian(sigma);
                    let n_rf = rng.next_complex_gaussian(sigma);
                    (sig_scan.add(n_sc), sig_ref.add(n_rf))
                } else {
                    (sig_scan, sig_ref)
                };
                // Cross-correlation E_scan * E_ref^* (plus remove known constant e_ref0^* phase
                // so reconstructed hologram phase matches direct coherent field for Gate 1 check)
                let prod = e_scan_n.mul(Complex64::new(e_ref_n.re, -e_ref_n.im));
                acc_corr = acc_corr.add(prod);
                acc_unref = acc_unref.add(e_scan_n);
            }

            // Undo the single global constant phase of stationary reference antenna e_ref0^*
            let corr_unrot = Complex64::new(acc_corr.re * inv_ns, acc_corr.im * inv_ns).mul(e_ref0);
            let unref = Complex64::new(acc_unref.re * inv_ns, acc_unref.im * inv_ns);

            sum_corr_mag += corr_unrot.re.hypot(corr_unrot.im);
            sum_unref_mag += unref.re.hypot(unref.im);
            samples[iz * config.nx + ix] =
                Complex32::new(corr_unrot.re as f32, corr_unrot.im as f32);
        }
    }

    let unreferenced_coherence = if sum_corr_mag > 1e-12 {
        (sum_unref_mag / sum_corr_mag) as f32
    } else {
        0.0
    };

    Ok(PlanarHologram {
        source: SourceKind::Synthetic,
        config,
        xs,
        zs,
        samples,
        unreferenced_coherence,
    })
}

/// Solver A: Band-Limited Angular Spectrum Method (Matsushima & Shimobaba 2009) backpropagation.
///
/// Backpropagates a planar hologram by propagation distance `focus_range_m > 0` (`target_y = scan_y + focus_range_m`),
/// with optional exact k-space dielectric-slab phase compensation when `compensate_slab` is `true`
/// and `hologram.config.slab` is `Some(...)`.
pub fn reconstruct_asm_2d(
    hologram: &PlanarHologram,
    focus_range_m: f32,
    compensate_slab: bool,
) -> Result<HologramReconstruction, CoreError> {
    if !focus_range_m.is_finite() || focus_range_m <= 0.05 {
        return Err(CoreError::Render(
            "focus_range_m must be finite and > 0.05 m".to_owned(),
        ));
    }
    let cfg = hologram.config;
    let nx = cfg.nx;
    let nz = cfg.nz;
    if nx < 4 || nz < 4 || hologram.samples.len() != nx.saturating_mul(nz) {
        return Err(CoreError::Render(
            "hologram sample buffer length does not match nx * nz".to_owned(),
        ));
    }
    let pad_x = (nx * 2).next_power_of_two();
    let pad_z = (nz * 2).next_power_of_two();
    let off_x = (pad_x - nx) / 2;
    let off_z = (pad_z - nz) / 2;

    // 1. Copy apodized hologram into zero-padded power-of-two buffer
    let mut spectrum = vec![Complex64::ZERO; pad_x * pad_z];
    for iz in 0..nz {
        let wz = f64::from(window_weight(cfg.window, iz, nz));
        for ix in 0..nx {
            let wx = f64::from(window_weight(cfg.window, ix, nx));
            let w = wx * wz;
            let s = hologram.samples[iz * nx + ix];
            spectrum[(iz + off_z) * pad_x + (ix + off_x)] =
                Complex64::new(f64::from(s.re) * w, f64::from(s.im) * w);
        }
    }

    // 2. Forward 2D FFT into spatial-frequency (k_x, k_z) plane
    fft2d_f64_inplace(&mut spectrum, pad_x, pad_z, false);

    // 3. Apply Band-Limited Angular Spectrum backpropagation kernel G_ASM(k_x, k_z; R)
    let dx = f64::from(cfg.dx_m());
    let dz = f64::from(cfg.dz_m());
    let lx_pad = (pad_x as f64) * dx;
    let lz_pad = (pad_z as f64) * dz;
    let dkx = TAU / lx_pad;
    let dkz = TAU / lz_pad;
    let k0 = cfg.k_eff();
    let k0_sq = k0 * k0;
    let r = f64::from(focus_range_m);

    // Matsushima-Shimobaba band-limiting cutoffs eliminating circular wrap-around aliasing
    let kx_lim = k0 / ((2.0 * r / lx_pad).powi(2) + 1.0).sqrt();
    let kz_lim = k0 / ((2.0 * r / lz_pad).powi(2) + 1.0).sqrt();

    // Apply slab compensation ONLY when focus slice lies behind the dielectric wall
    let target_y_m = cfg.scan_y_m + focus_range_m;
    let active_slab = if compensate_slab {
        cfg.slab
            .filter(|s| s.center_y_m > cfg.scan_y_m && s.center_y_m < target_y_m)
    } else {
        None
    };

    for iz in 0..pad_z {
        let sz = if iz <= pad_z / 2 {
            iz as f64
        } else {
            (iz as f64) - (pad_z as f64)
        };
        let kz = sz * dkz;
        let kz2 = kz * kz;
        let row = iz * pad_x;

        for ix in 0..pad_x {
            let sx = if ix <= pad_x / 2 {
                ix as f64
            } else {
                (ix as f64) - (pad_x as f64)
            };
            let kx = sx * dkx;
            let k_perp_sq = kx * kx + kz2;

            if kx.abs() > kx_lim || kz.abs() > kz_lim || k_perp_sq >= k0_sq {
                spectrum[row + ix] = Complex64::ZERO;
                continue;
            }

            let ky_air = (k0_sq - k_perp_sq).sqrt();
            let phase = if let Some(slab) = active_slab {
                let d_slab = f64::from(slab.thickness_m.max(0.0)).min(r);
                let n = slab.refractive_index();
                let k_wall_sq = (n * k0) * (n * k0);
                let ky_wall = (k_wall_sq - k_perp_sq).max(0.0).sqrt();
                (r - d_slab) * ky_air + d_slab * ky_wall
            } else {
                r * ky_air
            };

            let kernel = Complex64::new(phase.cos(), phase.sin());
            spectrum[row + ix] = spectrum[row + ix].mul(kernel);
        }
    }

    // 4. Inverse 2D FFT back to spatial target plane
    fft2d_f64_inplace(&mut spectrum, pad_x, pad_z, true);

    // 5. Extract centered nx x nz intensity slice & compute honest contrast metrics
    let mut intensity = vec![0.0_f32; nx * nz];
    for iz in 0..nz {
        for ix in 0..nx {
            let c = spectrum[(iz + off_z) * pad_x + (ix + off_x)];
            intensity[iz * nx + ix] = (c.re * c.re + c.im * c.im) as f32;
        }
    }

    Ok(finalize_reconstruction(
        hologram.source,
        "ASM-2D",
        cfg,
        focus_range_m,
        active_slab.is_some(),
        hologram.xs.clone(),
        hologram.zs.clone(),
        intensity,
    ))
}

/// Solver B: Exact 3D Matched-Filter Time-Domain Backprojection (TDBP) onto a target `(X, Z)` slice.
///
/// Works on arbitrary non-uniform or curved 3D probe trajectories (`&[HologramSample]`), evaluating
/// $\hat{U}(\mathbf{r}) = \frac{1}{\sum_k w_k} \sum_k w_k H(\mathbf{p}_k) \exp(+j k_{\text{eff}} \|\mathbf{r} - \mathbf{p}_k\|_2)$.
pub fn reconstruct_backprojection(
    source: SourceKind,
    config: HologramGridConfig,
    samples: &[HologramSample],
    target_y_m: f32,
    xs: &[f32],
    zs: &[f32],
) -> Result<HologramReconstruction, CoreError> {
    if samples.is_empty() || xs.is_empty() || zs.is_empty() {
        return Err(CoreError::Render(
            "TDBP requires non-empty samples and reconstruction grid".to_owned(),
        ));
    }
    let nx = xs.len();
    let nz = zs.len();
    let k_eff = config.k_eff() as f32;
    let w_sum: f32 = samples
        .iter()
        .map(|s| s.weight.abs())
        .sum::<f32>()
        .max(1e-6);
    let inv_w = 1.0 / w_sum;

    let mut intensity = vec![0.0_f32; nx * nz];
    for (iz, &z) in zs.iter().enumerate() {
        for (ix, &x) in xs.iter().enumerate() {
            let mut acc_re = 0.0_f32;
            let mut acc_im = 0.0_f32;
            for s in samples {
                let dx = x - s.pos.x;
                let dy = target_y_m - s.pos.y;
                let dz = z - s.pos.z;
                let dist = (dx * dx + dy * dy + dz * dz).sqrt();
                let (sin_p, cos_p) = (k_eff * dist).sin_cos();
                let wr = s.value.re * s.weight;
                let wi = s.value.im * s.weight;
                acc_re += wr * cos_p - wi * sin_p;
                acc_im += wr * sin_p + wi * cos_p;
            }
            let nr = acc_re * inv_w;
            let ni = acc_im * inv_w;
            intensity[iz * nx + ix] = nr * nr + ni * ni;
        }
    }

    let focus_range_m = (target_y_m - config.scan_y_m).abs().max(0.05);
    Ok(finalize_reconstruction(
        source,
        "TDBP-3D",
        config,
        focus_range_m,
        false,
        xs.to_vec(),
        zs.to_vec(),
        intensity,
    ))
}

/// Evaluate 1D TDBP along a constant-range horizontal angular arc `theta_deg in [-75..+75]`
/// at range `range_m` and elevation `z_m` (used for Gate 4 grating-lobe angle verification).
#[must_use]
pub fn reconstruct_backprojection_arc(
    config: HologramGridConfig,
    samples: &[HologramSample],
    range_m: f32,
    z_m: f32,
    angles_deg: &[f32],
) -> Vec<f32> {
    let k_eff = config.k_eff() as f32;
    let w_sum: f32 = samples
        .iter()
        .map(|s| s.weight.abs())
        .sum::<f32>()
        .max(1e-6);
    let inv_w = 1.0 / w_sum;
    let mut out = Vec::with_capacity(angles_deg.len());

    for &ang_deg in angles_deg {
        let rad = ang_deg.to_radians();
        let tx = range_m * rad.sin();
        let ty = config.scan_y_m + range_m * rad.cos();
        let mut acc_re = 0.0_f32;
        let mut acc_im = 0.0_f32;
        for s in samples {
            let dx = tx - s.pos.x;
            let dy = ty - s.pos.y;
            let dz = z_m - s.pos.z;
            let dist = (dx * dx + dy * dy + dz * dz).sqrt();
            let (sin_p, cos_p) = (k_eff * dist).sin_cos();
            let wr = s.value.re * s.weight;
            let wi = s.value.im * s.weight;
            acc_re += wr * cos_p - wi * sin_p;
            acc_im += wr * sin_p + wi * cos_p;
        }
        let nr = acc_re * inv_w;
        let ni = acc_im * inv_w;
        out.push(nr * nr + ni * ni);
    }
    out
}

/// Compute a fast `X-Y` axial focusing sweep via ASM to reveal the elongated depth-of-focus cigar.
pub fn compute_axial_focus_slice(
    hologram: &PlanarHologram,
    range_min_m: f32,
    range_max_m: f32,
    n_depths: usize,
    compensate_slab: bool,
) -> Result<AxialFocusSlice, CoreError> {
    let ny = n_depths.max(3);
    let ranges_m = linspace(range_min_m, range_max_m, ny);
    let nx = hologram.config.nx;
    let nz = hologram.config.nz;
    let mid_z = nz / 2;

    let mut intensity = vec![0.0_f32; ny * nx];
    let mut best_range_m = ranges_m[0];
    let mut max_intensity = 0.0_f32;

    for (iy, &r) in ranges_m.iter().enumerate() {
        let recon = reconstruct_asm_2d(hologram, r, compensate_slab)?;
        for ix in 0..nx {
            // Average the two central rows when nz is even so a centered point hits symmetrically
            let v = if nz.is_multiple_of(2) && mid_z > 0 {
                0.5 * (recon.intensity[(mid_z - 1) * nx + ix] + recon.intensity[mid_z * nx + ix])
            } else {
                recon.intensity[mid_z * nx + ix]
            };
            intensity[iy * nx + ix] = v;
            if v > max_intensity {
                max_intensity = v;
                best_range_m = r;
            }
        }
    }

    Ok(AxialFocusSlice {
        ranges_m,
        xs: hologram.xs.clone(),
        intensity,
        best_range_m,
        max_intensity,
    })
}

/// Run the canonical `5.800 GHz` through-wall metallic-cross Wi-Fi holography scenario.
pub fn run_canonical_holography(
    focus_range_m: f32,
) -> Result<(PlanarHologram, HologramReconstruction, AxialFocusSlice), CoreError> {
    let cfg = HologramGridConfig::default();
    let target_y = cfg.scan_y_m + 2.00;
    let cross = canonical_metallic_cross(target_y, cfg.center_z_m);
    let holo = simulate_cross_correlation_hologram(cfg, &cross, 48, 0.025, 0x5EEF_6060)?;
    let recon = reconstruct_asm_2d(&holo, focus_range_m, true)?;
    let axial = compute_axial_focus_slice(&holo, 1.10, 2.90, 25, true)?;
    Ok((holo, recon, axial))
}

/// Run all 6 mandatory physics verification gates specified in Monograph #13 §6.3.
pub fn verify_holography_suite() -> Result<HolographyVerifyReport, CoreError> {
    // -------------------------------------------------------------------------
    // GATE 1: Free-Running LO & QPSK Cancellation via Two-Antenna Cross-Correlation
    // -------------------------------------------------------------------------
    let cfg1 = HologramGridConfig {
        freq_hz: 5_800_000_000.0,
        nx: 16,
        nz: 16,
        slab: None,
        window: ApertureWindow::Rectangular,
        ..HologramGridConfig::default()
    };
    let single_pt = [PointScatterer {
        pos: Vec3::new(0.12, cfg1.scan_y_m + 2.00, cfg1.center_z_m - 0.08),
        amplitude: 1.0,
        phase_rad: 0.0,
    }];
    let holo1 = simulate_cross_correlation_hologram(cfg1, &single_pt, 512, 0.0, 0x1111_2222)?;
    let k0_1 = cfg1.k_eff();
    let mut sq_phase_err = 0.0_f64;
    let mut n_pts = 0usize;
    for (iz, &z) in holo1.zs.iter().enumerate() {
        for (ix, &x) in holo1.xs.iter().enumerate() {
            let dist = f64::from(
                (Vec3::new(x, cfg1.scan_y_m, z) - single_pt[0].pos)
                    .len()
                    .max(0.1),
            );
            let ideal_phase = -k0_1 * dist;
            let ideal = Complex64::new(ideal_phase.cos(), ideal_phase.sin());
            let meas = holo1.samples[iz * cfg1.nx + ix];
            // Complex ratio meas * conj(ideal) gives wrapped phase error directly
            let ratio_re = f64::from(meas.re) * ideal.re + f64::from(meas.im) * ideal.im;
            let ratio_im = f64::from(meas.im) * ideal.re - f64::from(meas.re) * ideal.im;
            let dphi = ratio_im.atan2(ratio_re);
            sq_phase_err += dphi * dphi;
            n_pts += 1;
        }
    }
    let gate1_phase_rmse_rad = (sq_phase_err / (n_pts.max(1) as f64)).sqrt() as f32;
    let gate1_unref_coherence = holo1.unreferenced_coherence;
    if gate1_phase_rmse_rad >= 1e-3 || gate1_unref_coherence >= 0.10 {
        return Err(CoreError::Render(format!(
            "Gate 1 failed: phase_rmse={gate1_phase_rmse_rad:.6} rad, unref_coh={gate1_unref_coherence:.4}"
        )));
    }

    // -------------------------------------------------------------------------
    // GATE 2: Rayleigh Diffraction Resolution Limit (1.25x resolved vs. 0.50x merged)
    // -------------------------------------------------------------------------
    let cfg2 = HologramGridConfig {
        freq_hz: 5_800_000_000.0,
        nx: 64,
        nz: 64,
        window: ApertureWindow::Rectangular,
        slab: None,
        ..HologramGridConfig::default()
    };
    let diag2 = cfg2.diagnostics(2.00);
    // Use exact wide-angle Abbe diffraction limit lambda / (2 * NA) (accounts for non-paraxial
    // sin(theta) < tan(theta) at D/R = 0.75, where Abbe = 1.068 * paraxial Rayleigh)
    let dx_ray = diag2.abbe_dx_m;
    let ty2 = cfg2.scan_y_m + 2.00;

    // (a) Separated by 1.25 * Rayleigh_dx (quadrature phase = exact incoherent Rayleigh intensity)
    //     -> must resolve two distinct peaks with >= 3 dB saddle dip
    let sep_ok = 1.25 * dx_ray;
    let pair_ok = [
        PointScatterer {
            pos: Vec3::new(-0.5 * sep_ok, ty2, cfg2.center_z_m),
            amplitude: 1.0,
            phase_rad: 0.0,
        },
        PointScatterer {
            pos: Vec3::new(0.5 * sep_ok, ty2, cfg2.center_z_m),
            amplitude: 1.0,
            phase_rad: core::f32::consts::FRAC_PI_2,
        },
    ];
    let holo2a = simulate_cross_correlation_hologram(cfg2, &pair_ok, 16, 0.0, 0x2222_0001)?;
    let xs_fine = linspace(-0.32, 0.32, 129);
    let recon2a = reconstruct_backprojection(
        SourceKind::Synthetic,
        cfg2,
        &holo2a.to_3d_samples(),
        ty2,
        &xs_fine,
        &[cfg2.center_z_m],
    )?;
    let (peaks_a, saddle_dip_db) = analyze_1d_two_peaks(&recon2a.intensity);
    if peaks_a < 2 || saddle_dip_db < 3.0 {
        return Err(CoreError::Render(format!(
            "Gate 2a failed: expected >=2 peaks & >=3 dB dip at 1.25*Rayleigh, got peaks={peaks_a}, dip={saddle_dip_db:.2} dB"
        )));
    }

    // (b) Separated by 0.50 * Rayleigh_dx -> must merge into a single unresolved peak
    let sep_sub = 0.50 * dx_ray;
    let pair_sub = [
        PointScatterer {
            pos: Vec3::new(-0.5 * sep_sub, ty2, cfg2.center_z_m),
            amplitude: 1.0,
            phase_rad: 0.0,
        },
        PointScatterer {
            pos: Vec3::new(0.5 * sep_sub, ty2, cfg2.center_z_m),
            amplitude: 1.0,
            phase_rad: core::f32::consts::FRAC_PI_2,
        },
    ];
    let holo2b = simulate_cross_correlation_hologram(cfg2, &pair_sub, 16, 0.0, 0x2222_0002)?;
    let recon2b = reconstruct_backprojection(
        SourceKind::Synthetic,
        cfg2,
        &holo2b.to_3d_samples(),
        ty2,
        &xs_fine,
        &[cfg2.center_z_m],
    )?;
    let (gate2_subrayleigh_peaks, _) = analyze_1d_two_peaks(&recon2b.intensity);
    if gate2_subrayleigh_peaks != 1 {
        return Err(CoreError::Render(format!(
            "Gate 2b failed: expected 1 merged peak at 0.50*Rayleigh, got {gate2_subrayleigh_peaks}"
        )));
    }

    // -------------------------------------------------------------------------
    // GATE 3: ASM vs. TDBP Equivalence at both 2.437 GHz and 5.800 GHz
    // -------------------------------------------------------------------------
    let cfg3_24 = HologramGridConfig {
        slab: None,
        ..HologramGridConfig::wifi_2437_ghz()
    };
    let ty3 = cfg3_24.scan_y_m + 2.00;
    let pt3 = [PointScatterer {
        pos: Vec3::new(0.18, ty3, cfg3_24.center_z_m - 0.10),
        amplitude: 1.0,
        phase_rad: 0.0,
    }];
    let holo3_24 = simulate_cross_correlation_hologram(cfg3_24, &pt3, 16, 0.0, 0x3333_0024)?;
    let asm3_24 = reconstruct_asm_2d(&holo3_24, 2.00, false)?;
    let tdbp3_24 = reconstruct_backprojection(
        SourceKind::Synthetic,
        cfg3_24,
        &holo3_24.to_3d_samples(),
        ty3,
        &holo3_24.xs,
        &holo3_24.zs,
    )?;
    let gate3_peak_diff_24_m =
        (asm3_24.peak_x_m - tdbp3_24.peak_x_m).hypot(asm3_24.peak_z_m - tdbp3_24.peak_z_m);
    let fwhm_asm_24 = measure_slice_fwhm_x(&asm3_24);
    let fwhm_tdbp_24 = measure_slice_fwhm_x(&tdbp3_24);
    let gate3_fwhm_rel_diff = (fwhm_asm_24 - fwhm_tdbp_24).abs() / fwhm_tdbp_24.max(1e-4);

    let cfg3_58 = HologramGridConfig {
        slab: None,
        ..HologramGridConfig::default()
    };
    let holo3_58 = simulate_cross_correlation_hologram(cfg3_58, &pt3, 16, 0.0, 0x3333_0058)?;
    let asm3_58 = reconstruct_asm_2d(&holo3_58, 2.00, false)?;
    // Evaluate TDBP in a focused 21x21 patch around the ASM peak (fast & exact!)
    let tdbp_xs = linspace(asm3_58.peak_x_m - 0.20, asm3_58.peak_x_m + 0.20, 21);
    let tdbp_zs = linspace(asm3_58.peak_z_m - 0.20, asm3_58.peak_z_m + 0.20, 21);
    let tdbp3_58 = reconstruct_backprojection(
        SourceKind::Synthetic,
        cfg3_58,
        &holo3_58.to_3d_samples(),
        ty3,
        &tdbp_xs,
        &tdbp_zs,
    )?;
    let gate3_peak_diff_58_m =
        (asm3_58.peak_x_m - tdbp3_58.peak_x_m).hypot(asm3_58.peak_z_m - tdbp3_58.peak_z_m);

    if gate3_peak_diff_24_m >= cfg3_24.diagnostics(2.00).rayleigh_dx_m * 0.25
        || gate3_peak_diff_58_m >= cfg3_58.diagnostics(2.00).rayleigh_dx_m * 0.25
        || gate3_fwhm_rel_diff >= 0.10
    {
        return Err(CoreError::Render(format!(
            "Gate 3 failed: diff24={gate3_peak_diff_24_m:.4} m, diff58={gate3_peak_diff_58_m:.4} m, fwhm_rel={gate3_fwhm_rel_diff:.4}"
        )));
    }

    // -------------------------------------------------------------------------
    // GATE 4: Nyquist Grating-Lobe Aliasing Guard (dp = 1.2 * lambda, far-field arc)
    // -------------------------------------------------------------------------
    let lambda58 = cfg3_58.wavelength_m() as f32;
    let dp_alias = 1.20 * lambda58;
    let n_alias = 17usize;
    let span_alias = dp_alias * ((n_alias - 1) as f32);
    let r_far = 60.0_f32; // Strictly beyond Fraunhofer distance 2*D^2/lambda = 38.1 m
    let cfg4 = HologramGridConfig {
        freq_hz: 5_800_000_000.0,
        nx: n_alias,
        nz: 4,
        aperture_width_m: span_alias,
        aperture_height_m: dp_alias * 3.0,
        window: ApertureWindow::Rectangular,
        slab: None,
        ..HologramGridConfig::default()
    };
    let diag4 = cfg4.diagnostics(r_far);
    if !diag4.grating_lobe_warning {
        return Err(CoreError::Render(
            "Gate 4 failed: expected grating_lobe_warning == true for dp = 1.2 * lambda".to_owned(),
        ));
    }
    let pt4 = [PointScatterer {
        pos: Vec3::new(0.0, cfg4.scan_y_m + r_far, cfg4.center_z_m),
        amplitude: 1.0,
        phase_rad: 0.0,
    }];
    let holo4 = simulate_cross_correlation_hologram(cfg4, &pt4, 8, 0.0, 0x4444_0001)?;
    let arc_angles = linspace(35.0, 75.0, 161); // 0.25 deg resolution in grating lobe sector
    let arc_power = reconstruct_backprojection_arc(
        cfg4,
        &holo4.to_3d_samples(),
        r_far,
        cfg4.center_z_m,
        &arc_angles,
    );
    let mut best_idx = 0usize;
    let mut best_p = -1.0_f32;
    for (i, &p) in arc_power.iter().enumerate() {
        if p > best_p {
            best_p = p;
            best_idx = i;
        }
    }
    let observed_deg = arc_angles[best_idx];
    let predicted_deg = (lambda58 / dp_alias).asin().to_degrees();
    let gate4_grating_angle_err_deg = (observed_deg - predicted_deg).abs();
    if gate4_grating_angle_err_deg > 2.0 {
        return Err(CoreError::Render(format!(
            "Gate 4 failed: grating lobe observed at {observed_deg:.2} deg vs predicted {predicted_deg:.2} deg"
        )));
    }

    // -------------------------------------------------------------------------
    // GATE 5: Null-Scene (H0) Non-Hallucination Under Pure Complex Gaussian Noise
    // -------------------------------------------------------------------------
    let cfg5 = HologramGridConfig::default();
    let holo5 = simulate_cross_correlation_hologram(cfg5, &[], 64, 0.35, 0x5555_0000)?;
    let recon5 = reconstruct_asm_2d(&holo5, 2.00, true)?;
    if recon5.target_detected {
        return Err(CoreError::Render(format!(
            "Gate 5 failed: false target detection in pure-noise H0 scene (peak/mean={:.2} dB >= {:.2} dB)",
            recon5.peak_to_mean_db, recon5.cfar_threshold_db
        )));
    }

    // -------------------------------------------------------------------------
    // GATE 6: Dielectric Slab Snell Curvature Shift (200 mm Concrete, n = 2.289)
    // -------------------------------------------------------------------------
    // Use full Rectangular aperture (Fresnel number N_F = a^2/(lambda*R) = 5.44) so the
    // Li-Wolf low-Fresnel focal shift is negligible (< 1 cm) and the pure Snell slab shift
    // -d*(1 - 1/n) = -11.26 cm is isolated cleanly.
    let concrete = DielectricSlabModel::concrete_200mm_itu(0.0);
    let cfg6 = HologramGridConfig {
        freq_hz: 5_800_000_000.0,
        nx: 64,
        nz: 64,
        window: ApertureWindow::Rectangular,
        slab: Some(concrete),
        ..HologramGridConfig::default()
    };
    let ty6 = cfg6.scan_y_m + 2.00;
    let pt6 = [PointScatterer {
        pos: Vec3::new(0.0, ty6, cfg6.center_z_m),
        amplitude: 1.0,
        phase_rad: 0.0,
    }];
    let holo6 = simulate_cross_correlation_hologram(cfg6, &pt6, 16, 0.0, 0x6666_0001)?;
    let axial_free = compute_axial_focus_slice(&holo6, 1.72, 2.16, 45, false)?;
    let axial_comp = compute_axial_focus_slice(&holo6, 1.72, 2.16, 45, true)?;
    let recon_free_at_true = reconstruct_asm_2d(&holo6, 2.00, false)?;
    let recon_comp_at_true = reconstruct_asm_2d(&holo6, 2.00, true)?;

    // Differential Snell slab shift (isolating dielectric curvature shift from finite-N_F Li-Wolf shift)
    let gate6_free_space_shift_m = axial_free.best_range_m - axial_comp.best_range_m;
    let expected_shift_m = concrete.paraxial_apparent_shift_m(); // -0.1126 m
    let gate6_compensated_err_m = (axial_comp.best_range_m - 2.00).abs();
    // Strehl intensity boost at the true object depth R = 2.00 m
    let gate6_strehl_gain =
        recon_comp_at_true.peak_intensity / recon_free_at_true.peak_intensity.max(1e-12);

    if (gate6_free_space_shift_m - expected_shift_m).abs() > 0.015
        || gate6_compensated_err_m > 0.025
        || gate6_strehl_gain <= 1.25
    {
        return Err(CoreError::Render(format!(
            "Gate 6 failed: free_shift={gate6_free_space_shift_m:.4} m (expected {expected_shift_m:.4}), comp_err={gate6_compensated_err_m:.4} m, strehl_gain={gate6_strehl_gain:.3}"
        )));
    }

    Ok(HolographyVerifyReport {
        gate1_phase_rmse_rad,
        gate1_unref_coherence,
        gate2_resolved_dip_db: saddle_dip_db,
        gate2_subrayleigh_peaks,
        gate3_peak_diff_24_m,
        gate3_peak_diff_58_m,
        gate3_fwhm_rel_diff,
        gate4_grating_angle_err_deg,
        gate5_null_peak_to_mean_db: recon5.peak_to_mean_db,
        gate6_free_space_shift_m,
        gate6_compensated_err_m,
        gate6_strehl_gain,
    })
}

#[allow(clippy::too_many_arguments)]
fn finalize_reconstruction(
    source: SourceKind,
    solver_name: &'static str,
    config: HologramGridConfig,
    focus_range_m: f32,
    slab_compensated: bool,
    xs: Vec<f32>,
    zs: Vec<f32>,
    intensity: Vec<f32>,
) -> HologramReconstruction {
    let nx = xs.len();
    let nz = zs.len();
    let mut peak_intensity = 0.0_f32;
    let mut sum_intensity = 0.0_f64;
    let mut peak_ix = 0usize;
    let mut peak_iz = 0usize;

    for iz in 0..nz {
        for ix in 0..nx {
            let v = intensity[iz * nx + ix];
            sum_intensity += f64::from(v);
            if v > peak_intensity {
                peak_intensity = v;
                peak_ix = ix;
                peak_iz = iz;
            }
        }
    }

    let mean_intensity = (sum_intensity / (intensity.len().max(1) as f64)) as f32;
    let peak_to_mean_db = if mean_intensity > 1e-20 && peak_intensity > 1e-20 {
        10.0 * (peak_intensity / mean_intensity).log10()
    } else {
        0.0
    };
    let inv_peak = if peak_intensity > 1e-20 {
        1.0 / peak_intensity
    } else {
        0.0
    };
    let db_rel_peak = intensity
        .iter()
        .map(|&v| {
            let rel = (v * inv_peak).max(1e-4);
            (10.0 * rel.log10()).clamp(-35.0, 0.0)
        })
        .collect();

    HologramReconstruction {
        source,
        solver_name,
        focus_range_m,
        target_y_m: config.scan_y_m + focus_range_m,
        slab_compensated,
        diagnostics: config.diagnostics(focus_range_m),
        nx,
        nz,
        peak_x_m: xs.get(peak_ix).copied().unwrap_or(0.0),
        peak_z_m: zs.get(peak_iz).copied().unwrap_or(0.0),
        xs,
        zs,
        intensity,
        db_rel_peak,
        peak_intensity,
        mean_intensity,
        peak_to_mean_db,
        cfar_threshold_db: HOLOGRAM_CFAR_DB,
        target_detected: peak_to_mean_db >= HOLOGRAM_CFAR_DB,
    }
}

fn analyze_1d_two_peaks(profile: &[f32]) -> (usize, f32) {
    let max_v = profile.iter().copied().fold(0.0_f32, f32::max);
    if max_v <= 1e-20 || profile.len() < 3 {
        return (0, 0.0);
    }
    let thresh = max_v * 0.35;
    let mut peaks = Vec::new();
    for i in 1..(profile.len() - 1) {
        if profile[i] > thresh && profile[i] >= profile[i - 1] && profile[i] >= profile[i + 1] {
            peaks.push((i, profile[i]));
        }
    }
    if peaks.len() < 2 {
        return (peaks.len(), 0.0);
    }
    // Sort peaks by amplitude descending, inspect the two strongest distinct maxima
    peaks.sort_by(|a, b| b.1.total_cmp(&a.1));
    let (i0, v0) = peaks[0];
    let (i1, v1) = peaks[1];
    let lo = i0.min(i1);
    let hi = i0.max(i1);
    let mut valley = v0.min(v1);
    for &val in &profile[lo..=hi] {
        if val < valley {
            valley = val;
        }
    }
    let dip_db = 10.0 * (v0.min(v1) / valley.max(1e-12)).log10();
    (peaks.len(), dip_db)
}

fn measure_slice_fwhm_x(recon: &HologramReconstruction) -> f32 {
    if recon.nx < 3 || recon.nz == 0 {
        return 0.0;
    }
    // Locate row containing global maximum
    let mut peak_iz = 0usize;
    let mut peak_ix = 0usize;
    let mut peak_v = -1.0_f32;
    for iz in 0..recon.nz {
        for ix in 0..recon.nx {
            let v = recon.intensity[iz * recon.nx + ix];
            if v > peak_v {
                peak_v = v;
                peak_iz = iz;
                peak_ix = ix;
            }
        }
    }
    let half = 0.5 * peak_v;
    let row = &recon.intensity[peak_iz * recon.nx..(peak_iz + 1) * recon.nx];

    let mut left_x = recon.xs[peak_ix];
    for ix in (0..peak_ix).rev() {
        if row[ix] <= half {
            let frac = (half - row[ix]) / (row[ix + 1] - row[ix]).max(1e-12);
            left_x = recon.xs[ix] + frac * (recon.xs[ix + 1] - recon.xs[ix]);
            break;
        }
    }
    let mut right_x = recon.xs[peak_ix];
    for ix in (peak_ix + 1)..recon.nx {
        if row[ix] <= half {
            let frac = (half - row[ix]) / (row[ix - 1] - row[ix]).max(1e-12);
            right_x = recon.xs[ix] + frac * (recon.xs[ix - 1] - recon.xs[ix]);
            break;
        }
    }
    (right_x - left_x).abs()
}

#[inline]
fn window_weight(window: ApertureWindow, idx: usize, len: usize) -> f32 {
    match window {
        ApertureWindow::Rectangular => 1.0,
        ApertureWindow::Hann2D => {
            if len <= 1 {
                1.0
            } else {
                let u = (idx as f64) / ((len - 1) as f64);
                (0.5 * (1.0 - (TAU * u).cos())) as f32
            }
        }
    }
}

fn linspace(start: f32, end: f32, n: usize) -> Vec<f32> {
    if n <= 1 {
        return vec![start];
    }
    let step = (end - start) / ((n - 1) as f32);
    (0..n).map(|i| start + (i as f32) * step).collect()
}

/// Deterministic zero-dependency SplitMix64 PRNG for bit-exact synthetic fixtures.
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform float in `(0, 1)`.
    fn next_f64(&mut self) -> f64 {
        let bits = self.next_u64() >> 11;
        ((bits as f64) + 0.5) / ((1u64 << 53) as f64)
    }

    /// Circular complex Gaussian `N(0, sigma^2)` via Box–Muller transform.
    fn next_complex_gaussian(&mut self, sigma: f64) -> Complex64 {
        let u1 = self.next_f64().clamp(1e-12, 1.0 - 1e-12);
        let u2 = self.next_f64();
        let r = sigma * (-2.0 * u1.ln()).sqrt() * core::f64::consts::FRAC_1_SQRT_2;
        let theta = TAU * u2;
        Complex64::new(r * theta.cos(), r * theta.sin())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn fft2d_conserves_parseval_energy_and_roundtrips() {
        let nx = 32usize;
        let ny = 16usize;
        let mut orig = Vec::with_capacity(nx * ny);
        for iy in 0..ny {
            for ix in 0..nx {
                let ph = 0.37 * (ix as f32) - 0.51 * (iy as f32);
                orig.push(Complex32::from_polar(
                    1.0 + 0.2 * (ix as f32 / nx as f32),
                    ph,
                ));
            }
        }
        let energy_time: f64 = orig.iter().map(|c| f64::from(c.norm_sq())).sum();

        let mut buf = orig.clone();
        fft2d_inplace(&mut buf, nx, ny, false).unwrap();
        let energy_freq: f64 =
            buf.iter().map(|c| f64::from(c.norm_sq())).sum::<f64>() / ((nx * ny) as f64);
        assert!(
            ((energy_time - energy_freq) / energy_time).abs() < 1e-5,
            "Parseval mismatch: time={energy_time}, freq={energy_freq}"
        );

        fft2d_inplace(&mut buf, nx, ny, true).unwrap();
        let max_err = orig
            .iter()
            .zip(buf.iter())
            .map(|(a, b)| (*a - *b).norm())
            .fold(0.0_f32, f32::max);
        assert!(max_err < 1e-5, "FFT roundtrip error too large: {max_err}");
    }

    #[test]
    fn all_six_holography_verification_gates_pass() {
        let report = verify_holography_suite().unwrap();
        assert!(report.gate1_phase_rmse_rad < 1e-3);
        assert!(report.gate1_unref_coherence < 0.10);
        assert!(report.gate2_resolved_dip_db >= 3.0);
        assert_eq!(report.gate2_subrayleigh_peaks, 1);
        assert!(report.gate3_fwhm_rel_diff < 0.10);
        assert!(report.gate4_grating_angle_err_deg <= 2.0);
        assert!(report.gate5_null_peak_to_mean_db < HOLOGRAM_CFAR_DB);
        assert!((report.gate6_free_space_shift_m - (-0.1126)).abs() < 0.015);
        assert!(report.gate6_compensated_err_m <= 0.025);
        assert!(report.gate6_strehl_gain > 1.25);
    }

    #[test]
    fn canonical_behind_wall_metallic_cross_resolves_cleanly_and_is_deterministic() {
        let (_, r1, a1) = run_canonical_holography(2.00).unwrap();
        let (_, r2, _) = run_canonical_holography(2.00).unwrap();
        assert_eq!(r1.source, SourceKind::Synthetic);
        assert!(r1.target_detected);
        assert!(
            r1.peak_to_mean_db > 15.0,
            "got {:.2} dB",
            r1.peak_to_mean_db
        );
        assert!(!r1.diagnostics.grating_lobe_warning);
        assert!(
            (a1.best_range_m - 2.00).abs() <= 0.15,
            "best_range={}",
            a1.best_range_m
        );
        assert_eq!(r1.intensity, r2.intensity);
    }
}
