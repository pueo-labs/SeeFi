# SeeFi in a browser

`seefi-viewer.html` shows recordings in a browser. There is nothing to install and no account.

1. Download `seefi-viewer.html` from the [latest release](https://github.com/pueo-labs/SeeFi/releases/latest).
2. Open it. A synthetic example appears.
3. Pick a recording, or drop it on the page.

| Recording | Files to pick |
|---|---|
| `hackrf_sweep` or `rtl_power` scan | the `.csv` file |
| SigMF | `.sigmf-meta` and `.sigmf-data` together |
| SeeFi | `.seefi-meta.json` and `.seefi-bin` together |
| Home floorplan / RTI mesh | `room.json` and/or mesh `.csv` (`ts_ms,tx_id,rx_id,rssi_dbm`) |

New to waterfalls or floorplans? Press **Case 001: Movie night** (waterfalls) or **Case 002: Front window** (home floorplan replay, blind spots, and dropped nodes). Both recordings are synthetic, and the physics is real ([voice](voice.md#the-cast) · [home floorplan guide](home-floorplan.md)).

It shows the waterfall, the 3D landscape, and the responsive 2-column **Home Map Studio 2.0** (local floorplan diagram upload, 2-click scale calibration, click-drag zone and wall drawing, auto-ring 8/12 sensors, WASM-safe one-click best-spot suggestion, live meter/room hover HUD, coverage preview, RF beam overlay, **Busy Evening** two-walker demo, multi-path synthetic RTI walk-by simulator with 2-shadow sample and CSV/PNG export, room summary badges, and clickable activity log), and works by mouse, touch or keyboard. Press `?` for the keys. The facts of the recording are also there as text, under **Description**.

## Your recordings stay with you

The page is a single file with the program inside it, and it works offline. It carries a browser rule (a content security policy) that blocks every network request, and has no code that sends a recording anywhere.

## Limits

- It opens recordings. Live radios, the other 3D modes and motion detection need the [desktop app](../README.md#quick-install-1-command).
- It opens up to 1 GB. The file has to fit in the browser's memory, so a phone may manage much less.
- For an opened recording, the level scale is fitted once and stays fixed during playback. Levels are relative, as in the [desktop importers](opening-recordings.md#what-the-levels-mean).

## How this is checked

The page runs the same code as the desktop app. CI builds it, runs its program, and compares the reference image with the desktop's, byte for byte. It also checks that the program asks the browser for nothing. In Chrome 1280 and 360 pixels wide, the only request seen was for the page itself. Other browsers have not been tried.

## Build it yourself

```sh
rustup target add wasm32-unknown-unknown
cargo build --release --target wasm32-unknown-unknown -p seefi-web --lib
cargo run --release -p seefi-web --bin bundle-web -- target/wasm32-unknown-unknown/release/seefi_web.wasm seefi-viewer.html
node crates/seefi-web/check.mjs seefi-viewer.html
```
