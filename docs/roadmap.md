# Engineering Roadmap & Wave Schedule

> **Current status (`v0.6.0`, Waves 0–32 complete):** all software gates pass in CI on Linux, macOS and Windows, with `0` external crates in `seefi-core` and `seefi-cli`. The solver and motion detectors have now been tested on [published measurements of real people](field-evidence.md): finding people works, and motion detection does not work well enough yet. A receive-only HackRF Pro r1.2 smoke test has been run. No calibrated bench has, so HQ-1 to HQ-4 below remain open.

See [Legal, Regulatory, Safety & Responsible Use Notice](legal-and-responsible-use.md) before operating any live RF hardware.

---

## 1. Locked Architectural Decisions (ADRs)

| ADR | Decision | Enforcement |
|---|---|---|
| **ADR-1 — Pure Rust First, Zero Python** | All DSP, inverse solvers, 2D/3D rasterization, PNG/SVG export, CLI, desktop GUI, and repository verification are written in safe Rust (`#![forbid(unsafe_code)]`, `unwrap`/`expect`/`panic` denied outside tests). Optional microcontroller companion sketches are pure C. | Automated CI gate (`seefi repo-check` forbids `.py` / Python tooling). |
| **ADR-2 — Minimal Dependencies** | **`0` external crates** in `seefi-core` and `seefi-cli`. `seefi-ui` uses strictly `winit` + `softbuffer` (`<= 120` transitive crates in `Cargo.lock`, zero GPU shader crates, zero Electron/Qt). | Automated CI gate (`seefi repo-check` inspects `Cargo.toml` & `Cargo.lock`). |
| **ADR-3 — Shared Deterministic CPU Rasterizer** | Headless CLI stills (`seefi render`, `seefi render-3d`) and live desktop GUI (`seefi-ui`) execute the exact same pure-Rust Oklab 2D/3D CPU rasterizer (Reverse-Z `1/z` depth buffer, SDF vector typography), ensuring bit-exact reproducibility across Linux, macOS, and Windows. | Gate G1 + Gate G2 parity tests in 3-OS CI. |
| **ADR-4 — Aperture-Honest 2D & 3D Provenance** | Every output embeds compile-time `SourceKind` (`Synthetic`, `Replay`, `Live`) and `CalibrationState` (`Uncalibrated` `dBFS (uncal)` vs. `CalibratedDbm`). 3D spatial modes strictly match visual degrees of freedom to physical sensor aperture (explicit 90%/95% uncertainty regions, Rayleigh bounds, zero camera-trained human skeletons). | Compile-fail doctests + runtime invariants (`seefi self-check`). |
| **ADR-5 — Strict Track Separation & Privacy Boundary** | Track 1 (Spectrum & 3D Spatial Visualization) and Track 2 (Consented CSI Tri-State Motion: `change` / `no change` / `unavailable`, never claiming an empty room) remain strictly separated. Raw MACs/BSSIDs are scrubbed at parser boundaries; raw I/Q captures are blocked from git. | `seefi repo-check` + `verify-csi-stream` + `verify-wifi-scan`. |

---

## 2. Architecture & Milestone Graph

```mermaid
flowchart LR
    W0["Waves 0-8: v0.1.0\nCore, 2D UI, HackRF & CSI Adapters"] --> W9["Waves 9-12: v0.2.0\n3D Engine + Modes 2-5"]
    W9 --> W13["Waves 13-16: v0.3.0\nMode 6 Holography, Live RTI & Wi-Fi Scan"]
    W13 --> W17["Wave 17: Bug Hunt,\nAuto-Scale, CYA Docs & Monographs 15-16"]
    W17 --> W18["Wave 18: Mode 7\nPassive Wi-Fi Radar & Micro-Doppler"]
    W18 --> W19["Wave 19: Passive TDOA,\nDF Triangulation, 5-el UCA & Kalman"]
    W19 --> W20["Wave 20: UI QoL Polish,\nHUD Toasts & v0.4.0 Release"]
    W20 --> W21["Wave 21: glibc 2.35 Linux release\nand honest installer"]
    W21 --> W22["Wave 22: README stills, Windows installer,\nmodal help, argument guards"]
    W22 --> W23["Waves 23-28: bench tools\nfor every hardware gate"]
    W23 --> W29["Waves 29-30: v0.5.0\ntested on real recordings"]
    W29 --> W31["Waves 31-32: v0.6.0\nfaster 3D, RTL-SDR and SigMF"]
    W31 -. "Owned Lab Hardware" .-> HQ["Physical Qualification\nHQ-1 HackRF CW | HQ-2 CSI | HQ-3 RTI | HQ-4 UCA"]
```

