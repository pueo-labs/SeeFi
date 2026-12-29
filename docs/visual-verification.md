# Visual Verification & Gate G1 Stills

> **Epistemic Status:** All images and summaries below are generated deterministically from **`seefi_canonical_v1` (`SYNTHETIC`)** by `seefi-core` + `seefi-cli` (`0` external crates, pure Rust). **These are synthetic acceptance fixtures, never evidence of a live radio sensor.**

Reproduce every still and verify bit-exact SHA-256 parity locally:

```sh
cargo run --locked --release --bin seefi -- verify --out-dir ./gate-g1-out
```

---

## 1. Signature Hero View (`1440 × 860`, `seefi-radio-light`)

![SeeFi canonical synthetic hero view](assets/hero.png)

- **Studio-Metrology Instrument Engine (Pure Rust, `0` external crates):** Anti-aliased SDF geometric Swiss/DIN vector typography (`seefi-core::font`), anodized rounded provenance & mode pills (`SYNTHETIC`, `REPLAY` / `FROZEN`), right-aligned discoverable `[SPACE] FREEZE` and `[?] HELP` buttons, recessed `#050A13` 1D optical cavity with smooth vertical gradient underfill, honest derived **Max-Hold** whisper contour across visible sweeps, capsule-smoothed `1.75 px` Oklab live trace, target reticle ring with translucent floating readout card, and a dedicated right-margin calibrated vertical colorbar with a live median noise-floor caret.
- **High-Resolution Synthetic Features (`seefi_canonical_v1`: `1,024` bins @ `78.125 kHz` × `320` slots @ `50 ms`):**
  1. Steady narrowband CW carrier at `2415.0 MHz` (`-46.0 dBFS (uncal)`) with authentic Hann mainlobe, `-31.5 dB` first sidelobes, and phase-noise skirt, locked under the shared translucent amber crosshair & reticle (`-45.71 dBFS (uncal)` at `t = 15.95 s`).
  2. Deterministic frequency hop from `2437.0 MHz` → `2462.0 MHz` at exact timestamp `t = 7.500 s` (note how the pre-hop carrier at `2437 MHz` remains honestly traced in the derived `MAX-HOLD` contour above its waterfall track).
  3. Wideband flat-top raised-cosine OFDM-like pulsed bursts at `2448.0 MHz` (`-56.0 dBFS (uncal)`, `~6 MHz` wide with multi-subcarrier texture and adjacent-channel skirts) plus periodic telemetry pulses (`2471.0 MHz`) and faint distant channel-1 bursts (`2407.0 MHz`).
  4. Persistent weak track at `2426.0 MHz` (`+5.0 dB` above the `-92.0 dBFS (uncal)` noise floor, exceeding JND at the default `60 dB` span).
  5. Explicit blackout gap `[10.000 s, 11.200 s)` rendered in matte graphite with `45°` hairlines, crisp top/bottom boundary rules, warm-amber left-gutter bar, and a rounded glass-dark pill (`GAP · 1.20 s · FIXTURE GAP · NO SAMPLES`) — never filled as zeros or noise.

---

## 2. Paused Inspection at Hop, Active Wideband Burst & Gap (`1440 × 860`, `FROZEN` @ `t = 12.00 s`)

![SeeFi paused at hop and gap](assets/paused-hop-gap.png)

Cursor locked on the post-hop carrier (`2462.000 MHz`, uncalibrated dBFS at `t = 12.00 s`) with amber `II FROZEN` & `[SPACE] RESUME` controls active. At `t = 12.00 s`, the 1D optical cavity simultaneously captures all four RF morphologies: steady CW (`2415 MHz`), weak `+5 dB` beacon (`2426 MHz`), active wideband flat-top OFDM burst (`2448 MHz`), post-hop carrier (`2462 MHz`), and ghostly pre-hop `MAX-HOLD` history (`2437 MHz`) directly above the explicit `1.20 s` gap band.

