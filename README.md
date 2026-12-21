# SeeFi

**Look, ma, no camera.** A local-first, pure-Rust 2D + 3D radio physics and Wi-Fi sensing workstation (`pueo-labs/SeeFi`, formerly `roomwave`).

![SeeFi canonical synthetic spectrum waterfall and aligned 1D trace](docs/assets/hero.png)

> *Deterministic offline **`SYNTHETIC`** acceptance fixture (`seefi_canonical_v1`: `1,024` bins @ `78.125 kHz` × `320` slots @ `50 ms`) rendered directly by zero-dependency `seefi-core` (anti-aliased SDF geometric typography, `seefi-radio-light` Oklab luminance ramp, derived `MAX-HOLD` whisper contour, calibrated right-margin colorbar with noise-floor caret, steady & hopping narrowband carriers, wideband OFDM-like bursts, `+5 dB` weak track, and an explicit matte hatched gap band). Synthetic fixtures are never evidence of a physical sensor.*

## Physically Honest 3D RF Visualization Modes (Pure Rust, Zero GPU Crates)

Click the bottom 7-mode dock or press **`1`–`7`** in `seefi-ui` to switch live between the 2D Studio Spectrum and all **six** pure-Rust 3D radio physics engines (exact Reverse-Z `1/z` depth buffer, 360° mouse-drag orbit, `T` turntable auto-orbit, scroll zoom, HUD toasts, live animation, zero camera training or fake human silhouettes). Press **`?`** for the control card. While that card is open, other keys do not change the view.

![SeeFi 3D spectral terrain](docs/assets/terrain-3d.png)

Mode `2` is a peak-preserving `(Freq × Time × Power)` topography with carved unbridged gap canyons. It works with **`$0` laptop Wi-Fi**, **1 SDR**, or offline replay.

| Key | Mode | Caption |
|---|---|---|
| `2` | 3D terrain | Peak-preserving `(Freq × Time × Power)` topography with carved unbridged gap canyons. |
| `3` | Through-wall RTI | Wilson–Patwari Tikhonov-MAP across **12 ESP32 nodes / 66 links** (`0.110 m` synthetic through-wall error with 26% dropped links; see [real-data results](docs/field-evidence.md)). |
| `4` | Emitters | 802.11mc FTM (`0.156 m` error), ambiguity-free 5-element KrakenSDR UCA MUSIC (`0.74°`), DF triangulation, and hyperbolic TDOA (`7.7 cm`). |
| `5` | Fresnel wavefield | Nested `2.437 GHz` Fresnel ellipsoids, Method-of-Images wall/ceiling/floor bounces, and bistatic phase-sensitivity fringes. |
| `6` | Wi-Fi holography | Two-antenna `5.800 GHz` holography, zero-dep `ASM-2D` + `TDBP-3D`, Snell slab compensation, and `[` / `]` depth focusing. |
| `7` | Passive radar | ECA, CAF, CLEAN, a mechanical-rotor STFT, and sub-thermal CP-CAF. The fixture is not a person. |

The six mode stills, with these captions, are on [3D spatial & EM physics verification](docs/spatial-3d-verification.md). 2D studio stills stay in [visual verification](docs/visual-verification.md).

## Quick install (1 command)

**macOS & Linux:**
```sh
curl -fsSL https://raw.githubusercontent.com/pueo-labs/SeeFi/main/scripts/install.sh | sh
```

**Windows (PowerShell):**
```powershell
irm https://raw.githubusercontent.com/pueo-labs/SeeFi/main/scripts/install.ps1 | iex
```

Linux x86_64 release binaries are built in Ubuntu 22.04 (glibc 2.35). That floor starts on Ubuntu 22.04, Debian 12, Ubuntu 24.04, and Debian 13. Both installers run `seefi --version` and `seefi-ui --version` before replacing either file. If a downloaded release cannot start, or the second file cannot be replaced, the command exits non-zero and leaves the current binaries and `PATH` unchanged. A missing or unusable release does not build from source unless `SEEFI_FROM_SOURCE=1`. `seefi verify` replays a synthetic fixture. It does not qualify a physical radio or a room.