---

## 3. Completed Waves (`v0.1.0` → `v0.3.0`)

| Wave | Release | Scope Delivered | Verification Gate | Status |
|---:|---|---|---|---|
| **0** | — | PhD foundational library (`docs/foundations/01`–`10`), locked ADRs, pure-Rust CI scaffold | `seefi repo-check` | **Done** |
| **1–2** | — | Zero-dep `seefi-core` + `seefi-cli`, epistemic types (`units`, `provenance`, `spectrum`), `seefi_canonical_v1` (`1,024` bins × `320` sweeps, `+5.0 dB` weak track), paired `.seefi-meta.json`/`.seefi-bin` replay, `hackrf_sweep` CSV importer, pure-Rust PNG/SVG renderer | `seefi verify` (Gate G1) | **Done** |
| **3** | — | Pure-Rust desktop GUI `seefi-ui` (`winit` + `softbuffer`), interactive zoom/pan/freeze/cursor | `seefi-ui --bench` (Gate G2) | **Done** |
| **4** | — | Receive-only process-isolated `hackrf_sweep` live adapter + disconnect/stall gap handling | `seefi verify-live-adapter` | **Done** |
| **5** | — | Track 2 CSI offline suite: 4 frozen non-ML baselines (`b1`–`b4`), Garwood/Clopper–Pearson cross-day evaluator | `seefi csi-verify` (Gate G4) | **Done** |
| **6** | — | Streaming MAC-scrubbing `ESP-CSI` ingestor + aggregate receipt + lab qualification runbook | `seefi verify-csi-stream` | **Done** |
| **7–8** | **`v0.1.0`** | Studio-metrology visual overhaul (SDF vector typography, `MAX-HOLD` whisper contour, calibrated colorbar), 1-command `.sh`/`.ps1` installers, multi-OS release workflow | 3-OS CI + `v0.1.0` assets | **Done** |
| **9** | — | Zero-dep pure-Rust 3D software rasterizer (`render3d.rs`) + **Mode 2: 3D Topographic Spectral Landscape** | `seefi render-3d terrain` | **Done** |
| **10** | — | Wilson–Patwari Tikhonov-MAP Cholesky solver (`rti.rs`) + **Mode 3: 3D Through-Wall RTI Room Heatmap** | `seefi rti-verify` | **Done** |
| **11** | — | 3D FTM Gauss–Newton + Hermitian MUSIC AoA (`localize.rs`) + **Mode 4: 3D Emitters** + **Mode 5: 3D Fresnel EM Wavefield** | `seefi localize-verify` | **Done** |
| **12** | **`v0.2.0`** | Interactive 5-mode 2D+3D desktop workstation (`seefi-ui`), `docs/spatial-3d-verification.md`, 3-OS release | 3-OS CI + `v0.2.0` assets | **Done** |
| **13** | — | `2×–3×` pure-CPU 3D engine turbo + 4 frontier PhD monographs (`docs/foundations/11`–`14`) | 3-OS CI + `seefi-ui --bench` | **Done** |
| **14** | — | **Mode 6: 3D Wi-Fi Holography** (`holography.rs`, zero-dep radix-2 2D FFT ASM + 3D TDBP + Snell slab compensation) + exact Reverse-Z (`1/z`) depth buffer | `seefi holo-verify` (6 gates) | **Done** |
| **15** | — | Live multi-node ESP32 RTI ingestor (`rti_ingest.rs`, masked $A_{\mathcal{O}\mathcal{O}}$ dropped-link solver) + zero-hardware 3-OS Wi-Fi scanner & walk-around localizer (`wifi_scan.rs`) + `--live-wifi` / `--live-rti` in `seefi-ui` | `verify-rti-stream` & `verify-wifi-scan` | **Done** |
| **16** | **`v0.3.0`** | Clickable 6-mode bottom UI dock, universal `?` help modal, interactive `[` / `]` live holography depth focusing (`62 FPS` pure CPU), pure-C hardware mesh guide (`hardware-mesh-guide.md`) | 3-OS CI + `v0.3.0` assets | **Done** |

