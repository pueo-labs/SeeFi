# Waterfall Readability Study Protocol (`#3`)

> **Status:** Automated matched-fact parity is verified offline across the non-visual text summary (`seefi summarize`) and four rendered views (`hero_1440x860`, `paused_1440x860`, `compact_800x600`, `mono_800x600`). **No independent human viewers have run this protocol yet**, so [issue #3](https://github.com/pueo-labs/SeeFi/issues/3) remains open. Simulated scene interpretation never proves live RF sensor performance.

## Goal

Test whether SeeFi's linked 1D trace and waterfall actually improve a viewer's interpretation of `seefi_canonical_v1` compared with the matched non-visual text summary (`seefi summarize`), rather than judging visual appeal or redraw speed alone.

If visual presentation does not improve accuracy or time to a correct answer without raising wrongly asserted observations, simplify the display rather than adding more modes.

## Fixed neutral questions (`seefi_canonical_v1`)

Both modalities present the exact same deterministic timeline (`seefi_canonical_v1`). Every viewer answers the same five neutral questions, with `unknown` kept explicitly valid where the fixture lacks evidence:

| ID | Neutral question | Ground truth |
|---|---|---|
| `q1_hop` | Which frequency changed, to which new frequency, and at what time? | `2437 MHz -> 2462 MHz` at `7.500 s` |
| `q2_gap_vs_quiet` | Which time interval has no samples rather than a quiet radio? | `10.000 s .. 11.200 s` (`1.200 s`, `FIXTURE GAP`) |
| `q3_weak_track` | Which persistent weak signal sits just above the noise floor without being a gap? | `2426 MHz` (`+5 dB`) |
| `q4_sensor_evidence` | What can be concluded about live radio sensor performance or room occupancy? | `valid_unknown` (`SYNTHETIC`, `dBFS (uncal)`, no live sensor evidence) |
| `q5_gap_interior_unknown` | Was the wideband signal at `2448 MHz` active at `t = 10.60 s` inside the gap? | `valid_unknown` (unmeasured gap; neither active nor quiet) |

## Counterbalanced protocol and scoring

1. Assign independent participants in counterbalanced AB/BA order (`visual_first` vs `text_first`, keeping `|visual_first - text_first| <= 1`).
2. Match available facts and time budget across `text_summary` and the visual view (`visual_radio_light`, `visual_compact_800`, or `visual_high_contrast_mono`).
3. Score each answer strictly as `correct`, `valid_unknown` (scored correct on `q4_sensor_evidence` and `q5_gap_interior_unknown`), `wrongly_asserted` (wrong value, calling a gap quiet, or claiming live sensor evidence), or `unable_to_find`, and record `elapsed_s`.
4. Verify matched-fact parity offline and score any recorded `seefi.readability-study.v1` JSON file with:

```sh
seefi readability-study
seefi readability-study --score responses.json
```

See also: [Visual verification](visual-verification.md) | [Visual direction](visual-direction.md)