## Quick start (Zero extra hardware required!)

Run live on your own laptop's built-in Wi-Fi card right now (MAC addresses hashed with an ephemeral session nonce; SSIDs hidden by default), explore all seven 2D + 3D workstation modes, or plug in real ESP32 / HackRF hardware:

```sh
seefi scan-wifi                                # Zero-hardware live OS Wi-Fi scan (Windows/macOS/Linux)
seefi-ui --live-wifi                           # Live scrolling 2D & 3D spectrum ([B] switches 2.4/5/6 GHz)
seefi walkaround-localize survey.csv --out map.png  # Walk-around RSSI AP localizer (Gudmundson CRLB)
seefi-ui                                       # Keys 1-7 or dock | Drag / [T] orbit | [C]/[F] Mode 7 | ? help
seefi-ui --mode radar                          # Launch directly into Mode 7 Passive Bistatic Wi-Fi Radar
seefi-ui --live-rti <MESH_LOG.csv>             # Stream recorded/piped ESP32 through-wall RTI telemetry
seefi import-sigmf rec.sigmf-meta --stem rec   # Open a SigMF recording (also: import-rtl-power scan.csv)

# Run all built-in offline physics, radar, tracker & ingestor verification suites:
seefi doctor && seefi verify && seefi rti-verify && seefi localize-verify
seefi holo-verify && seefi radar-verify && seefi track-verify && seefi verify-rti-stream && seefi verify-wifi-scan
```

## Does it work on real radio?

Partly. Most checks in this repository use synthetic signals, so SeeFi is also run on measurements of real people that other researchers published:

- **Finding people by radio tomography works.** Single people were placed within 0.10–0.35 m using default settings and averaged readings. With two or three people the error was about 0.5–0.7 m.
- **Motion detection is not good enough yet.** The best detector caught 5 of 9 real motion blocks. On synthetic data all four catch every radial motion.

These are other people's recordings and qualify no hardware. Methods, limits and commands are in [field evidence](docs/field-evidence.md).

## Two strictly separated tracks

- **Spectrum & 3D Spatial Visualization (Issues `#2` & `#3`):** see signal energy in 2D and 3D with recorded/synthetic input, zero-hardware live OS Wi-Fi scanning, receive-only HackRF Pro, multi-node ESP32 RTI meshes, or coherent UCA/dual-RX SDRs. Honest units (`dBFS (uncal)` unless calibrated), explicit acquisition gaps, explicit uncertainty regions, zero raw I/Q retention.
- **Motion (Issue `#1`):** separately test Wi-Fi channel measurements (CSI) on a consented owned lab link using transparent non-ML baselines and a calibrated mechanical fixture. Report uncertainty and abstention (`change detected` / `no change detected` / `unavailable`), never an X-ray view or a claim that a quiet room is empty.

## Documentation