---

## 4. Shipped `v0.4.x` Waves (Waves 17–22 — Completed)

Every wave below stays **100% pure Rust, `0` external crates in `seefi-core`/`seefi-cli`, zero Python**, and landed cleanly on `main` with **100% green 3-OS CI**:

### Wave 17 — Deep Bug Hunt, Real HackRF Pro Auto-Scale, CYA Legal Docs, Full Docs Sync & Monographs #15–#16 (`Done`)
- **Critical P0/P1 bug fixes:** Fixed `320×240` slice OOB panic (`render.rs`), `320 px` `f32::clamp` panic (`render3d.rs`), streaming ESP-CSI timestamp preservation (`live_csi.rs` + `csi_frame.rs`), `--live-wifi` playhead-wrap bug & `--live-rti` calibration provenance (`seefi-ui`), `install.ps1` SHA-256 catch & PS 5.1 TLS 1.2 fix, `replay.rs` OOM & path-traversal guards, `csi_detectors.rs` bounds guard, `NaN` boundary guards, Liang–Barsky 3D line clipping, exact MUSIC ray-AABB intersection, behind-wall-only ASM slab compensation, `800×600` dock/footer/help layout collisions, `repo_check.rs` inline-math `$` fix.
- **Real physical HackRF Pro improvements:** Unlocked `AUTO` display scaling (`L` key / `--auto-scale`, fixing `-16 dBFS` peak clipping discovered on real `HackRF Pro r1.2` hardware!) + sub-second `{:.1}s` time axis formatting in 3D Terrain.
- **Docs & Legal/CYA hardening:** Authored [legal-and-responsible-use.md](legal-and-responsible-use.md), refreshed all docs + `README.md` + `bench-hackrf-qualification.md` (recording Windows `HackRF Pro r1.2` smoke receipt), and added PhD Monographs **#15** (Multi-Sensor RF Fusion, Kalman Tracking & RF-SLAM) and **#16** (Cyclostationary Spectrum Sensing, SNR Wall & Passive Radar).

### Wave 18 — Mode 7: Pure-Rust Passive Bistatic Wi-Fi Radar & Micro-Doppler (`radar.rs` & `scene_radar.rs`) (`Done`)
- Implemented the exact Monograph #16 §5 pure-Rust zero-dependency pipeline:
  - Lifted $2K \times 2K$ real-symmetric SPD Hermitian Cholesky **Extensive Cancellation Algorithm (`ECA`)** (`140.0 dB` subspace / `89.9 dB` zero-Doppler CAF suppression, `< 0.01 dB` target self-cancellation).
  - **Batch-FFT Cross-Ambiguity Function (`CAF`)** (`0.22 dB` coherent gain accuracy at `-15 dB` pre-integration SNR).
  - **Iterative Högbom/Kulpa `CLEAN`** unmasking `-22 dB` weak secondary targets (`5.6 dB → 29.7 dB` SNR, strictly monotonic energy decay).
  - **Micro-Doppler STFT Spectrogram** of calibrated non-human mechanical fixtures (`TwinBladeRotor`, `CarriagePendulum`, `±120 Hz`, exact `0.2500 s` blade-flash period) + sub-thermal `-12 dB` 802.11 OFDM CP-CAF detector.
  - **Mode 7 3D visualization ([passive-radar-3d.png](assets/passive-radar-3d.png), `seefi render-3d radar`, `seefi radar-verify` 6/6 gates PASS)**.

