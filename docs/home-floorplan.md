# Home Floorplan Studio

SeeFi turns a ring of radio sensors into a floorplan you can read — with named rooms, blind spots, glowing RF mesh beams, fading movement trails, and a plain-English activity log. You can upload a picture of your own home layout in the offline browser viewer, calibrate its scale, draw zones and walls, and even run a synthetic walk-by simulation before buying a single board.

## Try it in two minutes (no hardware)

1. Download [`seefi-viewer.html`](https://github.com/pueo-labs/SeeFi/releases/latest/download/seefi-viewer.html).
2. Open it in a browser and press **Case 002: Front window** (or switch to **Home Map** and press **Busy Evening** for two simultaneous crossing shadows).

In the responsive 2-column **Home Map** studio you can:

- Switch between **Ranch Home**, **Apartment**, and **Lab Room** starter presets, or load **Busy Evening** (2 crossing shadows).
- Press **Upload diagram** to place your own PNG, JPEG, WebP, or SVG floorplan underneath (decoded locally in your browser; nothing leaves your device), then adjust **Opacity** or **Clear**.
- Pick a single tool from the **Interactive Tool** bar:
  - **View / Play**: inspect the map, jump via the Activity Log, or play Case 002.
  - **Sensors**: click empty floor to add a node, drag nodes to move them, or remove the selected node.
  - **Draw Zone**: name a room (optionally check **Outside ring (blind spot)**) and click-drag a rectangle directly on the canvas.
  - **Draw Wall**: click-drag interior wall segments directly on the canvas.
  - **Calibrate Scale**: click two endpoints of a known wall or doorway on your uploaded diagram, enter meters, and press **Apply** to rescale nodes, walls, and zones together.
  - **Simulate Walk-By**: click 2+ waypoints across your own uploaded floorplan, pick **Fast & light (pet-sized)** or **Heavier (adult walking)** and a speed, and press **Run Walk-By** to run real Wilson–Patwari RTI physics right in WebAssembly — complete with glowing amber beams, trails, Activity Log, and **Save simulated `.csv`**.
- Toggle **RF Beams** (on by default) and **Coverage** preview (green ≥ 90%, amber ≥ 50%, red blind), resize `W(m)` / `D(m)`, and press **Save room.json**.
- Click any line in the **Activity Log** to jump the playhead directly to that moment, and attach local notes in that browser tab.

## On the command line and desktop

```sh
# Launch the animated Ranch Home Front Window demo directly (2D floorplan, [V] flips 2D/3D)
seefi-ui --home-demo

# Check which 2.4 GHz and 5 GHz Wi-Fi channels are least crowded (laptop only)
seefi home-wifi --out wifi-check.png

# Live OS Wi-Fi scan list with toggleable Channel Advisor HUD ([B] band, [A] advisor)
seefi-ui --live-wifi

# Generate a synthetic Front Window demo you can replay right away
seefi room-demo --mesh-out demo.csv --room-out room.json

# Print a chronological zone activity log, save a cumulative peak summary PNG with sidebar,
# export a single moment (--at-s), or export an animated APNG replay (--apng)
seefi room-replay demo.csv --room room.json --out replay.png --apng replay-anim.png
seefi room-replay demo.csv --room room.json --at-s 14 --out frame-14s.png

# Watch the replay in real time ([V] 2D/3D floorplan + live Activity Ticker, [X] 1x/2x/5x/10x)
seefi-ui --live-rti demo.csv --room room.json
```

## Using an existing ESPectre sensor, `.npz` archive, or home test

If you already run an ESPectre sensor on your local network:

```sh
seefi watch-motion --espectre http://<sensor-ip>:62587
```

ESPectre's own motion events pause while SeeFi reads the stream and resume when SeeFi exits. Both `seefi watch-motion --source-file` and `seefi home-test score` also auto-detect pure-Rust NumPy `.npz` CSI archives (`csi_data.npy` + optional `device_ticks_us.npy`/`timestamps_us.npy`/`timestamps_ms.npy`/`ts_ms.npy`).

To turn a consenting household recording into a single-use, score-only test of `b7-motion-share` (raw CSI never leaves your computer):

```sh
seefi home-test seal --recording session.seefi-csi --labels labels.csv --out test.seal.json --consent-all-present
seefi home-test score test.seal.json --recording session.seefi-csi --labels labels.csv --out receipt.json
```

## What SeeFi can — and cannot — tell you

- **Attenuation shadows, not faces or pets.** A fast, lighter shadow running to the front window might be a dog, or it might be a child. Radio cannot tell species or identity, so SeeFi says "lighter, fast shadow" and shows its uncalibrated ring.
- **Outside the sensor ring is blind.** Areas outside the walls (such as a porch) are hatched corner-to-corner because no link crosses them.
- **A quiet map is not an empty house.** Someone sitting still on a couch can disappear from change-based sensing.
- **Missing nodes are not people.** When a board loses power, SeeFi marks it offline and widens uncertainty instead of inventing a shadow.
- **Scan lists are not spectrum analyzers.** `seefi home-wifi` and `--live-wifi` see Wi-Fi beacons only, not airtime load or microwaves.

See [Legal and responsible use](legal-and-responsible-use.md) before running any live sensing at home.
