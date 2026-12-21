# SeeFi research notes

[How Wi-Fi sensing works](how-wifi-sensing-works.md): what the radio measures, what lab demos showed, and what not to infer. [Engineering roadmap](roadmap.md): locked architectural decisions and gated milestones across Issues `#1`–`#3`.

Design-stage research plan now backing the shipped **pure-Rust workstation** (`seefi`, `seefi-ui`, 7-mode 2D+3D physics engine, zero-hardware OS Wi-Fi scan, live software adapters, and Windows `HackRF Pro r1.2` receive-only smoke capture). Formal calibrated-CW Gate G3 and physical ESP32 CSI/RTI/UCA lab qualifications remain explicitly open. SeeFi is the working app/repository name (`pueo-labs/SeeFi`, formerly `roomwave`), not a cleared trademark; [SeeFi](https://github.com/KuntaHu/SeeFi) has been used in unrelated software and [Roomwave](https://apps.apple.com/au/app/roomwave/id6845715900) is an unrelated Wi-Fi heatmap app. Read [Legal, Regulatory, Safety & Responsible Use Notice](legal-and-responsible-use.md) before operating RF hardware.

## What has been demonstrated

| Reference | What it shows | What it does not establish |
|---|---|---|
| [MIT Wi-Vi](https://dspace.mit.edu/entities/publication/082e1ad7-e008-4ba8-b573-37c6d7da7c8b), [RF-Pose](https://rfpose.csail.mit.edu/) | Specialized RF experiments detected motion and inferred poses through some walls. | Ordinary router logs, a phone, or a single SDR do not produce a camera view. These are estimates, not photons from the other room. |
| [DensePose From WiFi](https://arxiv.org/abs/2301.00250) | Research estimates body pose using Wi-Fi channel measurements and paired training data. | A lab result does not qualify unseen rooms, buildings, or different radio hardware. |
| [Espressif ESP-CSI](https://github.com/espressif/esp-csi), [ESPectre](https://github.com/francescopace/espectre) | Practical examples of compatible Wi-Fi chips exporting measurements and detecting motion. CSI means channel state information: how a known signal changed on its way to the receiver. | Product-level accuracy, room attribution, and stationary presence are separate tests. |
| [RuView](https://github.com/ruvnet/RuView) | Source reference for replay, adapter boundaries, and explicitly labelling simulation versus measured results. | A rendered skeleton is not proof of live sensing. Track the input source and model provenance behind each claim. |
| [IEEE 802.11bf-2025](https://standards.ieee.org/ieee/802.11bf/11574/) | Defines WLAN sensing support. | Does not imply that existing hardware or operating systems expose it. |

## Evidence reviewed in December 2026

- **Changing the device can hurt more than changing the room.** [WiTTA-Bench](https://openaccess.thecvf.com/content/CVPR2026/papers/Li_WiTTA-Bench_Benchmarking_Test-Time_Adaptation_for_WiFi_Sensing_CVPR_2026_paper.pdf) (CVPR 2026) reports this for adapted Wi-Fi sensing models.
- **Published accuracy may not transfer.** [PINsight](https://arxiv.org/html/2605.04570v2) could not reproduce one system's accuracy in new settings. [A review of a CSI activity benchmark](https://pmc.ncbi.nlm.nih.gov/articles/PMC11679234/) found data leakage between training and test sets.
- **More links are not always better.** In [a 12-day test with nine ESP32-C3 nodes](https://arxiv.org/abs/2602.10823), one well-placed link beat the full mesh, and placement mattered more than the classifier.
- **IEEE 802.11bf is still not a usable input.** A search found no named chipset, driver or Linux interface. That is not proof that none exists.
- **Bluetooth Channel Sounding is worth testing.** Raw measurements from commercial boards are [openly available](https://zenodo.org/records/17347695).

SeeFi's own results on published recordings are in [field evidence](field-evidence.md).

## First input: HackRF Pro

The [hardware documentation](https://hackrf.readthedocs.io/en/latest/hackrf_pro.html) describes raw I/Q reception and a half-duplex radio. The [official host tools](https://hackrf.readthedocs.io/en/stable/hackrf_tools.html) include a spectrum analyzer. Treat this as a receive-only spectrum input. A waterfall shows energy by frequency and time; it is neither CSI nor proof of motion. A sweep also does not observe every frequency simultaneously. Do not label unidentified bursts as Wi-Fi traffic, a person, or a specific device. If live ingest is later qualified, prefer the existing vendor output as an optional input over a USB binding or new firmware. No transmit path, packet content decoding, or live storage by default.

## Two experiments, not one promise

1. **Spectrum replay and display.** Show marked synthetic spectrum data first. Then accept a short local aggregate-only recording of an authorized bench test, with units, time gaps, time-axis order, source badge (synthetic/replay/live), and unknown/no-signal states. Verify a known peak and non-monotonic input; expose device disconnect or dropped data. No hardware required to run replay. Qualify Linux first; desktop and CLI use the same Rust core; macOS/Windows radio hosts are not promised by portable replay.
2. **Motion, only on a consented lab link.** Use a separate CSI input from compatible, owned radios. Start with deliberately labelled controlled sessions, including empty, still, fixture motion, and non-target changes. Freeze a simple signal-change baseline, keep complete runs/days together when splitting train and test, and report false alarms per hour, miss rate, latency and unknown rate. Compare against the simple baseline before adding a model. Scope off-session or out-of-zone activity as a privacy boundary: if it can influence results in a way we cannot bound, mark the setup unqualified. Stillness must not be labelled empty. No person identification, body-pose or vital-sign collection, hidden monitoring, remote dashboard, continuous background operation, or testing through shared/neighbor walls. A partition comparison, if ever approved, is exclusively inside the controlled lab using a non-person fixture.

Nothing is captured automatically. Visible start/stop, ephemeral live session, explicit retention for shareable aggregate experiment receipts only. No cloud, new recurring cost, or required dependency for the first CLI replay. Neither a private nor public repository is permission to sense non-consenting people.

## PhD-level foundational library

Deep theoretical, mathematical, physical, historical, open-source, and systems-architecture reference monographs live in [docs/foundations/](foundations/README.md):

1. [RF Channel Physics & Inverse-Problem Limits](foundations/01-rf-channel-physics-and-inverse-limits.md) — multipath, Fresnel blind spots, wall attenuation, CRLB, and phase loss.
2. [SDR Spectral Estimation & HackRF Pro Interface](foundations/02-sdr-spectral-estimation-and-hackrf.md) — windowing, stepped-sweep POI, verified HackRF Pro specs, `hackrf_sweep` parser traps, and synthetic fixture math.
3. [Wi-Fi PHY, Commodity CSI Hardware & Impairments](foundations/03-wifi-csi-hardware-and-impairments.md) — OFDM grids, AGC/PDD/SFO/CFO/PLL models, ESP32/AX210/Nexmon comparison, and IEEE 802.11bf-2025 vs. OS driver reality.
4. [Statistical Detection, Evaluation & Privacy Boundaries](foundations/04-statistical-detection-and-evaluation.md) — three-way abstention theory, frozen non-ML baselines, temporal-leakage audits, exact Poisson/Binomial CIs, and passive-RF threat modeling.
5. [Perceptual Visualization & Rust Instrument Architecture](foundations/05-perceptual-visualization-and-rust-instrument.md) — Oklab `seefi-radio-light` + CIE-$Y$ monochrome palettes, CVD monotonicity, M4/peak-pool resampling, and native Rust rendering budgets.
6. [Mathematics: Time-Frequency, Super-Resolution & Random Matrices](foundations/06-mathematics-time-frequency-and-inverse-theory.md) — Heisenberg–Gabor/Balian–Low, WVD cross-terms, MUSIC/CS hallucination limits, evanescent SVD decay, and Marchenko–Pastur/BBP/Tracy–Widom thresholds.
7. [Electromagnetism, Scattering & Noise Physics](foundations/07-electromagnetism-scattering-and-noise-physics.md) — Lippmann–Schwinger multiple scattering, Mie-regime mechanical fixture RCS, polarization, bistatic $1/(R_T^2 R_R^2)$ cliff, thermal floor, and reciprocal mixing.
8. [Art in Technology & Honest Instrument Design](foundations/08-art-in-technology-and-instrument-design.md) — history of visualizing invisible fields, Rams/Tufte/Bertin/Victor lineages, FUI critique, aesthetics of silence/gaps, and Issue `#3` rubric.
9. [Open-Source SDR & Wi-Fi CSI Landscape](foundations/09-open-source-landscape-and-patterns.md) — teardown of 17 repositories (`inspectrum`, `SDR++`, `QSpectrumAnalyzer`, `francescopace/espectre`, `esp-csi`, `RuView`, `FeitCSI`, `PicoScenes`, `CSIKit`, Rust SDR crates) with patterns to adopt and reject.
10. [Language Stack & Minimal-Dependency Architecture](foundations/10-language-stack-and-minimal-dependency-architecture.md) — Rust vs. C/Zig/C++/Python analysis, compile-time epistemic types, 0-dep core/CLI blueprint, and minimal native UI ceilings.
11. [Radio Tomographic Imaging (RTI) & Inverse Scattering](foundations/11-radio-tomography-and-inverse-scattering.md) — drywall ABCD loss, Representer Theorem Cholesky, VRTI/cdRTI, masked dropped-link inversion, and ESP32 mesh protocols.
12. [Array Signal Processing, MUSIC/ESPRIT & 802.11mc/az FTM](foundations/12-array-signal-processing-music-esprit-and-ftm.md) — UCA ambiguity theorem ($M=4$ vs. $M=5$), lifted Hermitian MUSIC, FBSS, FTM VDOP/CRLB, and walk-around RSS shadowing bounds.
13. [RF Holography, SAR & Passive Bistatic Wi-Fi Radar](foundations/13-rf-holography-sar-and-passive-bistatic-radar.md) — Holl–Reinhard cross-correlation holography, ASM/TDBP, dielectric Snell shift, passive radar CAF/ECA/CLEAN, and honest 6-modality taxonomy.
14. [Zero-Dependency Safe-Rust Software 3D & Scientific Rendering](foundations/14-zero-dep-software-3d-and-scientific-rendering.md) — CPU determinism, Roofline bandwidth, Pineda stepping, Reverse-Z `1/z`, volumetric splatting, SDF typography, and PNG compression.
15. [Multi-Sensor RF Fusion, Kalman Tracking & Multipath RF-SLAM](foundations/15-multi-sensor-rf-fusion-kalman-tracking-and-slam.md) — EKF/UKF/Particle fusion, Joseph-form Kalman stability, GNN/JPDA multi-target association, PCRLB, and multipath Virtual Anchor RF-SLAM.
16. [Cyclostationary Spectrum Sensing & RF Fingerprinting Limits](foundations/16-cyclostationary-spectrum-sensing-and-rf-fingerprinting.md) — Tandra–Sahai SNR wall, RMT eigenvalue detectors, Gardner OFDM cyclostationary detection, RFF privacy exclusion, and Mode 7 Passive Radar spec.

See also: [Visual Verification](visual-verification.md) · [3D Spatial Verification](spatial-3d-verification.md) · [CSI Offline Verification](csi-offline-verification.md) · [Hardware & Live Sensing Guide](hardware-mesh-guide.md) · [Legal & Responsible Use](legal-and-responsible-use.md).
