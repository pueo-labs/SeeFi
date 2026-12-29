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

The linked **Explore waterfall changes (keyboard timeline)** panel derives a bounded three-level model (overview, contiguous change intervals / frequency sub-bands, and exact cell readout) from the exact same replay bins and gap flags as the waterfall canvas. It works on **Case 001** (capped strictly at the current scene so future scenes never leak) and on the built-in **Example** or opened recordings:

- **Time first (intervals):** groups sweeps into contiguous quiet intervals, active intervals, high-activity bursts, explicit gaps, and incomplete coverage. Use **Previous change** (`[`), **Next change** (`]`), and **Compare neighbors** (`K`) to inspect transitions without comparing power across gaps or incomplete sweeps.
- **Frequency first (sub-bands):** divides the visible band into 8 linked sub-bands with active sweep counts, gap counts, and peak cells so narrow periodic signals remain directly reachable without scanning every sweep.
- **Bidirectional focus:** press `Enter` on an interval or sub-band (or **Show on waterfall**) to jump to the exact time and frequency bin and focus the canvas; press `C` on the canvas to return focus to the current interval/sub-band, or `B` / **Return to view** to restore the prior time, zoom, and cursor.
- **Honest epistemic boundaries:** missing and clipped cells are reported separately, explicit gaps report `power is unknown` (never silence or `0 dB`), provenance and calibration (`SYNTHETIC` / `REPLAY`, `dBFS (uncal)` vs. `dBm`) stay explicit at every level, announcements fire only on demand (never on animation frames), and no device, person, or cause is inferred.

#### Automated keyboard-mechanics benchmark

`cargo test --locked -p seefi-web --test change_nav_benchmark -- --nocapture` compares command counts across existing keyboard stepping (`500 ms` `ArrowUp`/`ArrowDown` + `Description`), coarse-to-fine direct slider seek + `Description`, a plain sequential sweep table, and the linked change timeline on both **Case 001: Movie night** (`160 s`, `293` sweeps + `1` explicit `14 s` gap) and a second deterministic synthetic replay (`120 s`, two bursts, quiet intervals, and one `12 s` gap):

| Fixture | 500 ms stepping + Description | Direct slider seek + Description | Plain sweep table | Linked change timeline | Reduction vs. 500 ms / table / direct seek | Correct ranges | Gap-as-silence errors |
|---|---:|---:|---:|---:|---|---:|---:|
| Movie night (`Case 001`, 160 s, 5 clues) | `289` | `N/A` (varies by scene) | `261` | `15` | `19.3x` / `17.4x` | `5 / 5` | `0` |
| Synthetic two-burst / quiet / gap (`120 s`, 4 targets) | `217` | `39` | `193` | `13` (`10` nav-only) | `16.7x` / `14.8x` / `3.0x` | `4 / 4` | `0` |

These automated tests verify keyboard mechanics, exact time ranges, and zero gap-as-silence errors only. Independent daily screen-reader user trials remain open in [#45](https://github.com/pueo-labs/SeeFi/issues/45) before claiming accessibility.

#### CLI time-frequency change localization (`seefi ask-changes` and `seefi verify-change-query`)

To ask a waterfall directly where it changes across both time and frequency from the CLI (without changing default rendering):

```sh
seefi ask-changes --case-001 --until-ms 84000
seefi ask-changes --case-001 --json
seefi ask-changes --replay <path>.seefi-meta.json
seefi verify-change-query
```

`seefi_core::change_query` clusters sweep-to-sweep bin steps (`band_onset`, `band_offset`, `band_surge`, `band_drop`) independently along frequency so narrow single-band bursts (<1% of total bins) and simultaneous or staggered multi-band changes are localized accurately. Explicit acquisition gaps reset sweep-to-sweep differencing so no transition is fabricated across unmeasured time; quiet or steady baselines report `no_change_detected` (zero false calls), while quiet replays containing gaps report `coverage_gaps_only` with an explicit uncertainty note. `seefi verify-change-query` runs all 8 deterministic checks and planted negative controls offline.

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
