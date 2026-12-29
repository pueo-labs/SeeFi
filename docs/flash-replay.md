# When one sweep falls between rows

The [short flash experiment](https://github.com/pueo-labs/SeeFi/issues/47)
asks what a reader loses when 6,300 sweeps fit into a small waterfall.
At 300 rows only 5 of 120 isolated pulses changed their expected pixel.
A six-pixel mark beside the plot preserved all 120 source references
without repainting the data. The viewer still uses its ordinary renderer.

## Read the same replay three ways

Seed 12, 300 rows. The newest sweep is at the top. The hatched band
is a three-second acquisition gap. The leftmost bright strokes are
clipped samples and the green block lasts 4.5 seconds. Neither is a pulse.

**Current view.** The trace at the top shows a peak but cannot tell
you when it happened. Look for the short strokes in the waterfall.

![Ordinary waterfall with a sustained block and a hatched gap](assets/flash-0.png)

**Peak in the plot.** A bright stroke fills the winning frequency bin
for one display row. That row spans about 220 ms. The source pulse
lasted only one 10 ms sweep, so the stroke can exaggerate its duration.

![Bright horizontal strokes added at ten peak bins](assets/flash-1.png)

**Peak beside the plot.** Ten short ticks appear just left of the color
scale. Each has an original timestamp and a bin in memory. The static
image has no interactive selection.

![Same ordinary plot with ten ticks in the right margin](assets/flash-2.png)

## Reproduce

From the checkout run the following commands. Use a fresh directory
for frame export because the example refuses to overwrite existing images.

~~~sh
cargo test --locked -p seefi-core --example flash
cargo run --locked --release -p seefi-core --example flash > replay.csv
~~~

Pass `-- --frames` after `--example flash` on the second command to save
the three PNGs in the working directory. No receiver or network is used.

The [example](../crates/seefi-core/examples/flash.rs) creates 24 synthetic
66-second timelines at 10 ms intervals, with 16 bins of 125 kHz each.
It pairs each replay with the same input minus ten isolated pulses.
The pulses are -42 dBFS against -92 dBFS. The sustained block is
-65 dBFS. The fixed -55 dBFS cutoff applies only to measured samples.
Each bucket counts measured, missing and clipped cells separately.
It keeps the strongest measured cell, its time and the lower edge of
its half-open bin. Ties keep the first cell. A gap suppresses the whole
bucket, even if a real pulse falls at its edge.

## Held-out results

Seeds 12 through 23 of the [recorded run](assets/flash-replay.csv) are
the holdout. A hit means the RGB value at the expected row and bin
center (or tick) differs from the matched control. Both overlays also
had to retain the exact source time and frequency. All quiet controls
had zero false marks. The three sizes reuse the same 120 events.

| Rows | Ordinary hits | Peak hits | Margin hits | Ordinary p95 | Peak p95 | Margin p95 |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 100 | 1 | 120 | 120 | 1,240 us | 1,362 us | 1,426 us |
| 300 | 5 | 120 | 120 | 1,947 us | 2,191 us | 2,102 us |
| 600 | 11 | 120 | 120 | 3,159 us | 3,169 us | 3,180 us |

Each replay contributes one median of three release-mode redraws per
method, rotating the order. Times include the base renderer and exclude
PNG encoding. With 12 replays the nearest-rank 95th percentile is the
maximum. The largest paired margin slowdown was 17.1% on this Windows
run. That leaves little room under the 20% limit. Repeat on target
hardware before deciding. Timing varies, and these offsets share a
single layout, so individual pulses cannot be treated as independent
trials of general performance.

## Overlapping flashes, gap-edge pulses and duration honesty

Run the harder synthetic fixture (`--overlap`) with 14 events per replay across
the same 24 seeds (6 isolated 10 ms flashes, 2 same-bucket pairs of a -42 dBFS
primary and a -48 dBFS secondary 20 ms apart, 2 gap-edge flashes touching a
3-second gap at 30.05 s..33.05 s, and 2 separate 3-sweep bursts flanking that
gap):

~~~sh
cargo test --locked -p seefi-core --example flash
cargo run --locked --release -p seefi-core --example flash -- --overlap > overlap.csv
~~~

Held-out seeds 12 through 23 (12 replays x 14 events = 168 events, including 48
overlapping-bucket flashes and 24 gap-edge flashes; all 12 matched quiet
controls had zero false marks and zero plot RGB changes):

| Rows | Ordinary hits | Single-margin hits | Multi-margin hits | Overlap (Single / Multi) | Gap-edge (Single / Multi) | Multi duration errors | Ordinary p95 | Single p95 | Multi p95 |
| ---: | ---: | ---: | ---: | --- | --- | ---: | ---: | ---: | ---: |
| 100 | 1 / 168 | 96 / 168 | 168 / 168 | 24 / 48 vs 48 / 48 | 0 / 24 vs 24 / 24 | 0 | 2,054 us | 2,474 us | 2,454 us |
| 300 | 6 / 168 | 96 / 168 | 168 / 168 | 24 / 48 vs 48 / 48 | 0 / 24 vs 24 / 24 | 0 | 3,391 us | 4,605 us | 4,321 us |
| 600 | 14 / 168 | 108 / 168 | 168 / 168 | 24 / 48 vs 48 / 48 | 0 / 24 vs 24 / 24 | 0 | 4,918 us | 5,321 us | 5,282 us |

The single-winner margin missed every weaker overlapping pulse (24 of 48) and
every gap-edge pulse (0 of 24) because a single `best` value drops secondary
events and `if row.gap { continue; }` suppressed partially gapped buckets. The
bounded multi-event margin summary (`MAX_EVENTS_PER_ROW = 8`) recovered all 168
of 168 events at 100, 300 and 600 rows with exact contiguous-sweep durations
(10 ms for 1-sweep flashes and two separate 30 ms bursts across the gap, with
zero invented duration across gaps and zero events attributed to missing or
clipped cells).

## Core library API, duration honesty and redraw overhead

The multi-event margin summary and right-gutter tick overlay now live in
`seefi_core::flash_margin` (`summarize_flash_margin`, `draw_flash_margin_overlay`,
and opt-in `RenderConfig::flash_margin_threshold_db` via
`render_instrument_with_flash_margin`), with an opt-in CLI flag
`seefi render <META_JSON> --out <PNG> --flash-margin-db <DB>`. Default
rendering keeps `flash_margin_threshold_db: None` so existing desktop and
browser outputs stay byte-for-byte unchanged.

Each retained `FlashEvent` records exact monotonic `start_ns`, `end_ns`,
`peak_ts_ns`, `sweep_count`, `estimated_duration_ns`, the enclosing display
`row_span_ns`, half-open `[bin_low_hz, bin_high_hz)`, `adjacent_gap`, and a
`FlashDurationClass` (`SingleSweepFlash`, `ShortBurst`, `SustainedRun`) so
inspection readouts distinguish a 10 ms flash from a 220 ms pixel row. Row
overflow past `MAX_EVENTS_PER_ROW` increments `truncated_events` instead of
dropping events silently.

With a single-pass quiet-sweep fast path (outlined cold event-start helper,
monotonic row-bound caching, and cached frequency-zoom window), three
consecutive release passes of `flash --overlap` on held-out seeds 12 through 23
(Windows Ryzen 9 5950X, 168 of 168 events, 0 duration errors, 0 false marks,
untouched plot RGB) measured:

| Rows | Quiet-window Ordinary p50 / p95 | Quiet-window Multi p50 / p95 | Quiet-window p50 / p95 overhead | Loaded-host p95 overhead range (3 runs) |
| ---: | ---: | ---: | ---: | ---: |
| 100 | 1,175 / 1,189 us | 1,332 / 1,356 us | +13.4% / +14.0% | +14.0% to +15.4% |
| 300 | 1,846 / 1,897 us | 2,002 / 2,057 us | +8.5% / +8.4% | +8.4% to +30.2% |
| 600 | 2,867 / 2,903 us | 3,024 / 3,073 us | +5.5% / +5.9% | +5.9% to +19.6% |

The added work stays roughly constant at +156 to +170 us across all three
heights (+5.9% to +14.0% p95 during quiet windows, well below the 20% ceiling),
though one concurrent-build spike on this shared Windows host still pushed a
loaded 300-row pass to +30.2%.

## What would change the decision

Confirm p95 redraw overhead on a dedicated idle target machine (especially at
100 and 300 rows) and run an independent human reader check confirming people
can return to the exact sweep and bin and distinguish a 10 ms flash from a
sustained signal without extending either across a gap. Pixel changes and
automated readouts alone cannot establish a tenfold improvement for readers.
