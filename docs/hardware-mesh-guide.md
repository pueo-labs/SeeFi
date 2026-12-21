# Hardware & Live Sensing Guide (Zero Python)

This guide explains how to connect **real physical radio hardware** to SeeFi — from **`$0` extra hardware** using your laptop's built-in Wi-Fi card up to an **8–12 node ESP32 through-wall Radio Tomographic Imaging (RTI) mesh**, a consented single-link **ESP32-S3/C5 CSI bench**, and **HackRF Pro / KrakenSDR** setups.

> **Epistemic, Legal & Safety Notice:** Read [Legal, Regulatory, Safety & Responsible Use Notice](legal-and-responsible-use.md) before connecting any radio hardware. Only operate RF sensing hardware inside your own consented space and on equipment you own. SeeFi is strictly **receive-only** for SDR sweeps (`hackrf_sweep`), scrubs raw BSSID/MAC addresses at parser boundaries, hides raw SSIDs by default, and never retains raw I/Q recordings or claims a quiet room is empty. **Not for life-safety, medical, security, or surveillance use.**

---

## Tier 0 — `$0` Extra Hardware: Live OS Wi-Fi Spectrum & Walk-Around Localization

Works immediately on Windows (`netsh wlan`), macOS (`system_profiler SPAirPortDataType`), and Linux (`nmcli`) with zero drivers and zero external dependencies:

```sh
# Print live nearby Wi-Fi emitters (MAC addresses hashed with an ephemeral session nonce; SSIDs hidden)
seefi scan-wifi

# Render a 2D studio spectrum PNG directly from your room's live 2.4 GHz Wi-Fi channels
seefi scan-wifi --band 2.4 --render-out live-wifi.png

# Open the live scrolling 2D Waterfall & 3D Spectral Landscape workstation (updates every ~1.8 s)
seefi-ui --live-wifi
seefi-ui --live-wifi --band 5 --mode terrain
```

