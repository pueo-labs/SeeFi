# 3D Spatial & Electromagnetic Physics Verification (SeeFi v0.4)

> **Epistemic Status:** All six 3D visualizations below are generated deterministically by `seefi-core` (`0` external crates, pure Rust, `#![forbid(unsafe_code)]`, zero GPU shaders, exact Reverse-Z `1/z` depth buffer) from explicit physical forward models (`SYNTHETIC`) and verified inverse solvers. **Synthetic fixtures are never evidence of a physical sensor or live room measurement.** None of these modes uses camera training, neural pose hallucination, or human-silhouette overlays.

Reproduce all six headless `1440 × 860` 3D renders and run every automated mathematical verification suite locally:

```sh
seefi rti-verify
seefi localize-verify
seefi holo-verify
seefi radar-verify
seefi track-verify
seefi verify-rti-stream
seefi verify-wifi-scan
seefi render-3d terrain     --out terrain-3d.png
seefi render-3d rti         --out rti-through-wall-3d.png
seefi render-3d emitters    --out emitters-3d.png
seefi render-3d fresnel     --out fresnel-wavefield-3d.png
seefi render-3d holography  --out holography-3d.png
seefi render-3d radar       --out passive-radar-3d.png
```

Or explore all **seven 2D + 3D modes** interactively with the clickable bottom dock, 360° mouse-drag orbit, `T` turntable auto-orbit, real-time `[` / `]` holographic depth focusing, `C` / `F` Mode 7 CAF/fixture controls, and live zero-hardware OS Wi-Fi scanning in `seefi-ui` (`winit` + `softbuffer`):

```sh
seefi-ui                    # Keys 1-7 or bottom dock switch 2D/3D modes
seefi-ui --mode radar       # Launch directly into Mode 7 Passive Bistatic Radar ([C]/[F] interactive)
seefi-ui --mode holography  # Launch directly into Mode 6 3D Wi-Fi Holography ([ / ] focuses depth)
seefi-ui --live-wifi        # Zero-hardware live OS Wi-Fi spectrum ([B] cycles 2.4/5/6 GHz)
```

---

## 1. Mode 2 — 3D Topographic Spectral Landscape (`Frequency × Time × Power`)

![SeeFi 3D topographic spectral landscape](assets/terrain-3d.png)

*README caption:* Peak-preserving `(Freq × Time × Power)` topography with carved unbridged gap canyons.

- **Physical Requirement:** Works immediately with **zero extra hardware** (`seefi-ui --live-wifi --mode terrain`), **any single SDR receiver** (`hackrf_sweep`), imported paired replay (`.seefi-meta.json`), or offline synthetic fixture.
- **Honest Geometry:** Every vertex height is an exact positive-peak reduced bin power measurement on `(Frequency, Time, Power)` — zero spatial room coordinates are invented from a single antenna.
- **Explicit Gap Canyon:** Acquisition gaps (`[10.00, 11.20 s)`) carve an unbridged sunken matte hatched canyon with glowing amber boundary rails rather than interpolating across missing sweeps.
- **Data-Driven Callouts:** Steady carrier (`2415.0 MHz`), exact frequency hop (`7.50 s`, `2437 → 2462 MHz`), wideband OFDM mesas (`2448 MHz`), `+5 dB` weak ridge (`2426 MHz`), and gap canyon annotations are derived directly from `WindowSummary::from_timeline`.

---

## 2. Mode 3 — 3D Through-Wall Radio Tomographic Imaging (RTI)

![SeeFi 3D through-wall Radio Tomographic Imaging room heatmap](assets/rti-through-wall-3d.png)

*README caption:* Wilson–Patwari Tikhonov-MAP across 12 ESP32 nodes / 66 links (`0.110 m` synthetic through-wall error with 26% dropped links, nominal uncertainty rings).

