# Consented Lab ESP32-S3 / ESP32-C5 CSI Qualification Runbook (Issue `#1`)

> **Epistemic Status:** Track 2 offline baselines (`Gate G4`, [docs/csi-offline-verification.md](csi-offline-verification.md)) and the pure-Rust streaming `ESP-CSI` ingestor (`seefi verify-csi-stream`, zero Python, zero MAC/payload retention) are verified across Linux, Windows, and macOS in CI. **No physical ESP32-S3 / ESP32-C5 lab capture has been run yet.** Never claim room or hardware qualification until a signed multi-day physical bench receipt completes every hard gate below. Read [Legal, Regulatory, Safety & Responsible Use Notice](legal-and-responsible-use.md) and [Hardware & Live Sensing Guide](hardware-mesh-guide.md) before operating lab radios.

---

## 1. Authorized Hardware & Link-Control Configuration

Per [ADR-5](roadmap.md) and [Foundations #03](foundations/03-wifi-csi-hardware-and-impairments.md):

- **Owned Radio Pair:** Two **ESP32-S3** (2.4 GHz) or **ESP32-C5** (dual-band 2.4 / 5 GHz, preferred to escape crowded 2.4 GHz ISM traffic) modules connected via USB-UART to a local Linux bench host.
- **Strict Transmitter Lock (Dedicated Owned TX Node):**
  - Fixed channel (e.g., 5 GHz Channel 36 on ESP32-C5, or quiet 2.4 GHz channel on ESP32-S3),
  - Fixed `20 MHz` bandwidth, fixed MCS, fixed TX power, TxBF/STBC disabled,
  - Deterministic constant-rate sounding stream at **$\ge 200\text{ Hz}$** (clearing the 5 GHz Doppler Nyquist floor so brisk mechanical motion does not alias).
- **AGC Telemetry & A/B Variable:** Log per-frame `agc_gain` and `fft_gain` via ESP-IDF `esp-csi`; run a controlled A/B comparison of unlocked AGC + SeeFi $\ell_2$ normalization vs. hardware `esp_csi_gain_ctrl` gain lock.
- **Zero Python / Zero Kernel Patches:** On Linux, configure the USB-UART baud rate once (`stty -F /dev/ttyACM0 921600 raw -echo`) and pipe directly into pure-Rust `seefi live-csi`:
  ```sh
  seefi live-csi --source-file /dev/ttyACM0 --max-frames 12000 \
    --channel 36 --receipt-out ./day1-quiet-receipt.json
  ```
  MAC addresses are scrubbed at the first line boundary (`mac_addresses_retained: false`) and never written to disk.

---

### Recording and judging commands

```sh
# Day 1: record quiet sessions (repeat per session).
cat /dev/ttyACM0 | seefi live-csi --source-file - --channel 36 --max-seconds 1800 \
  --session-id day1-empty --label quiet-empty --record-out day1-empty.seefi-csi

# Freeze the detectors, naming the ONE that the holdout will judge.
# b7-motion-share needs no calibration, so Day-1 sessions are optional (pass them to also record
# b1-b4 as exploratory comparators).
seefi csi-freeze --primary b7-motion-share --out day1.seefi-freeze [day1-empty.seefi-csi]

# Day 2 or later: record the holdout, list it as file,onset_ms, and score it once.
seefi csi-qualify --frozen day1.seefi-freeze --manifest holdout.csv --report-out report.txt
```

- Session files hold amplitudes only, with no MAC addresses. They cannot be committed to this repository.
- Only the primary detector can pass. `b7-motion-share` is the default primary detector SeeFi ships in `watch-motion`; `b1`–`b4` remain available as `EXPLORATORY` comparators when Day-1 quiet sessions are provided.
- Holdout sessions must be captured at least 12 hours after the last Day-1 session (or freeze time for a `b7`-only freeze) and after the freeze. Calibration files are refused.
- Time when the detector was unavailable does not count toward the 3 hours. A detector also fails if it spends more than 1% of still time in alarm, since one alarm that never clears is only one event.
- An alarm that was already on when motion started does not count as a detection.

[Published recordings](field-evidence.md) suggest that these detectors miss much real motion, so expect this bench to fail them until they improve.

---

## 2. Calibrated Non-Human Mechanical Fixture ([Foundations #07](foundations/07-electromagnetism-scattering-and-noise-physics.md))

To isolate electromagnetic physics from human privacy risks and behavioral variance:

- **Primary Target:** Vertical circular conducting cylinder ($a = 5\text{--}7.5\text{ cm}$, $L = 40\text{--}50\text{ cm}$, $\sigma = \frac{2\pi a L^2}{\lambda} \approx -4\text{ to }+3\text{ dBsm}$) mounted on a non-conductive linear rail ($v = 0.05\text{--}0.80\text{ m/s}$) with monotonic actuation timestamps. Unlike a flat plate ($4.9^\circ$ beamwidth at 5.2 GHz) or retroreflective trihedral, a vertical cylinder provides smooth $360^\circ$ bistatic scattering across separated indoor TX–RX links.
- **Low-DSR Stress Target:** Conducting sphere ($r = 10\text{ cm}$, $\sigma \approx -15\text{ dBsm}$).

---

## 3. Mandatory Multi-Day Qualification Protocol (Foreground-Only)

1. **Day 1 — Calibration & Permanent Freeze:**
   - Capture labeled `quiet-empty`, `quiet-static-object` (confirming stillness is never labeled "empty"), radial cylinder sweeps, deliberate tangential Fresnel-extremum sweeps, and negative controls (rotating desk/ceiling fan, ambient traffic burst, induced packet drops).
   - Calibrate and permanently freeze thresholds for the four transparent non-ML baselines (`b1-espectre-mvs`, `b2-rmt-eigen`, `b3-widetect-acf`, `b4-cusum-glrt`).
2. **Spillover Boundary Gate (Hard Pass/Fail):**
   - Interior drywall attenuates 2.4–6 GHz by $< 2\text{ dB}$ ([Foundations #01](foundations/01-rf-channel-physics-and-inverse-limits.md)). Run controlled motion outside the designated test zone (e.g., adjacent corridor).
   - Compute Spillover Rejection Ratio ($\text{SRR}_{\text{dB}}$) and outside-zone FAR; **if external spillover cannot be bounded ($\text{SRR}_{\text{dB}} < 6\text{ dB}$ or outside-zone false alarms occur), declare the setup `Unqualified` and stop.**
3. **Day 2+ — Blind Whole-Session Holdout ($\ge 3\text{ hr}$ Qualified $\mathcal{H}_0$):**
   - Evaluate frozen Day-1 detectors on Day 2+ with **zero retuning**, accumulating $\ge 3.0\text{ hours}$ of foreground qualified $\mathcal{H}_0$ exposure (establishing exact Garwood 95% Poisson $\text{FAR} \le 1.00/\text{hr}$ one-sided / $1.23/\text{hr}$ two-sided if `0` false alarms occur; report exact CIs regardless of outcome).
4. **Layout-Shift Positive Abstention Test:**
   - Shift a chair or antenna by $\ge \lambda/2$ ($\ge 3\text{ cm}$ at 5 GHz) and confirm the quiet-baseline drift gate automatically transitions to `unavailable` (`Abstain(BaselineDriftUnqualified)`).
5. **Conditional Escalation & UI Integration:**
   - *Only* if single-antenna 1T1R ESP32 passes spillover/FAR gates yet empirically fails FNR on Fresnel blind spots, evaluate a **2×2 co-clocked Intel AX210 + FeitCSI** Linux bench link using inter-antenna complex CSI Ratio.
   - *Only* after passing Gate G5, surface a separate text-only status strip (`change detected` / `no change detected` / `unavailable`) in `seefi-ui` — never overlaying room maps or silhouettes onto the spectrum.
