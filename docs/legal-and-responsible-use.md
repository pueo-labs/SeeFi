# Legal, Regulatory, Safety & Responsible Use Notice

> **Important Notice (Read Before Operating RF Hardware or Deploying Sensing Workflows):** SeeFi is an open-source, local-first, educational and scientific radio-physics visualization and analysis workstation distributed under the **[MIT](../LICENSE-MIT) OR [Apache-2.0](../LICENSE-APACHE)** dual license. By downloading, compiling, or running SeeFi, you acknowledge and agree to all limitations, legal boundaries, and safety obligations below.

The license texts apply as written. Responsible-use guidance below is separate from those licenses and does not add license conditions. Third-party materials retain their own terms.

---

## 1. "AS IS" Disclaimer — Not for Life-Safety, Security, Medical, or Surveillance Use

SeeFi is provided **"AS IS"**, without warranty of any kind, express or implied, including but not limited to merchantability, fitness for a particular purpose, accuracy, reliability, or non-infringement.

**Do NOT use SeeFi for:**
- **Life-safety, search-and-rescue, fall detection, eldercare, or emergency response**
- **Medical, physiological, or vital-sign monitoring** (e.g., respiration, heart rate, sleep apnea, or clinical inference — strictly outside scope)
- **Home security, intrusion alarms, access control, or perimeter protection**
- **Law enforcement, covert surveillance, stalking, or non-consensual monitoring of people or private property**

**Epistemic non-guarantee:** Radio-frequency propagation is fundamentally subject to multipath fading, shadowing, interference, hardware drift, and blind zones. SeeFi outputs **cannot prove a room is empty**, **cannot guarantee detection of any person or object**, and **never replace certified safety, security, or medical instruments**. All `SYNTHETIC` renders in the repository and offline modes are deterministic mathematical simulations and are **never evidence of a physical sensor measurement**.

---

## 2. Radio-Frequency Regulations & Transmit Compliance

- **User responsibility:** Radio-frequency reception, spectrum scanning, and wireless transmission are governed by national and regional laws (including **FCC Part 15 / 47 U.S.C. § 301 & § 605** in the United States, **ETSI / CE RED** in the European Union, **ISED** in Canada, **Ofcom** in the UK, and equivalent authorities worldwide). **You are solely responsible** for verifying and complying with all applicable laws in your jurisdiction before connecting an SDR, Wi-Fi transceiver, or microcontroller mesh.
- **Receive-only SDR architecture:** SeeFi's SDR adapter (`seefi live-hackrf`, `seefi-ui --live-hackrf`) invokes `hackrf_sweep` strictly in **receive-only mode** and enforces compile-time/runtime bans against transmit flags. SeeFi never transmits through an SDR.
- **Unlicensed ISM companion devices (ESP32 / Wi-Fi):** Any optional ESP32 companion firmware you compile and flash (e.g., the starter sketches in [hardware-mesh-guide.md](hardware-mesh-guide.md)) operates solely on your own hardware; you must keep transmit power, antenna gain, duty cycle, and channel selection strictly within legal unlicensed ISM/UNII limits (e.g., FCC Part 15.247 / 15.407). Never modify RF firmware to exceed regulatory EIRP limits or operate on restricted bands (including DFS weather-radar channels without certified radar avoidance).

---

## 3. Consent, Privacy & Anti-Interception Boundary

