# SeeFi

**See the radio in your room. No camera, no cloud, no exaggeration.**

![A radio waterfall. A wide block of Wi-Fi is buried under a bright, ragged signal that starts near the top.](docs/assets/case-001.png)

*8:47 PM. The dragon was about to say something important. Then the movie froze. Everyone looked at the router. The router didn't do it. (`SYNTHETIC` recording, staged for the case.)*

Your home is full of radio, and SeeFi turns it into pictures you can read. It shows who is on the air, and with a ring of cheap radios it works out where people are, even behind a wall, from how they dim the signals.

It has one character flaw: it won't say anything it can't back up. SeeFi will never tell you that a room is empty. It will tell you that it saw nobody, which is not the same thing.

## Solve a case

Two minutes, nothing to install, and you'll know how to read a waterfall — or a home floorplan — by the end.

1. Download [`seefi-viewer.html`](https://github.com/pueo-labs/SeeFi/releases/latest/download/seefi-viewer.html).
2. Open it in a browser and press **Case 001: Movie night** or **Case 002: Front window**.

In Movie night, open **Explore the waterfall by time** to jump between
changes, inspect a frequency bin or try a clue from the keyboard.
[Inspect a change at 81 seconds](docs/browser-viewer.md#check-a-reading-in-the-first-scene) and compare the keyboard reading with the cursor.

[What comes next](docs/roadmap.md#next-checks) covers short bursts, keyboard access and how to tell a missing measurement from a quiet one.

In **Home Map** mode you can also upload your own floorplan diagram, place sensors, preview coverage, and step through a timestamped activity log. The same page opens your own `rtl_power`, `hackrf_sweep`, SigMF, RTI mesh CSV and SeeFi recordings, on a computer or a phone. It works offline and blocks its own network access, so your recordings stay with you ([browser viewer](docs/browser-viewer.md) · [home floorplan guide](docs/home-floorplan.md)).

## Install

**macOS and Linux**
```sh
curl -fsSL https://raw.githubusercontent.com/pueo-labs/SeeFi/main/scripts/install.sh | sh
```

**Windows (PowerShell)**
```powershell
irm https://raw.githubusercontent.com/pueo-labs/SeeFi/main/scripts/install.ps1 | iex
```

The installer verifies each archive's SHA-256 checksum and, when `gh` is authenticated, its GitHub build provenance attestation before checking that both programs start. Linux archives cover x86_64 and ARM64 and need glibc 2.35 or newer (Ubuntu 22.04, Debian 12). To check where any downloaded file was built: `gh attestation verify <FILE> --repo pueo-labs/SeeFi`.

## Point it at your own house

You already own the first sensor. It's in your laptop.

```sh
seefi-ui --home-demo                     # animated Ranch Home Front Window demo ([V] 2D/3D, [L] beams, [R] restart)
seefi-ui --live-wifi                     # your Wi-Fi neighborhood ([B] band, [A] advisor HUD)
seefi home-wifi --watch --out check.png  # live channel check & chart (beacons only)
seefi wifi-map --demo --out wifi-map.png # room-by-room Wi-Fi dead-zone map (unmeasured rooms stay blank)
seefi scan-wifi                          # the same, as text
seefi room-demo --mesh-out demo.csv --room-out room.json   # export the Front Window demo
seefi room-replay demo.csv --room room.json --out map.png --apng anim.png  # room summary + sidebar + APNG
seefi-ui --live-rti demo.csv --room room.json              # paced replay ([V] 2D/3D + ticker, [X] speed)
seefi watch-motion --espectre http://<sensor>:62587        # motion watch without reflashing
seefi home-test seal --recording s.seefi-csi --labels l.csv --out s.seal.json --consent-all-present
seefi-ui                                 # all seven views, with built-in synthetic signals
seefi plan-layout                        # what a ring of sensors would see, before you buy one
seefi walkaround-localize survey.csv --out map.png   # find an access point by walking around
```

Network names are hidden and hardware addresses are scrambled by default. `seefi --help` lists the rest.

## Seven ways to look

![A 3D landscape of radio signals, with a hole where nothing was recorded](docs/assets/terrain-3d.png)

| Key | What you see | What it takes |
|---|---|---|
| `1` | **Waterfall:** who is talking, on which frequency, since when | Laptop Wi-Fi, an RTL-SDR or HackRF recording, or a live HackRF |
| `2` | **Landscape:** the same in 3D. Gaps are holes, never smoothed over | The same |
| `3` | **Through the wall:** where people dim the signals between radios | 8–12 ESP32 boards |
| `4` | **Transmitters:** where a signal comes from, with its uncertainty | Wi-Fi ranging, or a KrakenSDR |
| `5` | **Fresnel zones:** the space a radio link really uses | Nothing, it's a simulation |
| `6` | **Holography:** objects behind drywall, by focusing Wi-Fi | Two synchronized receivers |
| `7` | **Passive radar:** movement, by the light of someone else's transmitter | Two synchronized receivers |

Drag to turn, `T` to spin, `Space` to freeze, `?` for all keys. All views run on synthetic signals out of the box and are labeled that way. [How each was checked](docs/spatial-3d-verification.md).

## Does it work?

Partly, and here is exactly which part. SeeFi was run on radio measurements of real people and devices that other researchers published. For the most important tests, the method and the goals were published before the data was opened.

| Question | Result |
|---|---|
| Find one person | **Yes.** Within 0.10–0.35 m in one lab, about 0.55 m in a harder office |
| Find several people | **Partly.** One or two are usually counted right in an office with 32 radios. Three or four are not |
| Say how sure it is | **Not yet.** The rings around people failed a public test, so they're labeled uncalibrated |
| Measure distance with Bluetooth | **Mostly.** 0.2 m typical error in sight, 0.6 m obstructed. Reflections can add meters |
| Notice motion | **Unproven.** Two detectors failed. The third caught all 63 recordings of movement, but was designed on them, and raises alarms 2–8% of the time in empty rooms |

These are replays of other people's recordings. No hardware has been qualified. [Everything, including the failures](docs/field-evidence.md).

## What it won't do

- **Say a room is empty.** Radio can miss someone. A quiet room is only a quiet room.
- **Guess during a gap.** Where nothing was recorded, it draws a hole.
- **Draw people-shaped people.** It doesn't see them, so it doesn't pretend to.
- **Phone home.** No account, no telemetry, no cloud.
- **Be your alarm or your doctor.** It isn't certified for safety, security or medical use. Use it only where you have permission.

## Read more

**Start here:** [How Wi-Fi sensing works](docs/how-wifi-sensing-works.md) · [Home Floorplan Studio](docs/home-floorplan.md) · [Browser viewer](docs/browser-viewer.md) · [Opening recordings](docs/opening-recordings.md) · [Planning a sensor layout](docs/planning-a-layout.md) · [Hardware guide](docs/hardware-mesh-guide.md)

**The proof:** [Field evidence](docs/field-evidence.md) · [3D and physics checks](docs/spatial-3d-verification.md) · [2D checks and speed](docs/visual-verification.md) · [Motion detector checks](docs/csi-offline-verification.md)

**On the bench:** [HackRF Pro](docs/bench-hackrf-qualification.md) · [ESP32 motion sensing](docs/bench-csi-qualification.md)

**Going deep:** [Roadmap](docs/roadmap.md) · [Research plan](docs/research.md) · [16 monographs on the theory](docs/foundations/README.md) · [Visual direction](docs/visual-direction.md) · [How SeeFi talks](docs/voice.md)

**Under the hood:** pure Rust. The core, the command line and the browser viewer use no external crates. The desktop app uses two, `winit` and `softbuffer`. There is no GPU code and no Python. `seefi doctor` and `seefi verify` check an installation on synthetic signals.

## Legal and responsible use

SeeFi's original code and documentation owned by Nick Seal are available under either the [MIT License](LICENSE-MIT) or the [Apache License, Version 2.0](LICENSE-APACHE), at your option. Third-party code, datasets, recordings, assets and other materials retain their own terms; a repository license does not grant rights to those materials. This records the existing dual-license choice without withdrawing earlier grants.

> **Provided "as is" for education, science and hobby radio** (MIT OR Apache-2.0). **Not for life safety, medical or vital-sign monitoring, intrusion or security alarms, emergency response, or covert or non-consensual surveillance.** Use live sensing only in spaces you own or where everyone has agreed, and follow local radio and privacy law. Never connect a transmitter directly to a receiver without enough attenuation (keep a HackRF input at or below `-5 dBm`). The full terms are in [legal and responsible use](docs/legal-and-responsible-use.md).

**Status:** `v0.18.0`. CI checks Linux, macOS and Windows. A HackRF Pro has passed a smoke test on Windows. No calibrated bench test has been run, so HackRF frequency accuracy, ESP32 motion sensing, the ESP32 mesh and coherent arrays remain unqualified.
