# 3D Terrain: Studio vs. Calibrated Views

SeeFi's Mode 2 3D Topographic Spectral Landscape now provides two explicitly labeled presentations of the exact same peak-retained 3D spectrum geometry, camera pose, time span, locked dB LUT, gap mask, and `WindowSummary` annotations ([issue #50](https://github.com/pueo-labs/SeeFi/issues/50)):

1. **Studio (`TerrainViewMode::Studio`, default):** expressive Gouraud-lit Oklab topography with iso-time ridge hairlines and additive volumetric glow along high-energy crests.
2. **Calibrated (`TerrainViewMode::Calibrated`):** measurement-oriented unlit scalar surface that interpolates the normalized scalar perspective-correctly across each triangle and evaluates `PaletteLut` directly per pixel, with a subdued neutral plinth, optional value-derived iso-dB contour hairlines at the 25% / 50% / 75% colorbar ticks, and zero lighting distortion or additive crest glow on measured data.

## Selecting the View

- **Headless CLI:** `seefi render-3d terrain --out terrain-cal.png --calibrated` (add `--no-contours` to omit the iso-dB contour hairlines; omit `--calibrated` for the default Studio view).
- **Desktop GUI (`seefi-ui`):** in Mode 2 (`3D TERRAIN`), press `V` to toggle between `STUDIO (LIT)` and `CALIBRATED (UNLIT LUT)`. Click any point on the terrain surface or gap canyon to reconcile directly to the retained spectral bin or gap (`inspect_terrain_pixel`), never by inverting a shaded pixel color.

## Epistemic Guarantees

- **Same geometry and peak retention:** both views share `TerrainMesh`, retaining positive-peak values across both frequency bins and row time buckets so one-sweep bursts are not dropped between grid rows.
- **Unbridged gaps and missing bins:** explicit acquisition gaps and `BinSample::Missing` cells emit zero bridging triangles (`triangles_bridging_gaps == 0`), remain visually distinct from quiet floor, and report `POWER UNKNOWN (UNBRIDGED)` on click inspection.
- **Honest units and provenance:** uncalibrated replays remain labeled `dBFS (uncal)` with explicit `SYNTHETIC` / `REPLAY` / `LIVE` provenance badges; neither view claims calibrated `dBm` without an in-band `CalibrationState::Calibrated`.
- **Exact click/readout reconciliation:** `inspect_terrain_pixel` returns the exact retained `BinSample`, frequency bounds, monotonic timestamp, and unit identically in both Studio and Calibrated views.

## Deterministic Go/No-Go Comparison

Run the deterministic verification fixture (`2400..2488 MHz`, `704` bins at `125 kHz`, two bit-symmetric equal-power mirror slopes, one-sweep burst at `2150 ms`, strong `-42 dBFS` and weak `-82 dBFS` peaks, `2466 -> 2478 MHz` hop at `4000 ms`, and explicit `5200..6200 ms` gap followed by `-92 dBFS` quiet floor):

```sh
cargo run --release --locked -p seefi-core --example terrain_compare
```

Measured on Windows x64 (`seefi-core 0.15.1`, pure Rust zero external crates):

| Check | Studio (lit) | Calibrated (unlit scalar) |
|---|---|---|
| Mirror slopes at `-73.37 dBFS` (`yaw = -25 deg`) | `A=#356C73`, `B=#306369` (`24` L1 delta, `19` LUT err) | `A=#346A71`, `B=#346A71`, `LUT=#346A71` (`0` delta, `0` LUT err) |
| Mirror slopes at `-73.37 dBFS` (`yaw = +25 deg`) | `A=#336B73`, `B=#306369` (`21` L1 delta, `19` LUT err) | `A=#326971`, `B=#346A71`, `LUT=#346A71` (`3` L1 sub-pixel delta) |
| Triangles bridging gaps | `0` of `28,700` | `0` of `28,700` |
| Gap vs. quiet floor (`#22262D` vs. `#081D34`) | Distinct (`42` L1), gap pick returns `Gap` | Distinct (`42` L1), gap pick returns `Gap` |
| One-sweep burst (`2150 ms`, `-44 dBFS`) | Retained and reconciled identically | Retained and reconciled identically |
| Native vs. headless SHA-256 parity | Bit-exact | Bit-exact |
| High-contrast `Mono` palette | Verified at `320x240` and `1440x860` | Verified at `320x240` and `1440x860` |
| `1440x860` draw time (`p50` / `p95`, 20 frames) | `33.98 ms` / `44.64 ms` | `37.44 ms` / `43.28 ms` |
| `1280x760` `seefi-ui --bench` (`p50` / `p95`, 60 frames) | `12.56 ms` / `14.18 ms` | `9.73 ms` / `11.27 ms` |
| Mesh + framebuffer/Z-buffer memory (`1440x860`) | `1,303.5 KiB` mesh + `8.27 MiB` fb/zbuf | `1,303.5 KiB` mesh + `8.27 MiB` fb/zbuf |

## Open Items

- Independent human reader comparison of weak/equal peak localization and edge clarity across `320x240` and `1440x860` remains open in [#50](https://github.com/pueo-labs/SeeFi/issues/50) before changing any default presentation or expanding to Modes 3-7 (RTI, holography, radar).