- **Owned & consented spaces only:** Operate live Wi-Fi scanning, CSI motion sensing, RTI meshes, or SDR sweeps **exclusively** inside spaces, networks, and equipment you own or have explicit informed written consent from all occupants/owners to test.
- **No eavesdropping or payload capture:** SeeFi does **not** demodulate, decrypt, store, or inspect network packet payloads, credentials, voice, or user traffic. Raw I/Q recordings (`.iq`, `.cf32`, `.cs8`, `.raw`, `.pcap`, `.pcapng`) are blocked from the repository by CI (`seefi repo-check`).
- **Privacy-by-design parser boundaries:**
  - `seefi live-csi` / `import-esp-csi` strips raw MAC addresses at the very first parser boundary and retains only aggregate L2-normalized amplitude summaries.
  - `seefi scan-wifi` / `seefi-ui --live-wifi` irreversibly hashes raw BSSIDs with an ephemeral per-session nonce (`AP-XXXX`) and omits SSIDs by default unless explicitly opted in (`--show-ssids`).
  - SeeFi explicitly rejects Layer-0 RF transmitter fingerprinting for individual person or device re-identification ([16-cyclostationary-spectrum-sensing-and-rf-fingerprinting.md](foundations/16-cyclostationary-spectrum-sensing-and-rf-fingerprinting.md)).
  - **Beamforming feedback rejected:** SeeFi does not capture or ingest other devices' Wi-Fi beamforming feedback frames (BFId, CCS 2025 showed they can identify individuals from gait).
  - **Local ESPectre HTTP stream (`--espectre`):** ESPectre's raw CSI endpoint has no authentication token, so anyone on the same LAN can read it while enabled. Point SeeFi only at your own consented sensor on a trusted local network; `device_id` is dropped at the parser boundary, and ESPectre's own motion events pause until SeeFi exits.
  - **Home tests (`seefi home-test`):** Score-only receipts contain aggregate durations, alarm shares, and Garwood bounds — never raw CSI, time series, wall-clock times, MAC addresses, or floorplans. Everyone present (including visitors) must consent before recording.
- **Spillover awareness:** 2.4 GHz and 5 GHz radio waves penetrate drywall partitions into neighboring rooms and adjacent residences. Position test hardware, use minimum necessary transmit power, and honor physical separation so experimental setups do not monitor neighboring non-consenting spaces.

---

## 4. Physical RF Hardware & Electrical Safety

Improper RF connections can permanently damage SDR receivers (including HackRF Pro, KrakenSDR, BladeRF, and USRP front-ends):

1. **Maximum RX input power:** Never connect a transmitter, Wi-Fi router antenna port, or signal generator directly to a HackRF Pro / SDR RF input without verified inline attenuation. Keep the input at or below **`-5 dBm`**. The [HackRF One documentation](https://hackrf.readthedocs.io/en/latest/hackrf_one.html) gives that as the maximum and warns that more can cause permanent damage. It says `+10 dBm` is possible only in theory with the front-end amplifier off, and that a software or user error could turn the amplifier on. The [HackRF Pro page](https://hackrf.readthedocs.io/en/latest/hackrf_pro.html) states no maximum, so use the same limit and an external attenuator.
2. **Default RF amp OFF:** SeeFi keeps the HackRF RF front-end amplifier (`--amp`) **disabled by default** for maximum linearity and hardware safety.
3. **Antenna DC Bias-T safety:** Never enable SDR antenna port DC bias-T power into DC-shorted antennas, passive couplers, or test instruments without a verified DC block.
4. **ESD & mechanical safety:** Ground yourself before handling exposed SMA/PCB antennas; secure tripods, masts, and USB cabling cleanly when deploying multi-node ESP32 test rings.

---

## 5. Academic & Open-Source Attribution

All theoretical algorithms implemented in SeeFi (Wilson–Patwari RTI, Schmidt MUSIC, Holl–Reinhard Wi-Fi holography, Matsushima–Shimobaba ASM, Colone ECA/CAF, Högbom/Kulpa CLEAN, Gardner cyclostationary theory, Kalman/PCRLB tracking) are grounded in published open peer-reviewed literature cited across [docs/foundations/](foundations/README.md). Historical references (such as 1970s Watson-Watt/Pseudo-Doppler direction finding) are presented strictly for signal-processing education.

See also: [README.md](../README.md) · [Hardware & Live Sensing Guide](hardware-mesh-guide.md) · [Engineering Roadmap](roadmap.md) · [Foundational Monographs](foundations/README.md).