---

## 3. Compact Viewport (`800 × 600`) & High-Contrast Monochrome Parity

### Compact `800 × 600` (`seefi-radio-light`, cursor on `+5 dB` weak track)

![SeeFi compact 800x600 view](assets/compact-800x600.png)

### High-Contrast Monochrome (`800 × 600`, CIE-$Y$-matched `seefi-mono`)

![SeeFi high-contrast monochrome view](assets/high-contrast-mono.png)

Every feature — steady carrier, frequency hop, wideband OFDM bursts, `+5 dB` weak track, calibrated noise-floor caret, and achromatic hatched gap band — remains legible with zero hue dependence (verified strictly monotonic across all 256 LUT entries under 100%-severity Machado 2009 protanopia, deuteranopia, and tritanopia projections).

---

## 4. Matched Non-Visual Textual Summary (`seefi summarize`)

Generated from the exact same `SpectrumTimeline` data model that feeds the rasterizer:

```text
SEEFI SPECTRUM SUMMARY
================================================================
SOURCE        SYNTHETIC     SENSOR_EVIDENCE  no (synthetic fixture)
UNITS         dBFS (uncal)
BAND          2.400000 GHz .. 2.480000 GHz  (BIN 78.125 kHz)
WINDOW        0.000 s .. 15.950 s  (SWEEPS 296, GAPS 1)
LEVELS        FLOOR  -91.99  IQR  2.03  MAX  -45.63 dBFS (uncal)
QUALITY       CLIPPED 0  MISSING 0  GAIN_STEPS 0  QUARANTINED 0
----------------------------------------------------------------
ACQUISITION GAPS (explicitly unmeasured, never filled as quiet)
   10.000 s ..  11.200 s  ( 1.200 s)  FIXTURE GAP
----------------------------------------------------------------
DETECTED SPECTRAL TRACKS / PEAKS
       FREQUENCY      MEDIAN         MAX   OCCUPANCY
    2.415000 GHz      -45.99      -45.63      100.0%
    2.437031 GHz      -48.64      -47.71       51.4%
    2.462031 GHz      -89.11      -47.72       49.3%
    2.446563 GHz      -91.68      -55.36       18.9%
    2.471016 GHz      -92.00      -63.31       10.8%
    2.426016 GHz      -87.18      -84.64       95.9%
----------------------------------------------------------------
DETECTED FREQUENCY HOPS
  t =   7.500 s : 2.437031 GHz -> 2.462031 GHz  (post-hop -48.63 dBFS (uncal))
================================================================
```

Vector 1D trace export (with optical gradient underfill & Max-Hold contour): [assets/trace.svg](assets/trace.svg).

---

## 5. Verified Deterministic Digests (Wave 7 / Gate G1)

| Artifact | Dimensions / Format | SHA-256 Prefix |
|---|---|---|
| `seefi_canonical_v1.seefi-bin` | Paired binary replay (`1.53 MB`, `1024 × 296`) | `8e70ff1a07e2` |
| [assets/hero.png](assets/hero.png) | `1440 × 860` PNG (`926 KB`) | `d08e0c6a4ce20b1f` |
| [assets/paused-hop-gap.png](assets/paused-hop-gap.png) | `1440 × 860` PNG (`734 KB`) | `a24a9399b71f2513` |
| [assets/compact-800x600.png](assets/compact-800x600.png) | `800 × 600` PNG (`404 KB`) | `5439a5a023f34980` |
| [assets/high-contrast-mono.png](assets/high-contrast-mono.png) | `800 × 600` PNG (`347 KB`) | `3304fe9719767fc7` |
| [assets/zoomed-hop-help.png](assets/zoomed-hop-help.png) | `1440 × 860` PNG (`292 KB`) | `f9eb41e35a8e3cae` |
| [assets/trace.svg](assets/trace.svg) | Vector SVG (`41.3 KB`) | `ef084e69fad66649` |

---

