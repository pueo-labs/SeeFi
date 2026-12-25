# Home Floorplan Studio

SeeFi turns a ring of radio sensors into a floorplan you can read — with named rooms, blind spots, glowing RF mesh beams, fading movement trails, room-by-room activity summaries, and a plain-English activity log. You can upload a picture of your own home layout in the offline browser viewer, auto-ring or optimize sensor placement, calibrate its scale, draw zones and walls, and run multi-shadow walk-by simulations before buying a single board.

![Home Floorplan Studio cumulative peak replay with room badges, hatched porch blind spot, golden RF corridor beams, cyan trails, and chronological activity log](assets/home-floorplan-demo.png)

*Synthetic Ranch Home replay (`seefi room-demo` → `seefi room-replay`). Uncalibrated rings, hatched outside-ring blind spot, zero species or identity claims.*

## Try it in two minutes (no hardware)

1. Download [`seefi-viewer.html`](https://github.com/pueo-labs/SeeFi/releases/latest/download/seefi-viewer.html).
2. Open it in a browser and press **Case 002: Front window** (or switch to **Home Map** and press **Busy Evening** for two simultaneous crossing shadows).

In the responsive 2-column **Home Map Studio 2.0** you can:

- Switch between **Ranch Home**, **Apartment**, and **Lab Room** starter presets, or load **Busy Evening** (2 crossing shadows).
- Press **Upload diagram** to place your own PNG, JPEG, WebP, or SVG floorplan underneath (decoded locally in your browser; nothing leaves your device), then adjust **Opacity** or **Clear**.
- Hover anywhere on the floorplan to see live `(x, y)` meters and the current zone name in the bottom-left HUD pill.
- Pick a single tool from the **Interactive Tool** bar:
  - **View / Play**: inspect the map, jump via the Activity Log, or play Case 002.
  - **Sensors**: click empty floor to add a node, drag nodes to move them, remove the selected node, place **Auto-ring 8** / **Auto-ring 12**, or click **Suggest best spot** (runs WASM-safe coverage optimization along the walls and lights up the coverage preview).
  - **Draw Zone**: name a room (optionally check **Outside ring (blind spot)**) and click-drag a rectangle directly on the canvas.
  - **Draw Wall**: click-drag interior wall segments directly on the canvas.
  - **Calibrate Scale**: click two endpoints of a known wall or doorway on your uploaded diagram, enter meters, and press **Apply** to rescale nodes, walls, and zones together.
  - **Simulate Walk-By**: click 2+ waypoints across your own uploaded floorplan, pick **Fast & light (pet-sized)** or **Heavier (adult walking)**, speed, and start delay, queue up to 4 simultaneous paths (or press **2-shadow sample**), and press **Run Walk-By** to run real Wilson–Patwari RTI physics right in WebAssembly — complete with glowing amber beams, trails, Room Summary pills, Activity Log, and **Save `.csv`**.
- Toggle **RF Beams** (on by default) and **Coverage** preview (green ≥ 90%, amber ≥ 50%, red blind), resize `W(m)` / `D(m)`, and press **Save PNG** or **Save room.json**.
- Click any line in the **Activity Log** to jump the playhead directly to that moment, and attach local notes in that browser tab.

## Wi-Fi dead-zone mapper & channel check (laptop only)

![Home Wi-Fi dead-zone floorplan map showing localized 1.25 m signal halos, room health badges, and an explicitly unmeasured Dining room](assets/home-wifi-map.png)

*Synthetic survey (`seefi wifi-map --demo`). Halos stop at 1.25 m from each measured spot so unmeasured rooms stay blank instead of guessed.*

![Home Wi-Fi channel check showing overlapping 2.4 GHz congestion with underlined non-overlapping channels 1, 6, and 11, and 5 GHz non-DFS crowding](assets/home-wifi-check.png)

*Synthetic scan list (`seefi home-wifi --synthetic`). Sees Wi-Fi beacons only — not airtime load or non-Wi-Fi noise like microwaves.*

## On the command line and desktop

```sh
# Launch the animated Ranch Home Front Window demo directly
# Keys: [V] 2D/3D, [L] RF beams, [X] replay speed, [R] restart demo, Space pause
seefi-ui --home-demo

# Check which 2.4 GHz and 5 GHz Wi-Fi channels are least crowded (or watch live)
seefi home-wifi --out wifi-check.png
seefi home-wifi --watch --interval-s 3

# Map room-by-room Wi-Fi dead zones from a survey CSV (x_m,y_m,rssi_dbm[,label])
seefi wifi-map --demo --out wifi-map.png
seefi wifi-map my-survey.csv --room room.json --out wifi-map.png

# Live OS Wi-Fi scan list with toggleable Channel Advisor HUD ([B] band, [A] advisor)
seefi-ui --live-wifi

# Generate a synthetic Front Window demo you can replay right away
seefi room-demo --mesh-out demo.csv --room-out room.json

# Print a room-by-room activity summary + chronological log, save summary PNG with sidebar,
# export a single moment (--at-s), or export an animated APNG replay (--apng)
seefi room-replay demo.csv --room room.json --out replay.png --apng replay-anim.png
seefi room-replay demo.csv --room room.json --at-s 14 --out frame-14s.png

# Watch the replay in real time ([V] 2D/3D floorplan + live Activity Ticker, [L] beams, [X] speed)
seefi-ui --live-rti demo.csv --room room.json
```

## Using an existing ESPectre sensor, `.npz` archive, or home test

If you already run an ESPectre sensor on your local network:

```sh
seefi watch-motion --espectre http://<sensor-ip>:62587
```

ESPectre's own motion events pause while SeeFi reads the stream and resume when SeeFi exits. Both `seefi watch-motion --source-file` and `seefi home-test score` also auto-detect pure-Rust NumPy `.npz` CSI archives with IEEE CRC-32 checks (`csi_data.npy` as `int8`/`int16`/`float32` + optional timestamp arrays).

To turn a consenting household recording into a single-use, score-only test of `b7-motion-share` (raw CSI never leaves your computer):

```sh
seefi home-test seal --recording session.seefi-csi --labels labels.csv --out test.seal.json --consent-all-present
seefi home-test verify-seal test.seal.json --recording session.seefi-csi --labels labels.csv
seefi home-test score test.seal.json --recording session.seefi-csi --labels labels.csv --out receipt.json
seefi home-test check-receipt receipt.json
```

## What SeeFi can — and cannot — tell you

- **Attenuation shadows, not faces or pets.** A fast, lighter shadow running to the front window might be a dog, or it might be a child. Radio cannot tell species or identity, so SeeFi says "lighter, fast shadow" and shows its uncalibrated ring.
- **Outside the sensor ring is blind.** Areas outside the walls (such as a porch) are hatched corner-to-corner because no link crosses them.
- **A quiet map is not an empty house.** Someone sitting still on a couch can disappear from change-based sensing.
- **Missing nodes are not people.** When a board loses power, SeeFi marks it offline and widens uncertainty instead of inventing a shadow.
- **Unmeasured rooms stay unmeasured.** `seefi wifi-map` draws localized `<= 1.25 m` halos around real survey spots and never extrapolates across unmeasured rooms.
- **Scan lists are not spectrum analyzers.** `seefi home-wifi` and `--live-wifi` see Wi-Fi beacons only, not airtime load or microwaves.

See [Legal and responsible use](legal-and-responsible-use.md) before running any live sensing at home.