### Physical Capabilities & Honest Limits
- **What this genuinely measures:** Occupied Wi-Fi channels, center frequencies, bandwidths, and relative received signal strength (`UNCALIBRATED RSSI`) across 2.4 / 5 / 6 GHz.
- **Walk-around router/device localization:** By logging $\ge 4$ spatially separated `(x_m, y_m, rssi_dbm)` survey stops in your own space, [`wifi_scan::solve_walkaround_rss_2d`](../crates/seefi-core/src/wifi_scan.rs) solves nonlinear log-distance multilateration for `(x_ap, y_ap, P0)` and reports an honest **95% Fisher / Cramér–Rao confidence ellipse** ($\chi^2_2(0.95) = 5.9915$). Note that real indoor rooms exhibit Gudmundson spatially correlated shadowing ($\sigma_{\text{sh}} \approx 3\text{--}5\text{ dB}$) and operator body blockage, yielding typical real-world localization accuracy of **`1.5–4.0 m`** (see [Foundations #12](foundations/12-array-signal-processing-music-esprit-and-ftm.md)).
- **What a single laptop antenna *cannot* do:** A single omnidirectional NIC antenna has no spatial phase aperture and cannot instantaneously compute Angle-of-Arrival or image passive non-transmitting bodies behind walls.

---

## Tier 1 — `~$45–$60`: 8–12 Node ESP32 Through-Wall RTI Mesh (`seefi live-rti`)

A perimeter ring of 8–12 commodity ESP32 / ESP32-S3 / ESP32-C5 boards (~`$4–$6` each, USB-powered) forms $M = N(N-1)/2$ criss-crossing 2.4 GHz links ($M = 66$ for $N = 12$). Static interior drywall loss (`-3.2 dB`) subtracts out during the quiet-room trimmed-median baseline phase; any dielectric scatterer crossing links behind the wall produces measurable link attenuation $\Delta y_\ell > 0$, which SeeFi inverts via Wilson–Patwari Tikhonov-MAP with **exact masked submatrix Cholesky factorization** ($A_{\mathcal{O}\mathcal{O}}$) whenever real links drop out.

### 1. Define Your Room & Node Coordinates (`room.json`)

Measure your room width (`X`), depth (`Y`), ceiling height (`Z`), interior drywall partition span, and exact `(x_m, y_m, z_m)` coordinates of each mounted ESP32 node (centered at `(0, 0)`):

```json
{
  "width_m": 6.0,
  "depth_m": 5.0,
  "height_m": 2.8,
  "partition_y_m": 0.15,
  "partition_x_min": -3.0,
  "partition_x_max": 2.05,
  "partition_loss_db": 3.2,
  "sensor_z_m": 1.15,
  "nodes": [
    { "id": 0,  "x_m": -2.85, "y_m": -2.35, "z_m": 1.15 },
    { "id": 1,  "x_m": -0.95, "y_m": -2.35, "z_m": 1.15 },
    { "id": 2,  "x_m":  0.95, "y_m": -2.35, "z_m": 1.15 },
    { "id": 3,  "x_m":  2.85, "y_m": -2.35, "z_m": 1.15 },
    { "id": 4,  "x_m":  2.85, "y_m": -0.78, "z_m": 1.15 },
    { "id": 5,  "x_m":  2.85, "y_m":  0.78, "z_m": 1.15 },
    { "id": 6,  "x_m":  2.85, "y_m":  2.35, "z_m": 1.15 },
    { "id": 7,  "x_m":  0.95, "y_m":  2.35, "z_m": 1.15 },
    { "id": 8,  "x_m": -0.95, "y_m":  2.35, "z_m": 1.15 },
    { "id": 9,  "x_m": -2.85, "y_m":  2.35, "z_m": 1.15 },
    { "id": 10, "x_m": -2.85, "y_m":  0.78, "z_m": 1.15 },
    { "id": 11, "x_m": -2.85, "y_m": -0.78, "z_m": 1.15 }
  ]
}
```

### 2. Wire Protocol Emitted Over USB-UART by the Gateway Node

SeeFi's zero-dependency parser ([rti_ingest.rs](../crates/seefi-core/src/rti_ingest.rs)) accepts **either CSV or NDJSON** lines at 115200–921600 baud:

```text
ts_ms,tx_id,rx_id,rssi_dbm
1000,0,5,-61.4
1012,0,6,-64.8
{"ts_ms":1025,"tx":1,"rx":7,"rssi_dbm":-59.2}
```

### 3. Minimal Pure-C ESP-NOW Starter Beacon Sketch (Arduino / ESP-IDF)

Flash this minimal starter C sketch onto each perimeter ESP32 (`NODE_ID = 0..11`, fixed Wi-Fi channel `6`, `10 ms` staggered send intervals). Because `millis()` uses each board's independent boot clock, this starter sketch operates as unsynchronized CSMA/CA staggered beaconing (~`8 Hz` nominal); for collision-free synchronized TDMA at `> 10 Hz`, implement the token-passing `Spin` TDMA protocol specified in [Foundations #11 §5.2](foundations/11-radio-tomography-and-inverse-scattering.md). Node `0` acts as the USB-UART gateway forwarding all received link measurements to SeeFi:

```c
// SeeFi TDMA ESP-NOW RTI Mesh Node (Pure C / ESP-IDF / Arduino-ESP32, zero Python)
// Set NODE_ID uniquely to 0..11 before flashing each perimeter board.
#include <WiFi.h>
#include <esp_now.h>
#include <esp_wifi.h>

#define NODE_ID        0          // Change to 0..11 per board
#define NUM_NODES      12
#define WIFI_CHANNEL   6
#define SLOT_MS        10

typedef struct __attribute__((packed)) {
  uint8_t  tx_id;
  uint32_t seq;
  int8_t   last_rssi[NUM_NODES];  // Piggybacked RSSI table heard by tx_id
} rti_beacon_t;

static int8_t heard_rssi[NUM_NODES];
static uint32_t seq_num = 0;
static const uint8_t BROADCAST_MAC[6] = {0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF};

static void on_rx(const esp_now_recv_info_t *info, const uint8_t *data, int len) {
  if (len != (int)sizeof(rti_beacon_t)) return;
  const rti_beacon_t *pkt = (const rti_beacon_t *)data;
  if (pkt->tx_id >= NUM_NODES || pkt->tx_id == NODE_ID) return;

  int8_t rssi = (int8_t)info->rx_ctrl->rssi;
  heard_rssi[pkt->tx_id] = rssi;

  // Gateway node (ID 0) prints direct + piggybacked pairwise RSSI to USB serial for SeeFi
  if (NODE_ID == 0) {
    uint32_t now_ms = millis();
    Serial.printf("%lu,%u,0,%d\n", (unsigned long)now_ms, pkt->tx_id, rssi);
    for (uint8_t peer = 1; peer < NUM_NODES; ++peer) {
      if (peer != pkt->tx_id && pkt->last_rssi[peer] < 0) {
        Serial.printf("%lu,%u,%u,%d\n", (unsigned long)now_ms, peer, pkt->tx_id, pkt->last_rssi[peer]);
      }
    }
  }
}

void setup() {
  Serial.begin(921600);
  memset(heard_rssi, 0, sizeof(heard_rssi));
  WiFi.mode(WIFI_STA);
  esp_wifi_set_channel(WIFI_CHANNEL, WIFI_SECOND_CHAN_NONE);
  esp_wifi_set_ps(WIFI_PS_NONE);

  esp_now_init();
  esp_now_register_recv_cb(on_rx);

  esp_now_peer_info_t peer = {};
  memcpy(peer.peer_addr, BROADCAST_MAC, 6);
  peer.channel = WIFI_CHANNEL;
  esp_now_add_peer(&peer);
}

void loop() {
  uint32_t slot = (millis() / SLOT_MS) % NUM_NODES;
  static uint32_t last_slot = 999;
  if (slot == NODE_ID && slot != last_slot) {
    last_slot = slot;
    rti_beacon_t pkt = { .tx_id = NODE_ID, .seq = ++seq_num };
    memcpy(pkt.last_rssi, heard_rssi, sizeof(heard_rssi));
    // Report each reading once. Otherwise a dead link keeps repeating its last value.
    memset(heard_rssi, 0, sizeof(heard_rssi));
    esp_now_send(BROADCAST_MAC, (const uint8_t *)&pkt, sizeof(pkt));
  }
}
```

### 4. Pipe Live ESP32 Serial Telemetry Directly Into SeeFi

Leave the room still while SeeFi learns each link's quiet level **and its noise**. The default is `5` samples per link, which gives a rough noise estimate; use `--cal-samples 50` (a few seconds) with real radios. SeeFi then averages the last second of reports from each link and only draws a hotspot that stands 5 standard deviations above what noise alone produces. With fewer than 70% of links online the result is `unavailable`. Then walk behind the interior drywall:

```sh
# Linux / macOS: pipe USB-UART gateway directly into live 3D Through-Wall RTI GUI
stty -F /dev/ttyUSB0 921600 raw -echo
cat /dev/ttyUSB0 | seefi-ui --live-rti - --room room.json

# Headless CLI summary + rendered 3D PNG from a recorded mesh log
seefi live-rti --source-file mesh_capture.csv --room room.json --render-out live-rti-3d.png

# Verify the streaming ingestor & 25% link-drop masked solver offline without hardware
seefi verify-rti-stream
```

An ordinary file is labelled `REPLAY`. A pipe or serial device is labelled `LIVE`.

### 5. Audit the mesh before trusting it (HQ-3)

```sh
# Stage 1: a still room for 12 hours. Checks delivery, reciprocity, drift and false hotspots.
cat /dev/ttyUSB0 | tee soak.csv | seefi rti-soak --source-file - --room room.json

# Stages 2-3: a target at surveyed positions. truth.csv holds ts_ms,x_m,y_m in gateway time.
cat /dev/ttyUSB0 | tee sweep.csv | seefi rti-accuracy --source-file - --truth truth.csv --room room.json

# What to expect from this room layout, in simulation, at 0.5 dB of link noise.
seefi rti-accuracy --simulate-noise-db 0.5 --room room.json
```

Only a live log can pass. The limits come from [Foundations #11, Table 6](foundations/11-radio-tomography-and-inverse-scattering.md). Simulation shares SeeFi's own radio model, so real errors are larger; see [field evidence](field-evidence.md).

---

## Tier 2 — `~$15`: Single-Link ESP32-S3 / ESP32-C5 CSI Motion Bench (`seefi live-csi`)

For Track 2 calibrated tri-state motion detection (`change detected` / `no change detected` / `unavailable`) using Espressif's official pure-C `esp-csi` firmware:

```sh
# Pipe ESP32 USB-UART CSI_DATA lines into SeeFi (raw MACs scrubbed at parser boundary!)
cat /dev/ttyUSB0 | seefi live-csi --source-file - --channel 36 --max-frames 400 --receipt-out bench_receipt.json

# Verify offline Gate G4 cross-day baselines and MAC-scrubbing ingestor
seefi csi-verify
seefi verify-csi-stream
```

See [bench-csi-qualification.md](bench-csi-qualification.md) for the full calibrated vertical-cylinder fixture and multi-day holdout protocol.

---

## Tier 3 — Wideband SDR & Phase-Coherent Arrays (`HackRF Pro`, `KrakenSDR`)

| Hardware | Capabilities Supported by SeeFi | Required Notes |
|---|---|---|
| **HackRF One / HackRF Pro** (`1 MHz – 6 GHz`, single RX) | Live wideband 2D Spectrum + 3D Topographic Spectral Landscape via `seefi live-hackrf` / `seefi-ui --live-hackrf` | Strictly receive-only (`hackrf_sweep` subprocess); see [bench-hackrf-qualification.md](bench-hackrf-qualification.md). Single-channel RX cannot perform simultaneous coherent AoA or dual-antenna holography. |
| **5-Channel KrakenSDR** (shared-LO RTL-SDR array) | Offline/synthetic **MUSIC Angle-of-Arrival** solver verified in [`localize.rs`](../crates/seefi-core/src/localize.rs); `seefi kraken-fix` triangulates bearing logs saved in the Kraken App CSV format, and `seefi array-phase` audits channel phase drift from `unix_ms,phase0,phase1,...` rows (HQ-4, at most 5° per recalibration interval) | Odd `M = 5` UCA geometry is strictly ambiguity-free at $R = 0.42\lambda$ (Theorem 1.1, [Foundations #12](foundations/12-array-signal-processing-music-esprit-and-ftm.md)); requires built-in noise-source phase calibration before bearing extraction. |
| **Dual-Channel Shared-LO SDR** (BladeRF 2.0 micro xA4 / USRP B210) | Offline/synthetic two-antenna **Through-Wall Wi-Fi Holography** solver verified in [`holography.rs`](../crates/seefi-core/src/holography.rs); live dual-RX hardware ingestor planned (hardware-pending) | Requires shared LO between `SCAN` and `REF` ports + millimeter-level probe tracking ($\sigma_p < 4\text{ mm}$ at `5.8 GHz`); see [Foundations #13](foundations/13-rf-holography-sar-and-passive-bistatic-radar.md). |

See also: [Legal, Regulatory, Safety & Responsible Use Notice](legal-and-responsible-use.md) · [3D Spatial Verification](spatial-3d-verification.md) · [Engineering Roadmap](roadmap.md).
