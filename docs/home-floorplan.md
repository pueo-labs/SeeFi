# Home Floorplan Studio

SeeFi turns a ring of radio sensors into a floorplan you can read — with named rooms, blind spots, fading movement trails, and a plain-English activity log. You can also upload a picture of your own home layout in the offline browser viewer and test sensor placements before buying boards.

## Try it in two minutes (no hardware)

1. Download [`seefi-viewer.html`](https://github.com/pueo-labs/SeeFi/releases/latest/download/seefi-viewer.html).
2. Open it in a browser and press **Case 002: Front window**.

In **Home Map** mode you can:

- Switch between **Ranch Home**, **Apartment**, and **Lab Room** starter presets.
- Press **Upload diagram** to place your own PNG, JPEG, or WebP floorplan underneath (decoded locally in your browser; nothing leaves your device).
- Adjust **Opacity**, **W(m)**, and **D(m)** to match your space.
- Toggle **Show coverage** to preview where a sensor layout finds a standing person (green ≥ 90%, amber ≥ 50%, red blind).
- Turn on **Edit sensors** to click and add nodes, drag nodes to move them, or remove a selected node, then **Export room.json**.
- Click any line in the **Activity Log** to jump the playhead directly to that moment, and attach local notes in that browser tab.

## On the command line and desktop

```sh
# Check which 2.4 GHz and 5 GHz Wi-Fi channels are least crowded (laptop only)
seefi home-wifi --out wifi-check.png

# Generate a synthetic Front Window demo you can replay right away
seefi room-demo --mesh-out demo.csv --room-out room.json

# Print a timestamped zone activity log and save a trail summary PNG
seefi room-replay demo.csv --room room.json --out replay.png

# Watch the replay in real time (press [V] to toggle 3D / 2D Floorplan, [X] for 1x/2x/5x/10x)
seefi-ui --live-rti demo.csv --room room.json
```

## Using an existing ESPectre sensor or home test

If you already run an ESPectre sensor on your local network:

```sh
seefi watch-motion --espectre http://<sensor-ip>:62587
```

ESPectre's own motion events pause while SeeFi reads the stream and resume when SeeFi exits.

To turn a consenting household recording into a single-use, score-only test of `b7-motion-share` (raw CSI never leaves your computer):

```sh
seefi home-test seal --recording session.seefi-csi --labels labels.csv --out test.seal.json --consent-all-present
seefi home-test score test.seal.json --recording session.seefi-csi --labels labels.csv --out receipt.json
```

## What SeeFi can — and cannot — tell you

- **Attenuation shadows, not faces or pets.** A fast, lighter shadow running to the front window might be a dog, or it might be a child. Radio cannot tell species or identity, so SeeFi says "lighter, fast shadow" and shows its uncalibrated ring.
- **Outside the sensor ring is blind.** Areas outside the walls (such as a porch) are hatched because no link crosses them.
- **A quiet map is not an empty house.** Someone sitting still on a couch can disappear from change-based sensing.
- **Missing nodes are not people.** When a board loses power, SeeFi marks it offline and widens uncertainty instead of inventing a shadow.
- **Scan lists are not spectrum analyzers.** `seefi home-wifi` and `--live-wifi` see Wi-Fi beacons only, not airtime load or microwaves.

See [Legal and responsible use](legal-and-responsible-use.md) before running any live sensing at home.
