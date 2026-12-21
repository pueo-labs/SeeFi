# Opening recordings from other tools

SeeFi can open recordings you already have. Each command writes a `.seefi-meta.json` file that `seefi-ui`, `seefi render` and `seefi summarize` can read.

| You have | Command |
|---|---|
| An RTL-SDR scan from `rtl_power` | `seefi import-rtl-power scan.csv --out-dir out --stem scan` |
| A SigMF recording (`.sigmf-meta` and `.sigmf-data` side by side) | `seefi import-sigmf rec.sigmf-meta --out-dir out --stem rec` |
| A scan from `hackrf_sweep` | `seefi import-hackrf sweep.csv --out-dir out --stem sweep` |

Then open it:

```sh
seefi-ui out/rec.seefi-meta.json
```

## What the levels mean

All imported levels are relative. None of them is dBm at the antenna.

- **SigMF:** 0 dB is a full-scale tone centred on a bin.
- **`rtl_power`:** the tool prints "dBm", but nothing in it is calibrated. SeeFi shows the same numbers under its uncalibrated label. Compare levels only within one scan.

## RTL-SDR scans

- Missing sweeps appear as gaps, and missing or damaged rows are left blank. Nothing is filled in.
- `rtl_power` repeats the last value on every line. SeeFi drops the copy.
- `rtl_power` copies a neighbouring bin over the centre of each tuning to hide the receiver's DC spike, so a narrow signal exactly there cannot be seen.
- The step between bins is often a fraction of a hertz off a whole number. SeeFi rounds the bin width up and keeps the stronger level when two source bins share one, so signals stay within one bin of their true frequency.

## SigMF recordings

- `--fft` sets the detail in frequency (default 1024) and `--sweeps` the number of rows in time (default about 320). For slow recordings, SeeFi suggests a smaller `--fft`.
- Every sample is used. Raw samples are read once and are not kept.
- If the timestamps show that time was lost between captures, SeeFi marks a gap.
- SeeFi warns when samples sit at full scale, which suggests an overloaded receiver.
- Complex 8, 16 and 32-bit integers and 32 and 64-bit floats are supported, in either byte order.
- Not supported: real-valued samples, several channels in one file, retuning during a recording, and data files with extra headers. SeeFi says which one it found.
- The optional SHA-512 checksum in the metadata is not checked.

## How this was checked

- Tests place tones at known frequencies and levels in nine sample formats, and in a scan printed the way the [`rtl_power` source](https://github.com/osmocom/rtl-sdr/blob/master/src/rtl_power.c) prints it.
- Three published recordings import correctly: [a satellite modem test](https://doi.org/10.5281/zenodo.13371136), [a packet radio link](https://doi.org/10.5281/zenodo.17506777) and [a Crab pulsar observation](https://doi.org/10.5281/zenodo.13143544). For the last two, the median level, peak level and peak frequency match a separate NumPy calculation.
- No scan from a real RTL-SDR receiver has been tested yet.

Record only what you are allowed to receive. See [legal and responsible use](legal-and-responsible-use.md).
