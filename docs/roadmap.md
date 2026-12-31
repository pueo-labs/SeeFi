# Engineering Roadmap & Wave Schedule

> **Current status (`v0.18.0`+, Waves 0-51 complete):** all software gates pass in CI on Linux, macOS and Windows, with `0` external crates in `seefi-core`, `seefi-cli` and `seefi-web`. On `main` since `v0.18.0`, `seefi-core::rti` adds per-pixel Constant False Alarm Rate (CFAR), Adler-Taylor 2D random-field excursion thresholding, and iterative compact Fresnel CLEAN sidelobe deconvolution (`RtiCfarDiagnostics`, `verify_single_reading_cfar_suite`, wired into `seefi rti-verify`, `#8`) to recover single-reading RTI detections under heterogeneous link noise (`82.0% -> 89.2%` on synthetic 16-link UWB-style scenes, `90.8% -> 96.7%` on 12-node through-wall scenes) with `0/300` synthetic empty-room false hotspots across Gaussian, heterogeneous, quantized, and heavy-tailed stress regimes (rings remain uncalibrated pending unseen multi-person data). Version `0.18.0` adds time-frequency waterfall change and onset localization (`seefi ask-changes`, `seefi verify-change-query`, 8/8 offline gates and negative controls, `#45`, `#63`) and the unseen-recording sealed batch manifest, SHA-256 split-leakage guard, and 4-second Wilson/paired interval scorer (`seefi verify-sealed-queue --rehearsal`, `seefi score-sealed-queue`, `#23`, `#64`). Version `0.17.0` adds the opt-in `flash_margin` core API (`168/168` single-sweep flash recovery), duration-honest inspection readouts, and fast-path waterfall redraw (`#47`, `#61`). Version `0.16.0` adds RTI ring local mismatch, width spread, and proximity coupling modeling (`#8`, `#57`), canonical modality-parity verification and counterbalanced readability study scoring (`#3`, `#58`), and a pure-Rust Nexmon `.pcap` CSI reader with Brescia Section 5 held-out evaluation (`#7`, `#59`). Version `0.15.2` adds overlapping and gap-edge flash replay verification (`#47`), an unlit calibrated scalar 3D terrain view alongside Studio view (`#50`), linked keyboard waterfall change-timeline navigation (`#45`), a zero-dependency algorithm-agile PQ release manifest verifier (`#42`), and the frozen pre-opening sealed-motion queue plan and offline verifier (`#23`). The 0.15.0 browser viewer adds [keyboard navigation between synthetic Movie night sweeps and gaps](browser-viewer.md#explore-movie-night-with-the-keyboard). The 0.14.2 patch preserves integer microsecond tick differences in NPZ replays and rejects conversion overflow. Wave 51 completed a focused security & bug-hunt pass (`espectre.rs` strict host/path CRLF & chunk-trailer validation, `npz_csi.rs` checked offsets + entry/subcarrier/total-bytes caps + duplicate deduplication, `home_map.rs` `NaN` coordinate guard + duplicate/negative node ID rejection + render caps + control-char stripping, `wifi_advice.rs` backslash JSON escaping + render caps, `home_test.rs` strict SHA-256/tag/share firewall, `bench_cmds.rs` bounded file reads + preset-consistent `room-demo` + `--watch` bounds, `seefi-ui` clean replay thread `Drop` teardown), plus SHA-pinned `actions/checkout@v7.0.1` and `actions/download-artifact@v8.0.2`. Earlier Waves 45-50 shipped the Home Floorplan Studio, `wifi-map`, Browser Home Studio 2.0, hardened CRC-32 `.npz` reader (`#23`), and showcase stills. The solver, motion detectors and ranging have been tested on [published measurements](field-evidence.md): finding one person and measuring distance work, several people work partly, and motion detection is unproven. A receive-only HackRF Pro r1.2 smoke test has been run. No calibrated bench has, so HQ-1 to HQ-4 below remain open.

See [Legal, Regulatory, Safety & Responsible Use Notice](legal-and-responsible-use.md) before operating any live RF hardware.

---

## Next checks

Version 0.15.1 fixes a mismatch between the keyboard selection and the
cursor. Both now use the bin containing the selected frequency. Try the
[81-second example](browser-viewer.md#check-a-reading-in-the-first-scene).

1. [Independent readers](https://github.com/pueo-labs/SeeFi/issues/45) should try finding a change, identifying a gap and returning to the original view without sighted guidance. Record wrong answers and time to completion. Both the linked browser timeline (`change_nav`) and CLI time-frequency change localization (`seefi ask-changes`, `seefi verify-change-query`, 8/8 gates including quiet-baseline, steady-carrier, gap-uncertainty, narrow single-band, and multi-band controls) pass automated offline verification, but automated replays cannot tell us whether the announcements are understandable to daily screen-reader users.
2. [Short flashes](https://github.com/pueo-labs/SeeFi/issues/47) can fall between visible rows on a small screen. The [synthetic replay](flash-replay.md) retained 120 of 120 isolated flashes at 300 rows, and the opt-in `seefi_core::flash_margin` module (`--flash-margin-db` on `seefi render`) recovered 168 of 168 overlapping, gap-edge and gap-split events with explicit row-span duration readouts, zero duration errors, zero quiet-control false marks, and +5.9% to +14.0% quiet-window p95 overhead across 100, 300 and 600 rows. Next confirm p95 overhead on a dedicated idle machine and test whether independent readers can tell how long flashes lasted before changing the default.
3. Keep the hardware gates below separate. A match between two displays of synthetic data cannot establish calibration or real-world motion accuracy.

## 1. Locked Architectural Decisions (ADRs)

| ADR | Decision | Enforcement |
|---|---|---|
| **ADR-1 — Pure Rust First, Zero Python** | All DSP, inverse solvers, 2D/3D rasterization, PNG/SVG export, CLI, desktop GUI, and repository verification are written in safe Rust (`#![forbid(unsafe_code)]`, except the exports of the browser viewer; `unwrap`/`expect`/`panic` denied outside tests). Optional microcontroller companion sketches are pure C. | Automated CI gate (`seefi repo-check` forbids `.py` / Python tooling). |
| **ADR-2 — Minimal Dependencies** | **`0` external crates** in `seefi-core`, `seefi-cli` and `seefi-web`. `seefi-ui` uses strictly `winit` + `softbuffer` (`<= 120` transitive crates in `Cargo.lock`, zero GPU shader crates, zero Electron/Qt). | Automated CI gate (`seefi repo-check` inspects `Cargo.toml` & `Cargo.lock`). |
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
    W31 --> W33["Waves 33-37: v0.7.0-v0.10.0\nlive motion watch, layout planner,\nbrowser viewer, Bluetooth ranging"]
    W33 --> W38["Waves 38-40: v0.11.0\nseveral people, a case to solve,\nbug hunt and security review"]
    W38 -. "Owned Lab Hardware" .-> HQ["Physical Qualification\nHQ-1 HackRF CW | HQ-2 CSI | HQ-3 RTI | HQ-4 UCA"]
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

### Wave 33 — Motion detection put to the test (`v0.7.0`, `Done`; [issue `#7`](https://github.com/pueo-labs/SeeFi/issues/7) stays open)
- Two new detectors were tested on recordings nobody here had opened, with the scoring rule published first. Both missed their goal, and the results are [published](field-evidence.md).
- The third version needs no calibration and works on a live stream: `seefi watch-motion`. Its test data and scoring rule are fixed, but the 52 GB download is still to do.
- The 100 frames-per-second floor of `b1`–`b4` rejects more than half of real recordings made at a nominal 100 frames per second.

### Wave 34 — See what a layout covers before buying it (`v0.8.0`, `Done`; [issue `#9`](https://github.com/pueo-labs/SeeFi/issues/9))
- `plan-layout` maps where a person could be found, compares layouts and suggests the best place for one more node ([guide](planning-a-layout.md)).
- The prediction was compared with real measurements. It is close on average and unreliable for a single position ([evidence](field-evidence.md)).

### Wave 35 — SeeFi in a browser (`v0.9.0`, `Done`; [issue `#10`](https://github.com/pueo-labs/SeeFi/issues/10))
- One offline page opens `rtl_power`, `hackrf_sweep`, SigMF and SeeFi recordings on a computer or a phone ([guide](browser-viewer.md)). It draws the reference image byte for byte as the desktop does, and CI checks that.
- The 3D landscape no longer labels a hop or a gap before the moment it happens, and frequency labels no longer overlap on narrow images. Both fixes reach the desktop too.

### Wave 36 — Distance from Bluetooth tones (`v0.10.0`, `Done`; [issue `#12`](https://github.com/pueo-labs/SeeFi/issues/12))
- `field-ranging` turns published Bluetooth Channel Sounding tones into distances with an uncertainty. In a test planned in public, the median error was 0.2 m in sight and 0.6 m obstructed. The uncertainty goal was missed by 0.2 points when obstructed ([evidence](field-evidence.md)).
- The position solver no longer caps its stated uncertainty at 1.45 m.

### Wave 37 — 3D at 60 frames per second (`v0.10.0`, `Done`; [issue `#13`](https://github.com/pueo-labs/SeeFi/issues/13))
- Drawing text and blending pixels takes less time, and the images are identical to before. At 1280 × 760, the 95th percentile frame time is 8–14 ms in every 3D mode on a Ryzen 9 5950X (16 cores, about 20% busy with other work). 60 frames per second needs 16.7 ms. Slower laptops have not been measured.

### Wave 38 — Telling several people apart (`v0.11.0`, `Done`; [issue `#8`](https://github.com/pueo-labs/SeeFi/issues/8) stays open)
- Live radio tomography now places people instead of picking peaks from the image, and decides how many there are ([evidence](field-evidence.md)). `field-people` runs it on three published datasets.
- In a test planned in public, the rings held two and three people more than 90% of the time and the empty office stayed empty. One person in a second office was held only 72% of the time, so the test failed and the rings stay uncalibrated.
- The count was improved afterwards. That still needs a test on new data.

### Wave 39 — A story worth opening (`v0.11.0`, `Done`)
- The browser viewer has a mystery to solve, "Who killed movie night?". It teaches how to read a waterfall by tapping the suspects in it.
- The README starts with what SeeFi is for. [How SeeFi talks](voice.md) says where jokes go, and where they never do.

### Wave 40 — Bug hunt and security review (`v0.11.0`, `Done`)
- **Live radio tomography could show old data as live.** After a gateway restart, one garbled time or one stray byte, the picture froze or went blind. The tracker now follows a restart, needs a second packet before it believes a large jump in time, and reads any byte. The desktop app stops showing people when the mesh goes silent, and labels a recorded file as a replay.
- **Damaged or hostile files.** A few hundred bytes could ask for gigabytes of memory or run for minutes. Sweep recordings, room files and MAT files now have limits, and text from files can no longer send commands to the terminal. Room files are limited to 50 m and 32 nodes.
- **Releases.** Only the last release job can write to the repository, every action is pinned to a commit, and each file is signed with where it was built. From `v0.11.0`, `gh attestation verify <FILE> --repo pueo-labs/SeeFi` checks it; `v0.11.1` adds automatic `gh attestation verify` enforcement in `install.sh`/`install.ps1` (with honest SHA-256-only fallback when `gh` is absent or unauthenticated) and draft-before-publish immutable releases.
- **Installer.** It stops if it cannot back up the installed version. Before, two failures together could delete it.
- **Smaller fixes.** `rtl_power` scans survive the autumn clock change, and the browser viewer zooms around the pointer and shows errors during a case.

### Waves 41–44 — Home Floorplan Studio, Case 002, ESPectre stream, home-test & bug fixes (`v0.12.0`, Done)
- **Wave 41 (bug fixes & hygiene):** Daily Dependabot (`.github/dependabot.yml`, `#32`), installer MSRV `1.88` + CI drift guard in `repo-check` (`#30`), honest OS Wi-Fi scan list with `BinSample::Missing` unmeasured floor and real measured timestamps + gaps (`#26`, `#27`), `b7-motion-share` primary support in `csi-freeze`/`csi-qualify` (`#28`), and paced `seefi-ui --live-rti` replay with `log_ts_ms`, bounded channel, `Space` pause, `X` speed, and `REPLAY ENDED` (`#29`).
- **Wave 42 (connectivity & renewable evidence):** Zero-dep ESPectre V8 HTTP CSI reader (`--espectre`, `#24`) with `device_id` scrubbing, sequence-gap tracking, and HTTP `409` handling; privacy-safe consenting `seefi home-test seal|score` (`#25`) with single-use marker and strict unknown-key receipt rejection.
- **Wave 43 (Home Floorplan Studio & fun utilities):** Pure-Rust `home_map.rs` (presets, room/wall/zone JSON, activity-log tracker, transparent RGBA diagram overlay), **Case 002 ("Who ran to the front window at 2:14 PM?")** on real Wilson–Patwari RTI physics, `wifi_advice.rs` (`seefi home-wifi`), `seefi room-demo`, `seefi room-replay`, `seefi verify-home`, browser viewer **Home Map** mode (offline floorplan upload, sensor editor, coverage preview, clickable activity log with local notes), and desktop Mode 3 `[V]` 2D floorplan toggle.
- **Wave 44 (`v0.12.0` release):** Added [home-floorplan.md](home-floorplan.md), updated README and responsible-use docs, verified all CI gates across Linux/macOS/Windows, and published `v0.12.0`.

---

## 5. What would make SeeFi ten times better

SeeFi shows radio that people cannot see, and says plainly how far the picture can be trusted. Its weak point is that most of its proof comes from signals it made itself. The next waves aim at that first, then at reaching more people.

| Priority | Theme | Why |
|---:|---|---|
| **1** | **Detect real motion reliably** | `watch-motion` looks good on the data it was designed on. It still has to pass a test on unseen data. |
| **2** | **Uncertainty that holds on real data** | Better with several people since Wave 38. The ring still fails for one person in one of two offices. |
| **3** | **Say what a setup can see before anyone buys it** | Done in Wave 34 with `plan-layout`. It needs checking against more real rooms. |
| **4** | **Run in a browser with nothing to install** | Done in Wave 35 for recordings. |
| **5** | **Open the recordings people already have** | Done in Wave 32 for `rtl_power` and SigMF. |
| **6** | **Bluetooth Channel Sounding ranging** | Done in Wave 36 on published recordings. Real boards are still untested. |
| **7** | **Smooth 3D on ordinary laptops** | Done on a 16-core desktop in Wave 37. Laptops have not been measured. |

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

- **Verification & Visual Proof:** [visual-verification.md](visual-verification.md) · [spatial-3d-verification.md](spatial-3d-verification.md) · [csi-offline-verification.md](csi-offline-verification.md) · [release-authenticity.md](release-authenticity.md)
- **Hardware & Legal Guides:** [hardware-mesh-guide.md](hardware-mesh-guide.md) · [legal-and-responsible-use.md](legal-and-responsible-use.md) · [bench-hackrf-qualification.md](bench-hackrf-qualification.md) · [bench-csi-qualification.md](bench-csi-qualification.md)
- **Research & Design:** [research.md](research.md) · [how-wifi-sensing-works.md](how-wifi-sensing-works.md) · [visual-direction.md](visual-direction.md)
- **PhD Foundational Library (16 Monographs):** [docs/foundations/README.md](foundations/README.md) (`01`–`16`)
