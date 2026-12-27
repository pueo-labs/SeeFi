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

## Explore Movie night with the keyboard

In **Case 001**, open **Explore the waterfall by time**. You can also
focus the waterfall and press **C** to put the list at the current time.
Only the synthetic case has this list. It stops at the current scene.

1. Use the arrow keys in the list to read one sweep at a time. **Previous
   change** and **Next change** skip to a change in the fraction of bins
   at or above -75 dBFS, or a break in coverage. The first sweep is a
   starting point. **Find current time** returns the selection to the clock.
2. Read the counts for this sweep and the previous sweep. A difference of
   at least ten percentage points marks a change. These choices help you
   navigate this example. They do not identify a device or a cause.
3. **Show on waterfall** pauses the replay, shows the full band and moves
   focus to the picture. Bin 0 selects the strongest complete cell.
   Enter a bin from 1 to 704 for its exact frequency bounds and relative
   level. The readout uses uncalibrated dBFS. A gap has no level.
4. **Return to view** restores the time, zoom and cursor from before the
   first inspection in this scene. When the story asks you to tap a clue,
   **Try this cell** or **Try this gap** submits the selection instead.

### Check a reading in the first scene

Before choosing **Take the case**, open the list at 84 seconds. Choose
**Previous change** once. Leave **Bin** at zero and select **Show on
waterfall**. At 81 seconds, 184 of 704 bins meet the threshold, up from
24 in the previous sweep. The difference is 22.7 percentage points.

![Movie night at 81 seconds. The readout names bin 484 and the cursor sits on the same peak.](assets/movie-night-inspect.png)

Bin 484 starts at 2460.375 MHz and ends just before 2460.500 MHz. Its
center rounds to 2460.438 MHz on the display. Both readouts should say
`-56.96 dBFS` in this synthetic example. Earlier versions could show the
next bin at the cursor. **Return to view** takes you back to 84 seconds.

### What the list can tell you

The list reports missing and clipped cells separately and skips comparisons
across incomplete coverage. It only announces selections on demand. Opening
a file replaces the case. This is keyboard navigation for a staged example.
Independent screen-reader trials and timing comparisons remain open in
[#45](https://github.com/pueo-labs/SeeFi/issues/45).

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
