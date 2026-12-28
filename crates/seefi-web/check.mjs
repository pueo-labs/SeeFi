// Runs the finished page's program without a browser: node check.mjs <page.html>
// Checks that it needs nothing from outside, draws the reference image exactly, opens files,
// and exercises the Home Map, Case 002, coverage preview, sensor editing, and room.json export.
import { readFileSync } from "node:fs";
import { createHash } from "node:crypto";
import assert from "node:assert/strict";

const page = readFileSync(process.argv[2], "utf8");
const REFERENCE = "a24a9399b71f2513";
const desktop = readFileSync(new URL("../../docs/assets/paused-hop-gap.png", import.meta.url));
assert.equal(createHash("sha256").update(desktop).digest("hex").slice(0, 16), REFERENCE,
  "the published desktop frame has drifted from the reference");

// Nothing in the page may fetch, and the browser is told to refuse it as well.
assert.match(page, /Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline' 'wasm-unsafe-eval'; style-src 'unsafe-inline';/);
const own = page.replace(/<script id="program"[^>]*>[^<]*<\/script>/, "");
assert.notEqual(own, page);
for (const word of ["http:", "https:", "fetch(", "XMLHttpRequest", "WebSocket", "sendBeacon", "import(", " src=", "<link"])
  assert.ok(!own.includes(word), `the page contains ${word}`);

const program = Buffer.from(page.match(/<script id="program"[^>]*>([^<]*)</)[1], "base64");
const module = await WebAssembly.compile(program);
assert.deepEqual(WebAssembly.Module.imports(module), [], "the program must not import anything");
const core = (await WebAssembly.instantiate(module, {})).exports;
const text = () => new TextDecoder().decode(new Uint8Array(core.memory.buffer, core.seefi_text(), core.seefi_text_len()));

assert.equal(core.seefi_reference_digest(), 1, text());
assert.equal(text().slice(0, 16), REFERENCE, "the image differs from the desktop's");

const open = files => {
  for (const [name, body] of files) {
    const n = new TextEncoder().encode(name), b = new TextEncoder().encode(body);
    const at = core.seefi_input(n.length + b.length);
    new Uint8Array(core.memory.buffer, at, n.length + b.length).set([...n, ...b]);
    assert.equal(core.seefi_add_file(n.length), 1);
  }
  return core.seefi_open();
};
assert.equal(core.seefi_draw(0, 800, 600, 0), 0, "nothing is open yet");
assert.equal(core.seefi_example(), 1);
for (const view of [0, 1]) for (const [w, h] of [[360, 640], [1280, 720]]) assert.equal(core.seefi_draw(view, w, h, 0), 1, text());
// The case timeline ends at the current scene and drives the same tap
// decisions as the picture. A gap is selectable without inventing a bin.
assert.equal(core.seefi_case_rows(), 0);
assert.equal(core.seefi_case_start(), 1);
assert.equal(core.seefi_case_rows(), 1);
assert.equal(text().split("\n").length, 169);
assert.doesNotMatch(text(), /Gap from|router|microwave/i);
assert.equal(core.seefi_case_cell(169, 0, 0), 0);
assert.equal(core.seefi_case_cell(3, 1, 1), 0, "first scene requires a button");
core.seefi_seek(45000);
assert.equal(core.seefi_case_cell(5, 704, 0), 1);
assert.match(text(), /Bin 704 .*dBFS \(uncal\)/);
assert.equal(core.seefi_case_return(), 45000);
assert.equal(core.seefi_case_return(), -1);
assert.equal(core.seefi_case_press(0), 2);
assert.equal(core.seefi_case_cell(3, 500, 1), 2);
for (let i = 0; i < 3; i++) {
  assert.equal(core.seefi_case_press(0), 2);
  assert.equal(core.seefi_case_give_up(), 2);
}
assert.equal(core.seefi_case_press(0), 2);
assert.equal(core.seefi_case_press(1), 2);
assert.equal(core.seefi_case_rows(), 1);
const gap = text().split("\n").findIndex(line => line.includes("Gap from 130000 to 144000"));
assert.ok(gap > 0);
assert.equal(core.seefi_case_cell(gap, 0, 0), 1);
assert.match(text(), /Power is unknown/);
assert.doesNotMatch(text(), /Bin |dBm/);
assert.equal(core.seefi_case_cell(gap, 0, 1), 2);
assert.match(text(), /14 seconds/);

// Linked change-timeline exports (#45): overview, time intervals, frequency bands, compare, jump, return
assert.equal(core.seefi_nav_timeline_json(), 1, text());
const nav = JSON.parse(text());
assert.equal(nav.overview.gap_intervals, 1);
assert.ok(nav.intervals.length >= 4 && nav.bands.length === 8);
const navGap = nav.intervals.find(iv => iv.is_gap === 1);
assert.ok(navGap && navGap.start_ms === 130000 && navGap.end_ms === 144000);
assert.equal(core.seefi_nav_compare(navGap.index), 1, text());
assert.match(text(), /power is unknown/i);
assert.doesNotMatch(text(), /router|microwave|oven|speaker|bulb|dBm/i);
core.seefi_seek(45000);
assert.equal(core.seefi_nav_jump(navGap.row_index, 0, 0), 1, text());
assert.match(text(), /power is unknown/i);
assert.equal(core.seefi_nav_return(), 45000);
const row = s => `2026-01-01, 12:00:0${s}, 100000000, 100500000, 100000.00, 20, -30, -31, -32, -33, -34\n`;
assert.equal(open([["scan.csv", row(0) + row(5)]]), 1, text());
assert.match(text(), /REPLAY/);
assert.equal(core.seefi_case_rows(), 0, "a file replaces the case");
assert.equal(open([["photo.jpg", "not a scan"]]), 0);
assert.equal(core.seefi_draw(0, 800, 600, 0), 1, "a failed open must keep the old recording");

// Home Floorplan Studio checks
assert.equal(core.seefi_home_open_preset(0), 1, text());
assert.equal(core.seefi_home_draw(800, 600, 0), 1, text());
assert.equal(core.seefi_home_toggle_coverage(1), 1, text());
assert.equal(core.seefi_home_draw(800, 600, 0), 1, text());
assert.equal(core.seefi_home_add_node_px(400, 300, 800, 600), 1, text());
assert.equal(core.seefi_home_remove_selected_node(), 1, text());
assert.equal(core.seefi_home_export_json(), 1, text());
assert.match(text(), /"zones"/);

// Case 002 checks
assert.equal(core.seefi_home_open_case(), 1, text());
assert.equal(core.seefi_home_events_json(), 1, text());
assert.match(text(), /Front Window/);
assert.equal(core.seefi_home_draw(800, 600, 0), 1, text());
assert.equal(core.seefi_home_set_transparent(1), undefined);
assert.equal(core.seefi_home_draw(800, 600, 0), 1, text());

// Wave 46 studio exports: busy evening, RF links, wall/zone draw, scale calibration, custom walk-by & CSV export
const putStr = s => {
  const b = new TextEncoder().encode(s);
  const at = core.seefi_input(b.length);
  new Uint8Array(core.memory.buffer, at, b.length).set(b);
};
assert.equal(core.seefi_home_open_busy_evening(), 1, text());
assert.match(text(), /Busy Evening/);
assert.equal(core.seefi_home_toggle_links(0), 1, text());
assert.equal(core.seefi_home_draw(800, 600, 0), 1, text());
assert.equal(core.seefi_home_toggle_links(1), 1, text());
assert.equal(core.seefi_home_draw(800, 600, 0), 1, text());

assert.equal(core.seefi_home_add_wall_px(250, 220, 500, 220, 800, 600), 1, text());
assert.equal(core.seefi_home_undo_wall(), 1, text());
putStr("Nursery");
assert.equal(core.seefi_home_add_zone_px(260, 240, 420, 380, 800, 600, 0), 1, text());
assert.equal(core.seefi_home_undo_zone(), 1, text());
assert.equal(core.seefi_home_dims_json(), 1, text());
const dimsBefore = JSON.parse(text());
assert.equal(core.seefi_home_calibrate_scale_px(200, 300, 400, 300, 5.0, 800, 600), 1, text());
assert.equal(core.seefi_home_dims_json(), 1, text());
const dimsAfter = JSON.parse(text());
assert.ok(Math.abs(dimsAfter.width_m - dimsBefore.width_m) > 0.1, "scale calibration must resize room");

putStr("800,600;240,260;400,300;540,340");
assert.equal(core.seefi_home_simulate_walkby(1.3, 1), 1, text());
assert.match(text(), /simulated/);
assert.equal(core.seefi_home_draw(800, 600, 0), 1, text());
assert.equal(core.seefi_home_export_sim_csv(), 1, text());
assert.match(text(), /ts_ms,tx_id,rx_id,rssi_dbm/);

// Wave 49 studio exports: auto-ring, suggest-node, zone summary, hover info, multi-path & 2-shadow sample
assert.equal(core.seefi_home_auto_ring(8), 1, text());
assert.match(text(), /8/);
assert.equal(core.seefi_home_suggest_node(), 1, text());
assert.match(text(), /coverage/);
assert.equal(core.seefi_home_hover_info(400, 300, 800, 600), 1, text());
assert.match(text(), /m · /);
assert.equal(core.seefi_home_load_sample_walkby(), 1, text());
assert.match(text(), /2-shadow/);
assert.equal(core.seefi_home_zone_summary_json(), 1, text());
assert.match(text(), /"visits"/);
putStr("800,600\n1.5,0.0,1;240,260;400,300;540,340\n0.9,2.0,0;560,260;400,320;260,340");
assert.equal(core.seefi_home_simulate_multi_walkby(), 1, text());
assert.match(text(), /2 path/);
console.log(`PASS: browser viewer matches reference (${REFERENCE}), imports nothing, and Movie night navigation + Home Studio 2.0 + Case 002 + Multi Walk-By Sim work`);
