# HackRF Pro Receive-Only Bench Qualification Runbook (Issue `#2`)

> **Epistemic Status:** Software adapter & subprocess fault-handling verified across Linux, Windows, and macOS in CI (`seefi verify-live-adapter`). **Partial physical hardware smoke pass recorded on Windows x64 (`HackRF Pro r1.2`, `fw 2026.01.3`, see §3 below).** Formal calibrated-CW frequency accuracy ($\pm 1$ bin on attenuated bench coax), intentional USB disconnect receipt, and Linux host bench qualification remain open before marking Gate G3 fully qualified. Read [Legal, Regulatory, Safety & Responsible Use Notice](legal-and-responsible-use.md) (especially the `-5 dBm` input limit) before connecting any coax or antenna.

---

## 1. Architectural Safety & Privacy Invariants

The Wave 4 live adapter ([crates/seefi-core/src/live_hackrf.rs](../crates/seefi-core/src/live_hackrf.rs)) enforces Issue `#2`'s hard boundaries by construction:

- **Receive-only process boundary:** Invokes stock vendor `hackrf_sweep` via `std::process::Command` with validated frequency (`0..=7100 MHz`), bin width (`2_445..=5_000_000 Hz`), and RX gain flags (`-a`, `-l`, `-g`) only. Zero TX flags, zero firmware flashing, zero `libusb`/`libhackrf` C-FFI in Rust.
- **No raw I/Q or packet payload retention:** Only aggregate frequency-bin dBFS rows enter `seefi-core`; live memory buffers are ephemeral by default and write paired aggregate receipts (`.seefi-meta.json` + `.seefi-bin`) **only** when `--record-out <DIR>` is passed explicitly.
- **Honest gaps and uncalibrated units:** Every live sweep carries `SourceKind::Live` and `PowerUnit::UncalibratedDbfsRel` (`dBFS (uncal)`). Backpressure overflows, pipe stalls, and USB disconnects emit explicit `AcquisitionGap` bands (`BACKPRESSURE DROP`, `STREAM STALL`, `DEVICE DISCONNECT`).
- **RAII child cleanup:** Dropping `LiveSweepSession` immediately kills and reaps `hackrf_sweep`, preventing orphaned background processes.

---

## 2. Linux Bench Qualification Checklist (Owned Equipment)

Qualify on a named Linux host with official `hackrf-tools` installed (verified firmware/host API match for HackRF Pro *Praline*):

1. **Enable hardware TX-disable** (when supported on HackRF Pro) before attaching any coax or antenna.
2. **Verify vendor CLI independently:**
   ```sh
   hackrf_info
   hackrf_sweep -f 2400:2480 -w 500000 -l 16 -g 20 -N 2
   ```
3. **Known-frequency attenuated CW verification (bench coax + pad, before any antenna):**
   ```sh
   seefi live-hackrf --low-mhz 2400 --high-mhz 2480 --bin-hz 250000 \
     --lna 16 --vga 20 --max-sweeps 40 --record-out ./bench-cw-receipt
   seefi summarize ./bench-cw-receipt/hackrf_live_bench.seefi-meta.json
   seefi render ./bench-cw-receipt/hackrf_live_bench.seefi-meta.json \
     --out ./bench-cw-receipt/bench-cw.png
   ```
   - Run `seefi hackrf-cw ./bench-cw-receipt/hackrf_live_bench.seefi-meta.json --cw-mhz <F>`. Every sweep must show an unclipped carrier within $\pm 1$ bin of the known frequency. The whole span is searched, so a stronger spur fails the check.
   - For the linearity table, record one session per attenuator step at a fixed gain, list them as `input_db,meta_json` rows, and run `seefi hackrf-linearity steps.csv --cw-mhz <F>`.
   - Confirm units display `dBFS (uncal)` (never `dBm` without a recorded calibration certificate).
4. **Intentional USB disconnect recovery check:**
   - Start a `seefi live-hackrf --max-sweeps 200 --record-out ./bench-disconnect` run and unplug the HackRF mid-session.
   - Confirm `seefi hackrf-disconnect <META_JSON>` reports the gap and the session exits cleanly with zero orphaned `hackrf_sweep` process (`pgrep hackrf_sweep` returns empty).
   **Frequency convention:** `hackrf_sweep` prints FFT bin `1 + 5N/8 + i` as column `i`, so column `i` is centered at `hz_low + (i + 1) × width` ([source](https://github.com/greatscottgadgets/hackrf/blob/master/host/hackrf-tools/src/hackrf_sweep.c)). Since `v0.5.0` the importer applies this offset. Earlier versions showed HackRF frequencies one bin too low. Vendor timestamps are local time without a zone, so SeeFi keeps only elapsed time.
5. **Document Probability of Intercept (POI) caveat:** Per [Foundations #02](foundations/02-sdr-spectral-estimation-and-hackrf.md), a stepped wideband sweep is *not* a simultaneous snapshot—short ($50\text{--}500\,\mu\text{s}$) bursts will frequently be missed between dwell windows.

---

## 3. Recorded Physical Hardware Smoke Receipt (Windows x64, `HackRF Pro r1.2`)

On December 15, 2026, an authorized receive-only smoke test ran `seefi live-hackrf` directly against an owned **Great Scott Gadgets HackRF Pro r1.2** (`VID 1D50 / PID 6089`, `Firmware 2026.01.3`, `libhackrf 2026.01.3`, RF amp OFF, indoor antenna, aggregate-only local scratch output):

| Run | Band (`MHz`) | Quantized Bin Width | Gain (`LNA / VGA / Amp`) | Sweeps & Wall Time | Floor / Peak (`dBFS uncal`) | Quality & Gaps |
|---|---|---:|---|---|---|---:|
| **2.4 GHz ISM** | `2400..2500` | `238.1 kHz` | `16 / 24 / OFF` | `180` in `1.50 s` (`120 sweeps/s`) | `-67.57` / `-16.48` | `0` clipped, `0` missing, `0` gaps |
| **5 GHz UNII-1..3** | `5150..5850` | `1.000 MHz` | `16 / 24 / OFF` | `60` in `3.49 s` (`12.0 GHz/s`) | `-62.01` / `-36.87` | `0` clipped, `0` missing, `0` gaps |
| **VGA Linearity A/B** | `2400..2480` | `454.5 kHz` | `16 / 16→24 / OFF` | `40` each (`0.34 s` / `0.29 s`) | `-68.76 → -64.98` | `0` clipped, `0` missing, `0` gaps |

**Key empirical observations fed directly into Wave 17:**
1. Stock `hackrf_sweep` (`v2026.01.3`) quantizes upper frequency bounds to `20 MHz` steps and exhibits single-bin quarter-band DC-notch transitions every `10 MHz` — preserved honestly without artificial smoothing.
2. Real indoor Wi-Fi bursts on `HackRF Pro` hit `-13.5..-16.5 dBFS` over a `-65..-68 dBFS` floor, motivating Wave 17's unlocked `AUTO` display scaling (`--auto-scale` / `L` key) and sub-second `{:.1}s` time-axis labels for `seefi-ui --live-hackrf --mode terrain`.

See also: [Hardware & Live Sensing Guide](hardware-mesh-guide.md) · [Visual Verification](visual-verification.md) · [Engineering Roadmap](roadmap.md).