### Wave 19 — Passive Hyperbolic TDOA, Multi-Station DF Triangulation, 5-Element KrakenSDR UCA & Multi-Target Kalman Tracker (`Done`)
- **Upgraded Array & Passive Geolocation Physics (`localize.rs` + `scene_localize.rs`):**
  - Upgraded UCA to an **ambiguity-free odd 5-element KrakenSDR UCA (`M = 5, R = 0.42λ`, `10×10` lifted Jacobi)** + 3-point parabolic sub-degree peak interpolation (`0.74°` worst bearing error, zero `12.33°` rank-1 ambiguity).
  - Added **Multi-Station Passive DF Bearing Triangulation** (`solve_bearing_triangulation_2d`, `2.52 m` error inside `9.37 m` 95% Fisher ellipse across 200 m block) and **Synchronized 4-Station Passive Hyperbolic TDOA** (`solve_tdoa_hyperbolic_2d` with exact Sherman–Morrison correlated covariance, `7.7 cm` error inside `0.319 m` 95% Fisher ellipse).
- **Walk-Around Survey CLI (`seefi walkaround-localize <CSV> [--out PNG]`):** Parses `x_m,y_m,rssi_dbm` survey CSVs, solves with **Gudmundson correlated-shadowing Fisher covariance** (`d_corr = 1.5 m`), and renders a dark-studio 2D floorplan PNG.
- **Pure-Rust Multi-Target Kalman Tracker & RF-SLAM (`tracker.rs`, `seefi track-verify` 5/5 gates PASS):** Zero-heap stack `Mat<R, C>` 4D/6D Joseph-form Kalman filter (`10,000`-step `0` SPD failures), small-$\beta$ Singer kinematics, Asymmetric Huber-NLOS & Variational Student-$t$ multipath rejection (`5.18×–9.0×` RMSE gain under 15% NLOS spikes), exact $O(N^3)$ Hungarian GNN (`0 / 500` clutter false tracks, crossing `swap_risk`), and Method-of-Images RF-SLAM (`3.05 cm` 4-wall recovery + `20 MHz` bandwidth guard).

### Wave 20 — Workstation QoL Polish, Mode 7 Desktop Integration, HUD Toasts & `v0.4.0` Multi-OS Release (`Done`)
- Wired **Mode 7 (`Key 7`, `--mode radar`, `C` CAF stage, `F` fixture)** into `seefi-ui`'s clickable 7-mode dock, universal `?` help overlay, and `seefi-ui --bench` (`20.8 ms` / `48 FPS` pure CPU at `1280×760`).
- Added tactile **2.2-second floating HUD toast pill**, **3D turntable auto-orbit (`T` key)**, **`B` key** live Wi-Fi band cycler (`2.4 → 5 → 6 GHz`), and **physics-frame caching** across Modes 3, 4, 6, and 7.
- Bumped workspace & `CORE_SCHEMA_VERSION` to **`0.4.0`**, expanded 3-OS CI and release workflows to run `radar-verify` & `track-verify`, and published tagged **`v0.4.0`** multi-OS binaries + SHA-256 checksums.