- [Legal, Regulatory, Safety & Responsible Use Notice](docs/legal-and-responsible-use.md) — warranty disclaimer, FCC/ETSI/ISED RF compliance, consent & privacy boundaries, and SDR front-end hardware input-power safety.
- [Hardware & Live Sensing Guide (Zero Python)](docs/hardware-mesh-guide.md) — `$0` laptop Wi-Fi scanning & walk-around localization, copy-pasteable pure-C ESP-NOW firmware for an 8–12 node through-wall ESP32 RTI mesh (`seefi live-rti`), ESP32-S3/C5 CSI bench (`seefi live-csi`), and HackRF Pro / KrakenSDR notes.
- [Opening recordings from other tools](docs/opening-recordings.md) — RTL-SDR `rtl_power` scans, SigMF recordings and `hackrf_sweep` files.
- [Field evidence](docs/field-evidence.md) — SeeFi's solver and motion detectors tested on published recordings of real people.
- [3D spatial & EM physics verification](docs/spatial-3d-verification.md) — mathematical derivations, 6-gate holography, 6-gate passive radar, 5-gate Kalman/Student-$t$/Hungarian/RF-SLAM tracker, 5-element KrakenSDR UCA MUSIC + DF triangulation + hyperbolic TDOA, and pure-CPU 3D redraw benchmarks.
- [2D visual verification, Gate G1 stills & desktop benchmarks](docs/visual-verification.md) — `1440×860` studio-metrology hero, paused hop/burst/gap, zoomed help overlay, `800×600`, high-contrast monochrome, matched textual summary, and `seefi-ui` `p99` redraw latency.
- [Engineering roadmap & wave schedule](docs/roadmap.md) — locked ADRs, completed Waves 0–32 (`v0.6.0`), and physical hardware qualification track.
- [HackRF Pro receive-only bench qualification runbook](docs/bench-hackrf-qualification.md) — receive-only `hackrf_sweep` adapter, recorded Windows x64 `HackRF Pro r1.2` (`fw 2026.01.3`) smoke test (`120 sweeps/s` @ 2.4 GHz, `12 GHz/s` @ 5 GHz, `0` drops/gaps), and open calibrated-CW Gate G3 checklist.
- [Track 2 offline CSI verification & Gate G4 baselines](docs/csi-offline-verification.md) — 4 frozen zero-dep non-ML baselines (`b1-espectre-mvs`, `b2-rmt-eigen`, `b3-widetect-acf`, `b4-cusum-glrt`), cross-day Garwood/Clopper–Pearson evaluation, spillover gate, and abstention verification on synthetic physics fixtures.
- [Consented lab ESP32-S3 / ESP32-C5 CSI bench runbook](docs/bench-csi-qualification.md) — MAC-scrubbing USB-UART streaming ingestor, calibrated vertical-cylinder fixture, multi-day holdout & spillover gate protocol (physical hardware bench run pending owned equipment).
- [Research and test plan](docs/research.md) · [How Wi-Fi sensing works](docs/how-wifi-sensing-works.md) · [Visual direction](docs/visual-direction.md).
- [PhD-level foundational library](docs/foundations/README.md) — **16 monographs (~10,400 lines)** covering RF propagation, SDR spectral estimation, Wi-Fi CSI/802.11bf, detection theory & privacy, perceptual color science, harmonic/inverse math, EM scattering, art in technology, open-source teardown, minimal-dependency Rust architecture, Radio Tomographic Imaging & inverse scattering, MUSIC/ESPRIT/SpotFi/FTM array processing, Wi-Fi holography & passive radar, zero-dep safe-Rust 3D rendering, multi-sensor RF fusion/Kalman tracking/RF-SLAM, and cyclostationary spectrum sensing & RF fingerprinting limits.

## Legal, Regulatory & Responsible Use Notice

> **Provided "AS IS" for educational, scientific, and hobbyist RF experimentation only** (MIT OR Apache-2.0). **Not certified or suitable for life-safety, medical/vital-sign monitoring, intrusion/security alarms, emergency response, or covert/non-consensual surveillance.** Operate live SDR, Wi-Fi, or ESP32 sensing strictly inside owned or explicitly consented spaces and in compliance with local RF & privacy laws (FCC Part 15, ETSI/CE, ISED, etc.). Never connect transmitters directly to an SDR RX port without adequate attenuation (keep a HackRF input at or below `-5 dBm`). See [docs/legal-and-responsible-use.md](docs/legal-and-responsible-use.md) for full terms, safety rules, and privacy boundaries.

Pure-Rust, minimal-dependency architecture: **`0` external crates** in `seefi-core` + `seefi-cli`, and only **`winit` + `softbuffer`** in `seefi-ui` (`#![forbid(unsafe_code)]`, zero GPU crates, zero Python anywhere in the repo or CI — enforced automatically by `seefi repo-check`). No account, telemetry, background capture, sharing, or Electron.

**Status:** `v0.6.0`, Waves 0–32. CI checks Linux, macOS and Windows. A HackRF Pro r1.2 smoke test has been run on Windows. No calibrated bench has: HackRF frequency accuracy, ESP32 motion detection, the ESP32 mesh and coherent arrays all remain unqualified. The tools to record and judge those bench runs are included (`csi-freeze`, `csi-qualify`, `hackrf-cw`, `rti-soak`, `rti-accuracy`, `array-phase`).
