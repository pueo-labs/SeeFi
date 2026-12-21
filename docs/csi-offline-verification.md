# Track 2 Offline CSI Verification & Gate G4 Baselines (Issue `#1`)

> **Epistemic Status:** All results below come from **deterministic physics-grounded `SYNTHETIC` CSI sessions** (20 MHz, 5.18 GHz, 52 active OFDM subcarriers, `200 Hz` sounding, IEEE 802.11 TGn-like $\tau_{\text{rms}} \approx 18\text{ ns}$ multipath + random CFO/PDD phase impairments + discrete `+3 dB` AGC jumps). **No physical Wi-Fi CSI bench has been run yet.** On [published recordings of a real person](field-evidence.md) the same detectors missed between 4 and all 9 of 9 motion blocks. Never treat synthetic offline verification as room or hardware qualification.

Reproduce locally with `0` external crates:

```sh
cargo run --locked --bin seefi -- csi-verify --out-dir ./gate-g4-out
```

---

## 1. Whole-Session Cross-Day Holdout Results (Day 1 Frozen → Day 2 Blind)

Calibration runs strictly on Day-1 quiet sessions (`day1-quiet-empty`, `day1-quiet-static`) to perform stratified guard-excluded NBVI subcarrier selection ($K = 12$) and permanently freeze thresholds and static-profile drift bounds. Evaluation runs blindly on strictly disjoint Day-2 sessions with **zero retuning** (the evaluator refuses same-day or same-session overlap by construction).

![Day-2 blind score to frozen threshold ratios across B1-B4](assets/csi-baselines-eval.svg)

| Baseline | Algorithm Family | Day-2 $\mathcal{H}_0$ FA | Radial Misses | Fresnel Blind-Spot Misses | Median Delay (`p50`) | Abstention Rate ($R_\varnothing$) | Spillover Rejection ($\text{SRR}_{\text{dB}}$) | Spillover Gate |
|---|---|---:|---:|---:|---:|---:|---:|:---:|
| **`b1-espectre-mvs`** | Stratified NBVI + spatial turbulence + Hampel MAD + MVS | `0` | `0 / 2` | `1 / 1` | `195 ms` | `14.7%` | `13.5 dB` | **PASS** |
| **`b2-rmt-eigen`** | Marchenko–Pastur / BBP leading eigenvalue ratio (pure-Rust Jacobi) | `0` | `0 / 2` | `1 / 1` | `35 ms` | `14.7%` | `5.4 dB` | **UNQUAL** (`< 6 dB`) |
| **`b3-widetect-acf`** | WiDetect mean-centered short-lag autocorrelation | `0` | `0 / 2` | `1 / 1` | `115 ms` | `14.7%` | `6.7 dB` | **PASS** |
| **`b4-cusum-glrt`** | Page (1954) sequential CUSUM on Day-1 whitened variance | `0` | `0 / 2` | `1 / 1` | `275 ms` | `14.7%` | `>= 30.0 dB` | **PASS** |

---

## 2. Key Scientific & Epistemic Observations Surfaced by Gate G4

1. **Zero false alarms across hard negative controls:** None of the four baselines false-alarmed on `day2-quiet-empty`, `day2-quiet-static` (stationary object), `day2-neg-agc-jump` (discrete `+3 dB` front-end gain jumps canceled by $\ell_2$ normalization), or `day2-neg-fan` (weak `35 Hz` micro-Doppler).
2. **Real sensitivity-vs.-spillover trade-off:** `b2-rmt-eigen` achieves the fastest median detection delay (`35 ms`) because coherent rank-1 motion concentrates sample covariance energy immediately into $\lambda_1$, yet that same sensitivity lowers its spillover margin to `5.4 dB` (below the `6.0 dB` hard gate). By contrast, `b1-espectre-mvs` (`13.5 dB`) and `b4-cusum-glrt` (`>= 30.0 dB`) trade higher detection delay (`195–275 ms`) for strong out-of-zone spillover rejection.
3. **Honest Fresnel blind-spot ceiling (`1 / 1` miss on all four):** When the mechanical fixture glides tangentially along a Fresnel ellipsoid extremum, single-antenna amplitude perturbation falls below the noise floor—confirming the physical motivation for conditional escalation to 2×2 co-clocked MIMO CSI Ratio (`Intel AX210 + FeitCSI`) *only* if real lab bench tests fail FNR requirements ([Foundations #01](foundations/01-rf-channel-physics-and-inverse-limits.md), [#03](foundations/03-wifi-csi-hardware-and-impairments.md)).
4. **Mandatory abstention works (`14.7%` of Day-2 windows):** Both `day2-neg-packet-drop` (`40 Hz < 100 Hz` Nyquist minimum → `Abstain(InsufficientPacketRate)`) and `day2-neg-layout-shift` ($\ge \lambda/2$ static furniture displacement → `Abstain(BaselineDriftUnqualified)`) transition 100% cleanly to `unavailable` instead of emitting ungrounded verdicts.
5. **Exact confidence intervals built in (`0` external crates):** `seefi-core::csi_eval` implements exact **Garwood (1936) 95% Poisson CIs** for FAR/hr and exact **Clopper–Pearson (1934) 95% Binomial CIs** for FNR (verified against published reference tables in unit tests), ready for the pending physical $\ge 3\text{ hr}$ $\mathcal{H}_0$ lab qualification in [bench-csi-qualification.md](bench-csi-qualification.md). See also [Engineering Roadmap](roadmap.md) and [Foundations #04](foundations/04-statistical-detection-and-evaluation.md).