- **Physical Requirement:** A perimeter mesh of **`N = 8–12` low-cost Wi-Fi / ESP32 transceivers** (`M = 66` criss-crossing bidirectional links for $N = 12$, `29` punching through an interior `-3.2 dB` drywall partition). See [hardware-mesh-guide.md](hardware-mesh-guide.md) and [Foundations #11](foundations/11-radio-tomography-and-inverse-scattering.md) for wiring, theory, and pure-C ESP-NOW firmware.
- **Exact Inverse Solver ([rti.rs](../crates/seefi-core/src/rti.rs), [rti_ingest.rs](../crates/seefi-core/src/rti_ingest.rs)):** Implements Wilson–Patwari (IEEE TMC 2010) Tikhonov-regularized Gaussian-process tomography via the exact Representer Theorem dual formulation and pure-Rust `66 × 66` Cholesky factorization — plus **masked submatrix factorization $A_{\mathcal{O}\mathcal{O}}$** when real links drop out (preventing MNAR target erasure and honestly inflating posterior uncertainty):

$$\hat{\mathbf{x}} = \mathbf{C}\mathbf{W}^T\bigl(\mathbf{W}\mathbf{C}\mathbf{W}^T + \alpha\mathbf{I}_M\bigr)^{-1}\Delta\mathbf{y}, \qquad \operatorname{Var}(x_j \mid \Delta\mathbf{y}) = C_{j,j} - \mathbf{c}_j^T \mathbf{W}^T \mathbf{A}^{-1} \mathbf{W} \mathbf{c}_j$$

- **Verified Accuracy (`seefi rti-verify` & `seefi verify-rti-stream`):**
  - Dual-target through-wall reconstruction (`12` nodes, `66` links, `29` wall-crossing links): **worst-case localization error `0.110 m`**, including **Through-Wall Cloud #1** behind the interior drywall partition.
  - Streaming masked live ingestor under **26% dropped links (`49 / 66` online)**: still recovers both through-wall targets at **`0.110 m`** while strictly inflating posterior uncertainty on obscured voxels.
  - Null-room (`H0` measurement noise only): **`0` false hotspots** (never hallucinates motion or claims emptiness).

---

## 3. Mode 4 — 3D RF Emitter Localization (802.11mc FTM, 5-El KrakenSDR UCA MUSIC, DF LOB & Hyperbolic TDOA)

![SeeFi 3D emitter localization with FTM multilateration and 5-antenna KrakenSDR MUSIC AoA](assets/emitters-3d.png)

*README caption:* 802.11mc FTM (`0.156 m` error), ambiguity-free 5-element KrakenSDR UCA MUSIC (`0.74°`), DF triangulation, and hyperbolic TDOA (`7.7 cm`).

- **Physical Requirement:** Localizes **actively transmitting RF devices** (walking cell phones, APs, laptops, BLE beacons) through interior drywall using **`4` known FTM/RTT ranging anchors**, an **ambiguity-free odd 5-element phase-coherent KrakenSDR UCA** ($M = 5, R = 0.42\lambda$ — eliminating the $M = 4$ antipodal rank-1 ambiguity proved in [Foundations #12](foundations/12-array-signal-processing-music-esprit-and-ftm.md) Theorem 1.1), multi-station passive DF stations, or `4` synchronized passive TDOA receivers. For single-laptop walk-around surveys (`$0` extra hardware), `seefi walkaround-localize <CSV> --out map.png` solves log-distance multilateration with **Gudmundson correlated-shadowing Fisher covariance** ($d_{\text{corr}} = 1.5\text{ m}$) so clustered waypoints cannot falsely collapse the 95% confidence ellipse.
- **Exact Solvers ([localize.rs](../crates/seefi-core/src/localize.rs)):**
  1. **3D Weighted Gauss–Newton Multilateration** with Levenberg–Marquardt damping and closed-form Fisher covariance $\mathbf{\Sigma} = (\mathbf{J}^T \mathbf{W} \mathbf{J})^{-1}$, yielding exact rotated **3D 95% confidence ellipsoids** ($\chi^2_3(0.95) = 7.8147$).
  2. **Odd 5-Element KrakenSDR UCA Complex Hermitian MUSIC AoA** solved by lifting the `5 × 5` Hermitian sample covariance $\mathbf{R}$ into an exact `10 × 10` real-symmetric block matrix diagonalized via pure-Rust Jacobi eigensolver + 3-point parabolic sub-degree peak interpolation:

$$P_{\text{MUSIC}}(\theta) = \frac{1}{\|\mathbf{E}_N^H \mathbf{a}(\theta)\|_2^2}$$

  3. **Multi-Station Passive DF Bearing Triangulation (`solve_bearing_triangulation_2d`):** Nonlinear ML LOB intersection on wrapped circular residuals with exact 95% Fisher ellipse (honoring the 1970s Watson-Watt / 1993 Medellín DF triangulation heritage).
  4. **Synchronized Passive Hyperbolic TDOA Geolocation (`solve_tdoa_hyperbolic_2d`):** Levenberg–Marquardt hyperbolic solver with exact Sherman–Morrison correlated-reference inverse covariance $\mathbf{R}^{-1} = \sigma_d^{-2}(\mathbf{I} - \frac{1}{N}\mathbf{1}\mathbf{1}^T)$ and exact 95% CRLB ellipse.
- **Verified Accuracy (`seefi localize-verify`):**
  - 3D FTM multilateration across 3 active emitters (`5 GHz AP` behind drywall, `2.4 GHz Laptop/Handset`, `BLE Sensor`): **worst-case 3D position error `0.156 m`**.
  - 5-element KrakenSDR UCA MUSIC azimuth bearings: **worst-case bearing error `0.74°`** (zero ambiguity at `12.33°`), displayed as 3D amber bearing rays and in the top-right polar MUSIC rose.
  - 3-station Passive DF Bearing Triangulation (200 m urban block): **`2.52 m`** error inside `9.37 m` 95% Fisher ellipse.
  - 4-station Synchronized Passive Hyperbolic TDOA (`0.6 ns` jitter): **`0.077 m` (`7.7 cm`)** error inside `0.319 m` 95% Fisher ellipse.

---

## 4. Mode 5 — 3D Fresnel-Zone & Multipath Electromagnetic Wavefield

![SeeFi 3D Fresnel-zone and multipath EM wavefield visualizer](assets/fresnel-wavefield-3d.png)

*README caption:* Nested `2.437 GHz` Fresnel ellipsoids, Method-of-Images wall/ceiling/floor bounces, and bistatic phase-sensitivity fringes.

- **Physical Exactness ([fresnel.rs](../crates/seefi-core/src/fresnel.rs)):**
  - Exact prolate spheroid Fresnel-zone ellipsoids ($n = 1, 2, 3$) for `2.437 GHz` ($\lambda = 12.30\text{ cm}$, midpoint first-Fresnel radius $b_1 = 0.39\text{ m}$).
  - Exact **Method-of-Images** 3D specular reflection paths off the back wall (`+1.85 m`, `+6.2 ns`), ceiling (`+3.3 ns`), and floor (`+1.7 ns`).
  - Smooth pre-projected Gouraud floorplane standing-wave interference fringes weighted by exact bistatic CSI phase sensitivity $\|\nabla_{\mathbf{r}}(d_1 + d_2)\|/2$ — visually demonstrating why on-baseline tangential motion sits in a phase blind zone while off-axis radial motion produces peak Doppler shift.

---

## 5. Mode 6 — 3D Wi-Fi Holography & Synthetic Aperture Backprojection

![SeeFi 3D Wi-Fi holography and synthetic aperture backprojection](assets/holography-3d.png)

*README caption:* Two-antenna `5.800 GHz` holography, zero-dep `ASM-2D` + `TDBP-3D`, Snell slab compensation, and `[` / `]` depth focusing.

- **Physical Basis ([holography.rs](../crates/seefi-core/src/holography.rs), [13-rf-holography-sar-and-passive-bistatic-radar.md](foundations/13-rf-holography-sar-and-passive-bistatic-radar.md)):** Implements Holl & Reinhard (*Physical Review Letters*, 2017) two-antenna cross-correlation Wi-Fi holography at `5.800 GHz` ($\lambda = 5.17\text{ cm}$, `64 × 64` Nyquist-safe `1.50 × 1.50 m` aperture, $\Delta p = 2.38\text{ cm} < \lambda/2$) reconstructing a behind-wall metallic calibration cross through an ITU-R P.2040-3 interior drywall partition.
- **Dual Pure-Rust Solvers (Zero External FFT Crates):**
  1. **Band-Limited Angular Spectrum Method (ASM, Matsushima & Shimobaba 2009):** Zero-padded `128 × 128` pure-Rust radix-2 Cooley–Tukey 2D FFT with radiation-circle truncation and optional $k$-space dielectric-slab Snell phase compensation (`< 2 ms` per depth plane -> real-time `[` / `]` interactive depth focusing in `seefi-ui`!).
  2. **Exact 3D Matched-Filter Time-Domain Backprojection (TDBP):** Arbitrary-trajectory coherent matched filter supporting both one-way holography and two-way monostatic SAR.
- **All 6 Quantitative Verification Gates (`seefi holo-verify`):**
  - **Gate 1 (Free-Running LO Cancellation):** Two-antenna cross-correlation recovers ideal wavefront phase to **`0.00001 rad` RMSE**, while unreferenced single-antenna coherence collapses to `0.046`.
  - **Gate 2 (Abbe / Rayleigh Diffraction Limit):** Two scatterers at `1.25×` Abbe limit resolve with a **`3.9 dB`** saddle dip; at `0.50×` they merge into **`1`** peak (proving honest diffraction physics).
  - **Gate 3 (ASM vs. TDBP Equivalence):** **`0.0000 m`** peak agreement at both `2.437 GHz` and `5.800 GHz`; cross-range FWHM agrees within **`0.58%`**.
  - **Gate 4 (Nyquist Grating-Lobe Guard):** Undersampling at $\Delta p = 1.2\lambda$ triggers `grating_lobe_warning == true` and places the alias ghost within **`0.06°`** of exact $\arcsin(\lambda/\Delta p)$.
  - **Gate 5 (Null-Scene $H_0$ Non-Hallucination):** Pure complex Gaussian noise peaks at `7.4 dB` vs. `13.5 dB` Rayleigh-speckle CFAR (`0` false detections).
  - **Gate 6 (200 mm Concrete Snell Curvature Shift):** Exact Newton-solved Snell ray forward simulation produces `-12.0 cm` free-space apparent focal shift (theory `-11.3 cm`); $k$-space slab compensation restores focus within `2.0 cm` of `2.00 m` with `1.26×` Strehl intensity gain.

---

## 6. Mode 7 — 3D Passive Bistatic Wi-Fi Radar & Mechanical Micro-Doppler

![SeeFi 3D passive bistatic Wi-Fi radar and micro-Doppler STFT](assets/passive-radar-3d.png)

*README caption:* ECA, CAF, CLEAN, a mechanical-rotor STFT, and sub-thermal CP-CAF. The fixture is not a person.

- **Physical Basis ([radar.rs](../crates/seefi-core/src/radar.rs), [16-cyclostationary-spectrum-sensing-and-rf-fingerprinting.md](foundations/16-cyclostationary-spectrum-sensing-and-rf-fingerprinting.md) §5):** Pure-Rust dual-channel shared-LO passive bistatic Wi-Fi radar at `5.800 GHz` (`80 MHz` BW, `PRF = 256 Hz`) paired with strictly **non-human mechanical calibration fixtures** (`TwinBladeRotor`, `CarriagePendulum`, `DualTargetContrast`, `NullSceneH0`), honoring SeeFi's privacy-by-design exclusion against human biometric sensing or device re-identification.
- **All 6 Quantitative Verification Gates (`seefi radar-verify`):**
  - **Gate 1 (Lifted $2K \times 2K$ Hermitian Cholesky ECA):** Zero-Doppler DSI suppressed by **`140.0 dB`** subspace / **`89.9 dB`** CAF peak (`orthogonality = 9.99e-11`, moving-target SNR gain `+48.5 dB`, `< 0.01 dB` self-cancellation).
  - **Gate 2 (Batch-FFT CAF Accuracy & Coherent Gain):** Exact range bin (`Δlag = 0`), `32.04 Hz` vs. `32.00 Hz` true Doppler, output SNR `25.17 dB` vs. `25.38 dB` theory (`0.22 dB` error at `-15 dB` pre-integration SNR).
  - **Gate 3 (Iterative Högbom/Kulpa `CLEAN` 22 dB Unmasking):** Weak `-22 dB` secondary target rises from `5.6 dB` (buried below `13.5 dB` CFAR) to **`29.7 dB`**, with `32.1 dB` primary peeling and strictly monotonic residual energy decay.
  - **Gate 4 (Chen–Boulic–Thalmann Mechanical Micro-Doppler STFT):** Rotating `0.25 m` twin-blade aluminum calibration rotor at `2.0 Hz` matches `121.56 Hz` tip Doppler (`116.0 Hz` local crest) and exact **`0.2500 s`** blade-flash period (`0.0000 s` error).
  - **Gate 5 (Null-Scene $H_0$ Non-Hallucination):** `0 / 20` false alarms across 20 independent seeds (`20 / 20` iteration-0 CLEAN stops).
  - **Gate 6 (Sub-Thermal 802.11 OFDM CP-CAF vs. Tandra–Sahai SNR Wall):** At `-12.0 dB` SNR under `+1.0 dB` noise drift (where scalar energy detection is provably blind), Dandawaté–Giannakis CP-CAF $\chi^2_2$ hits **`86.4`** vs. `3.75` null (`threshold η = 13.82`).

---

## 7. Multi-Target Kalman Tracker, Robust NLOS Filtering & RF-SLAM (`seefi track-verify`)

Implements [Foundations #15](foundations/15-multi-sensor-rf-fusion-kalman-tracking-and-slam.md) §6 in zero-heap stack-allocated `Mat<R, C>` safe Rust ([tracker.rs](../crates/seefi-core/src/tracker.rs)):
- **Gate 1 (Singer Kinematics & Joseph SPD Stress):** Small-$\beta$ Taylor-stabilized Singer discretization matches quadrature to `2.60e-5`; `10,000`-step mixed-scale FTM (`1e-4 m`) + MUSIC (`0.5°`) Joseph-form loop records **`0` SPD failures** and `0.00e0` asymmetry.
- **Gate 2 (PCRLB Efficiency & NEES Consistency):** `160`-trial Mode 3 RTI Monte Carlo hits `0.1606 m` vs. `0.1627 m` exact DARE PCRLB (`0.987×`) with `mean_2d_nees = 1.950` (ideal `2.00`).
- **Gate 3 (15% Heavy-Tailed NLOS Multipath Rejection):** Standard Gaussian EKF degrades to `0.767 m` RMSE while **Asymmetric Huber-NLOS (`0.085 m`)** and **Variational Student-$t$ (`0.148 m`)** achieve `5.18×–9.0×` error reduction.
- **Gate 4 (Hungarian GNN, `3/5` Clutter & Crossing `swap_risk`):** `0.00e0` optimality gap vs. brute force across random `5 × 5` matrices + greedy counterexample, **`0 / 500`** false confirmed clutter tracks, and explicit `swap_risk = 1.00` during behind-wall crossing overlap.
- **Gate 5 (Method-of-Images RF-SLAM & 20 MHz Guard):** Wideband `500 MHz` Virtual Anchor trilateration recovers all 4 unknown room walls to **`3.05 cm`** (`< 8 cm`), while narrowband `20 MHz` Wi-Fi deterministically emits `UnresolvedMultipathWarning` without hallucinating walls.

---

## 8. Pure-CPU Interactive Latency (`seefi-ui --bench`, v0.4.0 Reverse-Z `1/z`)

Measured via `seefi-ui --bench` (`--release`, Windows x64, 100% pure single-threaded CPU `softbuffer`, zero GPU shaders):

> These numbers predate `v0.6.0`, which draws with up to 8 threads. In six alternating runs on a busy Ryzen 9 5950X, median frame time fell to 34% of the old value for terrain, 42% for RTI and 63–65% for the other modes. The table will be measured again on an idle machine ([issue `#13`](https://github.com/pueo-labs/SeeFi/issues/13)).

| Mode | Still Artifact | Interactive `1280 × 760` (`p50` / `p99`) | Hardware Needed for Live Mode |
|---|---|---:|---|
| 3D Terrain | [assets/terrain-3d.png](assets/terrain-3d.png) | `45.7 ms` / `50.1 ms` (`22 FPS`) | `$0` laptop Wi-Fi (`--live-wifi`), 1 SDR (`hackrf_sweep`), or replay |
| 3D RTI Through-Wall | [assets/rti-through-wall-3d.png](assets/rti-through-wall-3d.png) | `37.9 ms` / `39.9 ms` (`26 FPS`) | 8–12 ESP32 perimeter mesh nodes (`--live-rti`) |
| 3D Emitter Localization | [assets/emitters-3d.png](assets/emitters-3d.png) | **`20.7 ms` / `23.8 ms` (`48 FPS`)** | 4 FTM/RTT anchors + 5-el KrakenSDR UCA / TDOA receivers |
| 3D Fresnel EM Wavefield | [assets/fresnel-wavefield-3d.png](assets/fresnel-wavefield-3d.png) | **`21.4 ms` / `23.5 ms` (`47 FPS`)** | Any TX–RX Wi-Fi link geometry |
| 3D Wi-Fi Holography | [assets/holography-3d.png](assets/holography-3d.png) | **`22.3 ms` / `24.4 ms` (`45 FPS`)** | Shared-LO dual-RX SDR + mm-tracked 2D scan gantry |
| 3D Passive Bistatic Radar | [assets/passive-radar-3d.png](assets/passive-radar-3d.png) | **`20.8 ms` / `22.4 ms` (`48 FPS`)** | Shared-LO dual-RX SDR (USRP B210 / BladeRF 2.0 / KrakenSDR) |

See also: [Foundations #14 (Pure-CPU 3D & Reverse-Z)](foundations/14-zero-dep-software-3d-and-scientific-rendering.md) · [Foundations #15 (Kalman & RF-SLAM)](foundations/15-multi-sensor-rf-fusion-kalman-tracking-and-slam.md) · [Foundations #16 (Passive Radar & Cyclostationary)](foundations/16-cyclostationary-spectrum-sensing-and-rf-fingerprinting.md) · [Visual Verification (2D)](visual-verification.md) · [Legal & Responsible Use](legal-and-responsible-use.md) · [Engineering Roadmap](roadmap.md).