### Wave 21 — Portable Linux release and honest installer (`v0.4.1`, `Done`)
- **Release floor:** `linux-x86_64` binaries compile inside an Ubuntu 22.04 container (glibc 2.35) on a pinned `ubuntu-24.04` hosted runner. The organization runner group does not accept this public repository, so the fleet cannot build it. The container glibc is checked before compilation, and `objdump` rejects any `GLIBC_` symbol newer than 2.35. Package version is **`0.4.1`**. `CORE_SCHEMA_VERSION` stays **`0.4.0`** because the on-disk schema did not change.
- **Installer:** `scripts/install.sh` probes `seefi` and `seefi-ui` before replacing either file. A checksum-valid archive whose UI cannot start exits non-zero, prints the loader diagnostic, and leaves both installed binaries and shell startup files unchanged. If the second file cannot be replaced, the first replacement is restored. A failed release does not silently build from source.
- **Receipt:** the floor job installs the exact archive into a fresh home, runs `seefi verify` on the synthetic fixture, and records `seefi-ui --version`. That receipt is not a physical radio or room qualification.
- **Still open after this release:** physical qualification for issues `#1`–`#3` and gates HQ-1–HQ-4, which need owned lab hardware and a human bench session. README image trim ([issue `#4`](https://github.com/pueo-labs/SeeFi/issues/4)) landed in Wave 22.

### Wave 22 — README stills, honest Windows installer, modal help, and argument guards (`v0.4.2`, `Done`)
- **README ([issue `#4`](https://github.com/pueo-labs/SeeFi/issues/4)):** the root README keeps the hero waterfall and one 3D terrain still. The other five 3D mode images stay in the repo and are shown, with their captions, on [spatial-3d-verification.md](spatial-3d-verification.md). `seefi repo-check` rejects a root README with more than two images.
- **Windows installer:** `scripts/install.ps1` probes `seefi.exe` and `seefi-ui.exe` before replacing either file. A checksum-valid archive whose UI cannot start, or a second-file replace that fails, exits non-zero and leaves both previous binaries and the user `PATH` unchanged. A missing or unusable release does not build from source unless `SEEFI_FROM_SOURCE=1`. The Windows CI job runs `install.ps1 -SelfTest`.
- **Desktop:** the `?` help card consumes keys and the scroll wheel until it closes. `Q` still quits. A frozen live session redraws when new sweeps arrive, so the picture matches the buffer. The window title follows the active mode. `[` and `]` outside holography show the new scale span.
- **Argument guards:** a replay `--stem` must be one filename of letters, digits, `.`, `_`, or `-`, so it cannot write outside `--out-dir`. A HackRF `--serial` must be letters and digits, so it cannot be passed through as extra `hackrf_sweep` flags. The oversized `.seefi-bin` entry-count rejection is tested against the real header. Package version is **`0.4.2`**. `CORE_SCHEMA_VERSION` stays **`0.4.0`**.

### Waves 23–28 — Tools for the hardware gates, and defects found on the way (`v0.5.0`, `Done`)

| Wave | Delivered |
|---|---|
| **23** | ESP-CSI parsing rebuilt from Espressif's real column layouts. Clock wrap and reboots are handled, damaged rows are refused, and timestamps are never invented. |
| **24** | `live-csi --record-out`, `csi-freeze` and `csi-qualify`. One detector is named before the holdout, unavailable time is not counted, and a stuck alarm fails. |
| **25** | `hackrf-cw`, `hackrf-linearity` and `hackrf-disconnect`. HackRF frequencies were one bin too low and are now corrected at import. |
| **26** | `rti-soak`, `rti-accuracy` and `array-phase` for HQ-3 and HQ-4. |
| **27** | `kraken-fix` for KrakenSDR bearing logs, and `render-capture` for animated captures. |
| **28** | One CI workflow on `main`, corrected input-power advice, and a firmware sketch that no longer repeats readings from dead links. |

### Waves 29–30 — First tests on real measurements (`v0.5.0`, `Done`)
- **Wave 29:** `field-rti` and `field-csi` run SeeFi on published recordings of real people. Results are in [field-evidence.md](field-evidence.md).
- **Wave 30:** RTI measures each link's noise, averages one second of reports, and sets its threshold from that noise. False hotspots in a real empty room fell from 89 of 100 images to 0. The cost is that single, unaveraged readings now locate fewer people (75% instead of 100%), so averaging matters. The "90%" ring claim was removed because the ring did not hold for several people.

### Waves 31–32 — Faster 3D and other tools' recordings (`v0.6.0`, `Done`)
- **Wave 31 ([issue `#13`](https://github.com/pueo-labs/SeeFi/issues/13)):** 3D drawing now uses up to 8 threads. Images are identical to before, whatever the thread count. Frames took between a third and two thirds of their earlier time in back-to-back runs. The 60 frames-per-second target still needs a measurement on an idle machine.
- **Wave 32 ([issue `#11`](https://github.com/pueo-labs/SeeFi/issues/11)):** `import-rtl-power` and `import-sigmf` open recordings from other tools ([guide](opening-recordings.md)). Frequency labels show more decimals on narrow spans.

---

## 5. What would make SeeFi ten times better

SeeFi shows radio that people cannot see, and says plainly how far the picture can be trusted. Its weak point is that most of its proof comes from signals it made itself. The next waves aim at that first, then at reaching more people.

| Priority | Theme | Why |
|---:|---|---|
| **1** | **Detect real motion reliably** | The best detector caught 5 of 9 real motion blocks. |
| **2** | **Uncertainty that holds on real data** | The ring fails when several people are present. |
| **3** | **Say what a setup can see before anyone buys it** | Placement matters more than the algorithm, and people choose it blind. |
| **4** | **Run in a browser with nothing to install** | The core has no dependencies, so most people could try it in seconds. |
| **5** | **Open the recordings people already have** | Done in Wave 32 for `rtl_power` and SigMF. |
| **6** | **Bluetooth Channel Sounding ranging** | New phones and boards measure distance directly, and open recordings exist. |
| **7** | **Smooth 3D on ordinary laptops** | Much faster since Wave 31. Not yet confirmed at 60 frames per second on an idle machine. |

Each theme has an issue with acceptance criteria in the [issue tracker](https://github.com/pueo-labs/SeeFi/issues).

---

## 6. Physical Hardware Qualification Track (Owned Lab Equipment)

Physical hardware qualification runs are tracked strictly separately from offline software waves so synthetic/CI passes are never misrepresented as RF lab certification:

| Gate | Target Hardware | Runbook & Objective | Status |
|---|---|---|---|
| **HQ-1 (Gate G3)** | **HackRF Pro** (receive-only) | Windows x64 `HackRF Pro r1.2` (`fw 2026.01.3`) smoke test passed (`120 sweeps/s` @ 2.4 GHz, `12 GHz/s` @ 5 GHz, `0` drops/gaps). Remaining: attenuated CW frequency accuracy ($\pm 1$ bin), full stepped linearity table, USB disconnect recovery receipt ([bench-hackrf-qualification.md](bench-hackrf-qualification.md)). | **Partial (Smoke Pass)** |
| **HQ-2 (Gate G5)** | **ESP32-S3 / ESP32-C5** CSI link | $\ge 200\text{ Hz}$ sounding, calibrated vertical-cylinder fixture, Day-1 freeze → Spillover Gate ($\text{SRR} \ge 6\text{ dB}$) → $\ge 3\text{ hr}$ blind Day-2+ $\mathcal{H}_0$ holdout ([bench-csi-qualification.md](bench-csi-qualification.md)). Tools: `csi-freeze`, `csi-qualify`. | **Tools ready, pending hardware** |
| **HQ-3 (Gate G6)** | **8–12× ESP32** RTI mesh | Synchronized token-passing TDMA ring, 12 hr null-room soak ($\text{PDR} \ge 98\%$), through-drywall RMSE & 90% ring calibration audit ([hardware-mesh-guide.md](hardware-mesh-guide.md), [foundations/11](foundations/11-radio-tomography-and-inverse-scattering.md)). | **Tools ready, pending hardware** |
| **HQ-4 (Gate G7)** | **KrakenSDR** / Dual-RX SDR | 5-channel shared-LO noise-source phase drift audit + outdoor/indoor MUSIC AoA & TDOA verification; optional shared-LO dual-RX 2D gantry metallic-cross holography bench ([foundations/12](foundations/12-array-signal-processing-music-esprit-and-ftm.md), [foundations/13](foundations/13-rf-holography-sar-and-passive-bistatic-radar.md)). | **Tools ready, pending hardware** |

---

## 7. Documentation & Foundations Traceability

- **Verification & Visual Proof:** [visual-verification.md](visual-verification.md) · [spatial-3d-verification.md](spatial-3d-verification.md) · [csi-offline-verification.md](csi-offline-verification.md)
- **Hardware & Legal Guides:** [hardware-mesh-guide.md](hardware-mesh-guide.md) · [legal-and-responsible-use.md](legal-and-responsible-use.md) · [bench-hackrf-qualification.md](bench-hackrf-qualification.md) · [bench-csi-qualification.md](bench-csi-qualification.md)
- **Research & Design:** [research.md](research.md) · [how-wifi-sensing-works.md](how-wifi-sensing-works.md) · [visual-direction.md](visual-direction.md)
- **PhD Foundational Library (16 Monographs):** [docs/foundations/README.md](foundations/README.md) (`01`–`16`)