## 6. Desktop Viewer (`seefi-ui`, Issue `#3`) — Gate G2 Benchmark & Zoom View

![SeeFi zoomed frequency hop with optional keyboard help overlay](assets/zoomed-hop-help.png)

The zoomed frame uses the canonical fixture from 2450 to 2470 MHz, frozen at 12 seconds with the cursor at 2462 MHz and keyboard help open. The [keyboard example](browser-viewer.md#check-a-reading-in-the-first-scene) uses a separate synthetic recording.

### Short capture: the hop, then the gap

![SeeFi replay of a carrier hopping to 2462 MHz, then a frozen view with a labelled 1.20 s gap](assets/hop-gap-capture.png)

An animated PNG of the synthetic fixture in real time. The cursor sits on 2462 MHz, where the carrier arrives after its hop. The last frame is frozen and shows the gap, which is hatched and labelled instead of being filled in. Recreate it with:

```sh
seefi verify --out-dir ./out
seefi render-capture ./out/seefi_canonical_v1.seefi-meta.json --out capture.png \
  --frames 9 --width 720 --height 540 --cursor-mhz 2462
```

`seefi-ui` binds `seefi-core`'s exact CPU rasterizer to a minimal native OS window using **`winit 0.30` + `softbuffer 0.4`** (only 2 direct crates, `#![forbid(unsafe_code)]`, `seefi-core` and `seefi-cli` remain strictly at `0` external crates). Wave 7 adds `MouseWheel` zoom, `Up`/`Down`/`PageUp`/`PageDown` frozen time-scrubbing, separate active `playhead_ms` vs `FROZEN` state, and `--live-hackrf` ephemeral live streaming mode.

### Measured Sustained-Replay Redraw Latency (`seefi-ui --bench`, Release, Windows x64 Host)

| Profile | Resolution | TTFMF | `p50` | `p95` | `p99` | `max` | 60 Hz (`16.6 ms`) Budget |
|---|---:|---:|---:|---:|---:|---:|:---:|
| `compact-800x600` | `800 × 600` | `5.69 ms` | `3.83 ms` | `4.11 ms` | **`4.18 ms`** | `4.95 ms` | Pass (4.0× margin) |
| `mono-800x600` | `800 × 600` | `6.11 ms` | `3.76 ms` | `4.33 ms` | **`4.42 ms`** | `4.49 ms` | Pass (3.8× margin) |
| `hero-1440x860` | `1440 × 860` | `6.73 ms` | `6.36 ms` | `9.11 ms` | **`9.21 ms`** | `9.26 ms` | Pass (1.8× margin) |
| `fhd-1920x1080` | `1920 × 1080` | `9.05 ms` | `8.23 ms` | `9.75 ms` | **`11.17 ms`** | `11.53 ms` | Pass (1.5× margin) |

- **Bit-exact headless/desktop parity:** `seefi-ui`'s frozen `1440 × 860` frame matches [assets/paused-hop-gap.png](assets/paused-hop-gap.png) (`sha256=a24a9399b71f2513`) identically.
- **GPU escalation verdict:** Not triggered—even with anti-aliased SDF typography, capsule-smoothed 1D curves, derived Max-Hold contour, optical gradient underfill, and a `1,024`-bin × `320`-sweep timeline, pure CPU `softbuffer` stays solidly below the 60 Hz (`16.6 ms`) frame budget at Full HD with zero GPU shader or driver complexity.
- **Linux host qualification note:** CI executes `seefi-ui --bench` on `ubuntu-latest`, `macos-latest`, and `windows-latest` on every commit; visual-window ergonomic testing on a physical Linux Wayland/X11 monitor remains part of local bench sign-off.
- **Independent interpretation check (`#3`):** See [Waterfall readability study protocol](waterfall-readability-study.md) (`seefi readability-study`) for the matched-fact modality parity check and counterbalanced visual-vs-text scoring protocol (no independent human viewers have run it yet).
