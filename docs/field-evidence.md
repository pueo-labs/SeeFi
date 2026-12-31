# Field evidence: SeeFi on real radio measurements

Every other result in this repository comes from signals SeeFi generated for itself. This page is different. It runs SeeFi's solver and motion detectors on measurements of real people in real rooms that other researchers recorded and published.

**These results do not qualify any hardware or room.** The recordings are replays made with other people's equipment, and each dataset is small.

| Question | Answer |
|---|---|
| Can the RTI solver find a real person from radio loss alone? | Yes. With 20 readings averaged, single people were placed within 0.10–0.35 m. With two or three people the error rose to about 0.5–0.7 m. |
| Can it tell several people apart? | Better than before. In an office with 32 radios, one and two people are now usually counted right, three and four are not. The rings held 2 and 3 people more than 90% of the time, but one person in another office only 72%. That test failed, so rings stay uncalibrated. |
| Can SeeFi predict what a layout will see? | Roughly. The planner's average error and detection rate came close to the measured ones, but single scenes differed a lot. |
| Does the uncertainty ring hold the true position? | With 20 readings averaged: for one person, yes; for several people, not dependably. Overall it held 58–81%. The ring is no longer called a 90% ring. |
| Can SeeFi measure distance from Bluetooth tones? | Yes, between two devices that stand still. The typical error was 0.2 m in sight, up to 72 m outdoors, and 0.6 m with something in the way. A reflection can still add several meters. |
| Do the motion detectors catch real motion? | Not proven. Two new detectors were tested on data they had never seen, and both missed their goal: one raised too many false alarms, the other missed most walking. A third fixes both problems on paper and awaits its own test. |

## 1. Finding people with radio tomography

**Data.** [UWB RTI Experimental Dataset](https://doi.org/10.5281/zenodo.22887255) by Hyo-Jun Park and Byung-Jun Jang (2026, CC BY 4.0), published with [their paper](https://www.mdpi.com/1424-8220/26/24/7957). Four transmitters and four receivers face each other across a 3 m square, giving 16 links. There is one empty-room calibration (100 frames) and six scenes of one to three people standing at surveyed positions (200 frames each).

**Method.** SeeFi's default path width, smoothness and regularization were used on 10 cm pixels. They were not tuned on this data. Hotspots are taken strongest first, at most one per person, and paired with the true positions so that the total distance is smallest.

| Signal | Readings averaged | People located | RMSE | Inside ring | Empty-room images with a false hotspot |
|---|---:|---:|---:|---:|---:|
| Total power (RSS) | 1 | 75.2% | 0.87 m | 72% | 0 of 100 |
| Total power (RSS) | 20 | 100% | 0.58 m | 58% | 0 of 5 |
| First path only | 1 | 85.7% | 0.86 m | 76% | 0 of 100 |
| First path only | 20 | 100% | 0.45 m | 81% | 0 of 5 |

**What this changed in SeeFi**

- **False hotspots.** With the old fixed threshold, 89 of 100 single-reading images of the *empty* room showed a hotspot. SeeFi now measures each link's noise during calibration and sets the threshold from it. The count fell to 0 of 100.
  This has a real cost, because weak detections are now rejected too:

  | Signal | Readings averaged | Located: old → new | RMSE: old → new |
  |---|---:|---:|---:|
  | Total power | 1 | 100% → 75.2% | 0.61 → 0.87 m |
  | Total power | 20 | 100% → 100% | 0.48 → 0.58 m |
  | First path | 1 | 99.9% → 85.7% | 0.54 → 0.86 m |
  | First path | 20 | 100% → 100% | 0.43 → 0.45 m |

  The old solver drew hotspots almost all the time, so part of its high score comes from guesses that happened to land near someone. SeeFi accepts the loss because a hotspot in an empty room is the worse error.
- **Averaging.** Live RTI used only the newest report from each link. It now averages the last second.
- **The ring.** A ring derived from noise alone covered 93% of simulated targets but only 5–18% of real people, because real error comes mostly from the simple radio model and not from noise. SeeFi therefore keeps its older, wider ring and adds the noise to it. That ring still misses when several people are present.

**Limits.** There are only six arrangements of people, so 200 frames of one scene are not 200 independent tests. The radios are ultra-wideband, not Wi-Fi. SeeFi was told how many people to look for when scoring, and it drew about one extra hotspot per image in most averaged scenes.

### Can SeeFi predict these results without measuring?

[`plan-layout`](planning-a-layout.md) predicts what a layout can see. Its model of a person comes from [measurements by others](https://arxiv.org/abs/1402.7019) at 2.4 GHz and was fixed before this comparison. It was given only the node positions, the true positions of the people and the noise measured in the empty room.

| Signal | Readings averaged | Located: predicted / measured | RMSE: predicted / measured |
|---|---:|---:|---:|
| First path only | 20 | 99.7% / 100% | 0.58 / 0.45 m |
| First path only | 1 | 82.5% / 85.7% | 0.72 / 0.86 m |
| Total power (RSS) | 20 | 99.8% / 100% | 0.58 / 0.58 m |
| Total power (RSS) | 1 | 85.5% / 75.2% | 0.73 / 0.87 m |

Averaged over all scenes, the prediction is close. **For a single scene it can be far off.** The largest gap: one person whom it expected to find in every single total-power reading was found in 10% of them. Two of the three single people were placed more precisely than predicted when readings were averaged (0.27 m against 0.51 m, and 0.10 m against 0.56 m). There are only six scenes, so this checks the planner and does not validate it.

## 2. Detecting motion with Wi-Fi CSI

**Data.** [ESP32-S3 presence recordings](https://github.com/AndrewDemsDS/esp32-wifi-csi-presence) by AndrewDemsDS (2026, MIT). One person, three rooms, labelled blocks of about a minute each: empty, still and moving, plus three empty-room takes with someone walking in the corridor.

**Method.** In each room the detectors were calibrated on the empty blocks of the first half of the sessions, frozen, and scored on the rest. Block edges were trimmed as the authors recommend.

**With SeeFi's own rules, the answer is "unavailable" for every window.** The recordings run at 20 frames per second and SeeFi requires 100, because slower sampling can alias brisk motion. The table shows what happens when that guard is lowered to 10 per second for this experiment.

| Detector | Moving person: blocks with an alarm | Moving: time in alarm | Empty room | Corridor traffic | Still person |
|---|---:|---:|---:|---:|---:|
| `b1-espectre-mvs` | 5 of 9 | 23.5% | 1 of 9 | 0 of 3 | 1 of 9 |
| `b2-rmt-eigen` | 0 of 9 | 0.0% | 0 of 9 | 2 of 3 | 1 of 9 |
| `b3-widetect-acf` | 4 of 9 | 5.6% | 0 of 9 | 2 of 3 | 1 of 9 |
| `b4-cusum-glrt` | 3 of 9 | 30.3% | 1 of 9 | 2 of 3 | 1 of 9 |

**What this means.** Thresholds that look perfect on synthetic data are too high for real rooms, and three of the four detectors react to someone in the corridor. The detectors have **not** been retuned on this data. Any improvement must be tested on recordings that were not used to design it.

A quiet result never means that a room is empty: in 8 of 9 blocks each detector raised no alarm while a person sat still.

**Limits.** Nine blocks per class, one person, and a frame rate below what the detectors were designed for. The recordings hold amplitudes rounded down to whole numbers.

## 3. A new motion detector on data it had never seen

The results above led to a fifth detector, `b5-lag-covariance` ([source](https://github.com/pueo-labs/SeeFi/blob/954a19c/crates/seefi-core/src/motion.rs)). The plan below was [published](https://github.com/pueo-labs/SeeFi/commit/954a19c) before the test data was opened.

**Detector, frozen before the test.** Divide each frame by its own strength, average into 50 ms steps, and look at 4 s windows every 0.5 s. The score is the covariance between readings 50 ms apart minus the covariance between readings 100 ms apart, summed over all subcarriers. The threshold is the median quiet score plus 8 robust standard deviations (1.4826 × the median absolute deviation). A window with readings in fewer than 60% of its steps is unavailable.

**Design data.** It was designed on the recordings of section 2, so its score there is not a test. With the same split it alarmed in 9 of 9 moving blocks and 2 of 9 empty ones. It was in alarm for 67.8% of all moving time, and unavailable for another 30.7% because some recordings lose too many frames.

**Test data.** [3DO](https://doi.org/10.5281/zenodo.10925351) by Strohmayer and Kampel (2024): one person walking, sitting or lying behind a wall, and an empty room, on three days at about 100 frames per second. Only its description and its authors' loading code had been read when the plan was written.

**Scoring rule**

1. Truth comes from the recording's name: `b` empty, `w` walking, `s` sitting, `l` lying.
2. Primary analysis: calibrate every detector on `b1` of a day, then score all other recordings of that day.
3. Secondary analysis: calibrate on `b1` of day one only, then score the same recordings on all three days.
4. The measure is the share of windows in alarm. Unavailable windows count as not in alarm and are also listed.
5. The four older detectors are scored with their own 100 Hz guard and with it lowered to 10 Hz.
6. **Goal: in the primary analysis, `b5-lag-covariance` is in alarm for at least 80% of walking time and at most 5% of empty time.**
7. After opening the data, only errors in reading the file format may be fixed. The detector and this rule stay as they are.

### Result: walking goal met, empty-room goal missed

| `b5-lag-covariance`, calibrated the same day | Goal | Result |
|---|---:|---:|
| Walking time in alarm | at least 80% | **93.5%** (every recording 82–97%) |
| Empty time in alarm | at most 5% | **7.5%** (recordings 0–16.4%) |

**The test as a whole failed**, because both goals had to be met. The detector finds walking through a wall well, but raises too many false alarms to be trusted alone.

Share of time in alarm in the primary analysis (6 empty, 14 walking, 15 sitting and 13 lying recordings):

| Detector | Guard | Walking | Empty | Sitting | Lying | Walking time unavailable |
|---|---|---:|---:|---:|---:|---:|
| `b5-lag-covariance` | own | 93.5% | 7.5% | 10.1% | 9.2% | 0.0% |
| `b1-espectre-mvs` | 100 Hz | 19.4% | 0.0% | 3.9% | 0.8% | 60.0% |
| `b2-rmt-eigen` | 100 Hz | 22.1% | 0.0% | 10.5% | 2.0% | 60.0% |
| `b3-widetect-acf` | 100 Hz | 35.7% | 0.0% | 9.6% | 1.6% | 60.0% |
| `b4-cusum-glrt` | 100 Hz | 17.7% | 0.0% | 1.8% | 0.7% | 60.0% |
| `b1-espectre-mvs` | 10 Hz | 46.2% | 0.0% | 8.6% | 1.8% | 8.2% |
| `b2-rmt-eigen` | 10 Hz | 51.0% | 0.0% | 22.3% | 4.5% | 8.2% |
| `b3-widetect-acf` | 10 Hz | 81.9% | 0.0% | 20.9% | 3.6% | 8.2% |
| `b4-cusum-glrt` | 10 Hz | 89.4% | 0.0% | 70.4% | 26.4% | 8.2% |

**What this means**

- **The older detectors are better than section 2 suggested, and SeeFi's own guard hides it.** The recordings run at a nominal 100 frames per second and often dip just below, so a floor of exactly 100 rejects more than half of the time. With the floor lowered, `b3-widetect-acf` would have met both goals here. It caught only 4 of 9 moving blocks in section 2.
- **No detector was best on both datasets.** `b5-lag-covariance` found walking most dependably on both, and has the most false alarms here.
- Calibrating once, on day one, gave `b5-lag-covariance` 92.8% walking and 5.9% empty over all three days.
- Sitting and lying recordings begin with some walking (3–13% of their frames), so part of their alarms are correct.

**Changes after opening the data.** Three errors in reading the files were fixed: the clock is written as a signed number, one frame holds a garbled sample, and one holds a garbled clock value. The last one had made 45% of sitting time unavailable. It did not affect the walking or empty figures. The detector and the scoring rule did not change.

**Limits.** One building, one person, one radio pair. The dataset is tagged CC BY 4.0, but its description allows only non-commercial research, so check with its authors before other use. It has now been seen, so it cannot test a future detector.

## 4. Fewer false alarms: a second sealed test

The false alarms in section 3 were weak, mostly 8 to 18 robust standard deviations above quiet, while walking typically scored 30 to 50. `b6-lag-two-level` uses the same score with two thresholds: an alarm starts above **20** deviations and lasts while the score stays above **8**.

**Design data.** Both thresholds were chosen after seeing the data of sections 2 and 3, so these figures are not a test: 91.3% of walking time and 0.0% of empty time on 3DO, and 9 of 9 moving blocks and 1 of 9 empty blocks on the ESP32-S3 recordings.

**Test data.** [Wallhack1.8k](https://doi.org/10.5281/zenodo.15147388) by Strohmayer and Kampel: one person walking, or walking and waving, in sight of the radios and behind a wall, with two antenna types. That makes four setups, each with one empty recording. Only its description had been read when the plan was written. The plan was [published](https://github.com/pueo-labs/SeeFi/commit/98529b9) before the data was opened.

**Scoring rule**

1. Each setup is calibrated on the first half of its empty recording `b1`.
2. The second half of `b1` counts as empty. All `w` and `ww` recordings count as walking.
3. The measure is the share of windows in alarm over all four setups. Unavailable windows count as not in alarm and are also listed.
4. `b5-lag-covariance` and the four older detectors are scored too, the older ones with their own 100 Hz guard and with it lowered to 10 Hz.
5. **Goal: `b6-lag-two-level` is in alarm for at least 80% of walking time and at most 5% of empty time.**
6. After opening the data, only errors in reading the file format may be fixed.

**Known weakness of this test.** It comes from the same authors as 3DO, and there are only four empty half-recordings.

### Result: no false alarms, but most walking missed

| `b6-lag-two-level` | Goal | Result |
|---|---:|---:|
| Walking time in alarm | at least 80% | **33.9%** |
| Empty time in alarm | at most 5% | **0.0%** |

**The test failed.** Averages hide how uneven the detector is:

| Setup | Walking time in alarm, per recording |
|---|---:|
| In sight, biquad antennas | 92–100% |
| In sight, printed antennas | 0–91%, six of ten recordings at 0% |
| Through walls, biquad antennas | 0–97%, seven of ten at 0% |
| Through walls, printed antennas | 0–22%, nine of ten at 0% |

No other detector reached 80% either:

| Detector | Guard | Walking | Empty |
|---|---|---:|---:|
| `b5-lag-covariance` | own | 44.5% | 3.3% |
| `b1-espectre-mvs` | 10 Hz | 32.4% | 0.0% |
| `b2-rmt-eigen` | 10 Hz | 12.4% | 0.0% |
| `b3-widetect-acf` | 10 Hz | 43.7% | 0.0% |
| `b4-cusum-glrt` | 10 Hz | 55.3% | 0.0% |

With their own 100 Hz guard, the older detectors reached at most 11.6%, because 76.6% of walking time was unavailable.

**Why it failed.** The movement is in the data. In most missed recordings, readings 50 ms apart vary together dozens of times more strongly than in the empty room. But where the walking changes the channel slowly, readings 100 ms apart are almost as similar, and the score subtracts one from the other. The detector filters out slow changes too aggressively. Section 3 did not show this, because walking there changed the channel quickly.

No file-reading code changed after the data was opened. Two garbled frames were skipped by the existing rule.

## 5. The detector SeeFi ships now, not yet tested on unseen data

`b7-motion-share` ([source](../crates/seefi-core/src/motion.rs)) fixes what section 4 exposed, and it needs **no calibration**. It compares readings 50 ms apart with the average of all spacings from 100 to 800 ms, so slow walking is no longer filtered out. It then divides by the total variation, which gives the share of the signal's variation that is motion. An alarm starts above 0.35 and lasts while the share stays above 0.2.

**It was designed with all three datasets in view. The figures below describe the design and are not a test.** The versions in sections 3 and 4 also looked good on their design data, and then failed.

| Dataset | Walking or moving time in alarm | Empty time in alarm |
|---|---:|---:|
| ESP32-S3 recordings, 20 frames per second | 67.1%, and 30.7% unavailable | 6.5%, and 29.1% unavailable |
| 3DO, through a wall | 99.6% | 7.5% |
| Wallhack1.8k, in sight | 99.7% | 4.9% |
| Wallhack1.8k, through walls | 75% | 2.3% |

Every one of the 9, 14 and 40 moving recordings raised an alarm.

**What to expect**

- **False alarms.** Empty rooms were in alarm for 2–8% of the time on average, and up to 16% in one recording. The alarms last several seconds and look like real movement, possibly from outside the room. Requiring stronger motion removed them only by also losing people behind walls.
- **It reports motion, not people.** Someone sitting was in alarm for 59% of the time on 3DO, someone lying for 18%. A fan or a neighbour counts too.
- **Weak coverage stays weak.** Some rooms behind walls gave 9–40% of walking time in alarm, others 100%. Placement decides.
- **Only 2.4 GHz has been tried.** Channels at 5 GHz change about twice as fast, and very fast changes look like noise to this detector.

**Next sealed test.** The [Wi-Fi 6 dataset](https://doi.org/10.5281/zenodo.21335109) of the University of Brescia and Monash University (2026) comes from a different group, building and radio. It is one 52 GB archive. The server sent about 0.3 MB/s when tried on 21 December 2026, which would take two days, so it has not been downloaded. Reading only the first part would break the rule below. The rule, fixed now: run `b7-motion-share` unchanged on every recording in the 5 ms and 10 ms folders; count recordings whose `config.json` says `present: false` as empty and `moving: true` as motion. The goal is at least 80% of motion time and at most 10% of empty time in alarm.

## 6. Measuring distance with Bluetooth Channel Sounding

New Bluetooth chips can measure the distance between two devices from the phase of radio tones. SeeFi now turns such tones into a distance and an uncertainty ([source](../crates/seefi-core/src/ranging.rs)). This section was written in two steps: the plan first, the result after.

**Data.** [Bluetooth Channel Sounding IQ Dataset](https://doi.org/10.5281/zenodo.17347695) from Ghent, Belgium (CC BY 4.0): 279 recordings between two Nordic nRF54L15 boards that stand still, in a warehouse-like hall with motion-capture positions and in an open field with a measuring wheel.

**Method, frozen before the test.** Multiply the two sides' tones on each channel, average per channel, and keep tones that both sides rate good or fair. A MUSIC spectrum (35-channel windows, 12 paths) shows the paths, and the first one above 30% of the highest peak is the distance. A fixed 0.70 m is subtracted for the boards. The standard deviation is 0.2 m combined with 0.4 times the spread of the reflections. With fewer than 40 usable channels there is no answer.

**Design data.** All of this was chosen on the 13 recordings of the `distance` folder, so its figures are not a test: median error 0.16 m in sight and 1.06 m obstructed. No other tone file had been opened when this plan was published. The surveyed positions had been read.

**Scoring rule**

1. The error of a recording is the difference between its median distance and the surveyed distance.
2. The test uses every folder except `distance` (design data) and `channel_map` (channels left out on purpose, reported separately).
3. **Goal for the median error over recordings: at most 0.5 m in sight, 0.5 m outdoors and 1.5 m obstructed.**
4. **Goal for the uncertainty: in each of the three groups, at least 90% of single measurements lie within twice their stated deviation of the truth.**
5. Measurements without an answer are listed and count for neither goal.
6. After opening the data, only errors in reading the file format may be fixed.

**Known weaknesses of this test.** Both indoor sets come from the same hall and boards, and most test recordings are only about 2 m long. Outdoors is the only new place.

### Result: distance goals met, uncertainty goal just missed when obstructed

The plan was [published](https://github.com/pueo-labs/SeeFi/commit/bcd4e83) before the data was opened. Nothing in the method or the file reading changed afterwards.

| Group | Recordings | Median error | Goal | Worst recording | Within 2 deviations (goal: 90%) |
|---|---:|---:|---:|---:|---:|
| In sight, indoors | 105 | **0.21 m** | 0.5 m | 4.7 m | **98.6%** |
| Outdoors, 1 to 72 m | 30 | **0.20 m** | 0.5 m | 1.1 m | **96.7%** |
| Obstructed | 97 | **0.63 m** | 1.5 m | 5.1 m | **89.8%, missed** |

**The test as a whole failed**, by 0.2 percentage points in one of six goals.

**What this means**

- **Taking the first path matters.** Behind an obstacle, the strongest path had a median error of 5.08 m, against 0.63 m for the first. In sight the gain is smaller (0.32 against 0.21 m).
- **Some distances are badly wrong, always for the same reason.** At 3 m in sight, one recording gave 7.8 ± 1.5 m: a reflection hid the direct path completely. The stated deviation is too small in such cases.
- **More measurements do not help when nothing moves.** The error repeats from one measurement to the next. Moving a device by a few centimeters might.
- **It needs most of the channels.** In the `channel_map` recordings, which use fewer channels on purpose, 65–69% of measurements gave no answer.
- The worst outdoor error comes from a file called `2_meter` that the dataset lists as 1.00 m. SeeFi found 2.10 m. It is counted as published.

**Finding a position.** The reflectors stood in a line, so distances to 6–9 of them give the initiator's position along the hall. SeeFi's position solver was off by 0.71 and 2.07 m in sight, and 1.72 and 2.68 m obstructed. Three of the four lay inside the stated 95% range. The fourth was pulled away by the 3 m recording above. This is too coarse to place sensors in a room without a survey.

**Limits.** One pair of boards, one hall, one field, nothing moving. The fixed 0.70 m belongs to these boards and must be measured again for others. This is a replay and qualifies no hardware. The dataset has now been seen, so it cannot test a future method.

## 7. Several people at once

The image solver of section 1 places one person well. With two or three it draws ghosts, and its rings held the true position less often than stated. SeeFi now has a second method that places people instead of pixels ([source](../crates/seefi-core/src/people.rs)). This section is written in two steps: the plan first, the result after.

**Data**

| Dataset | People | Use |
|---|---|---|
| UWB dataset of section 1 | 1 to 3, standing | Design |
| [University of Utah](https://github.com/mauriziobocca/MTT_dataSet), apartment, 33 radios (Bocca et al., IEEE Transactions on Mobile Computing, 2014) | 2, walking | Design |
| University of Utah, office, 32 radios, 6 × 11 m | 2, 3 and 4, walking | Test |
| [University of Antwerp](https://doi.org/10.5281/zenodo.3941249), office, 15 radios at 433 and 868 MHz (CC BY 4.0) | 1, standing at 15 places | Test |

Only the surveyed positions, file names and format descriptions of the test data have been read.

**Method, frozen before the test**

1. The reading of a link is how much weaker it is than in the empty room, averaged over channels and both directions. Gains count as zero.
2. A person costs a link `loss × exp(−extra path / width)`. The width is one of five values between 0.06 and 0.33 m, whichever fits the reading best.
3. People are added one at a time on a 0.1 m grid, at least 0.5 m apart. After each one, all losses are fitted together and everyone is placed again.
4. The number of people, up to five, is the one with the lowest Bayesian information criterion. Real links are taken to stray 2 dB from the model. Everyone must cost at least 1 dB and exceed the noise fivefold.
5. The ring combines 0.4 m with 1.5 times the spread of the positions that explain the reading almost as well. It is meant to hold the true position 90% of the time.

**Results on the design data (not a test).** These are single readings, and SeeFi was not told the number of people. In the apartment it counted right in 78% of readings, with a median error of 0.25 m and 95% of people in their ring. The image solver drew too many people in every reading there. On the UWB data the count was right in 77 to 99% of readings. The rings of three people held only 78 to 88% on those 16 links.

**Scoring rule**

1. Every reading is a single cycle, and SeeFi decides the number of people. Up to 200 readings per recording are used, evenly spread.
2. People found are paired with true ones so that the total distance is smallest. The ring share counts the pairs. Missed and extra people are reported.
3. The 95% interval of the ring share resamples whole groups: 20 parts of each walking recording, and the 15 places at Antwerp.
4. **Goal for the ring, separately for 1, 2 and 3 people: at least 85% of true positions inside, and 90% not above the interval.** The result for 4 people is reported.
5. **Goal for the empty office: at most 1 in 100 readings shows a person.** The first half of each empty recording teaches SeeFi the room, and the second half is tested.
6. **Goal for usefulness, separately for 1, 2 and 3 people: a median ring of at most 1.0 m.**
7. After opening the data, only errors in reading the file format may be fixed.

If any goal is missed, SeeFi keeps calling its rings uncalibrated.

**Known weaknesses of this test**

- Antwerp has no recording of the empty room. The normal level of each link is its median over the other 14 places of the same session. One person is therefore tested in a different way than two and three.
- The office was measured by the same group, with the same kind of radio, as the apartment used for design.
- Signal values that are not below 0 dBm are taken as "not received", and a person without a valid position as "not in the room". Neither occurs in the design data.

### Result: better than before, but the ring failed with one person

The plan was [published](https://github.com/pueo-labs/SeeFi/commit/5edd2a2) before the data was opened. One thing changed afterwards: Antwerp stores signal values without their minus sign, so the first run found no usable values. Only that reading error was fixed.

People enter the Utah office one after another, so its recordings also hold moments with nobody and with one person.

| Test | People | Readings | Ring holds the person (95% interval), goal 90% | Median ring, goal 1.0 m | Count right | Median error |
|---|---:|---:|---:|---:|---:|---:|
| Antwerp | 1 | 27,642 | **71.9% (66.9 to 77.2), missed** | 0.81 m | 69% | 0.55 m |
| Utah office | 1 | 90 | 94.5% (87.8 to 100) | 0.50 m | 61% | 0.21 m |
| Utah office | 2 | 178 | **94.7% (92.0 to 97.1)** | **0.77 m** | 12% | 0.27 m |
| Utah office | 3 | 137 | **92.9% (89.6 to 96.0)** | **0.83 m** | 0% | 0.35 m |
| Utah office | 4 | 93 | 92.5% (87.4 to 97.0) | 0.96 m | 0% | 0.40 m |

- **The test as a whole failed.** The ring goal was missed for one person, so SeeFi keeps calling its rings uncalibrated.
- **The empty office passed:** 0 of 150 readings showed a person, and neither did 102 readings before the first person entered.
- **It misses people.** With two or more people in the office it almost always reported too few. The ring shares above count only the people it found, and those are the easier ones. When told the number, 91% of two people and 84% of three were within 1 m, and the rings held 91% and 86%.
- **It is better than the image solver.** Given the same readings, that solver's rings held 48% at Antwerp and 39 to 61% in the office, and in the office it was off by 1.2 to 2.3 m (root mean square), against 0.45 to 1.7 m.
- **Lower frequencies are harder.** At Antwerp the ring held 68% at 433 MHz and 75% at 868 MHz. A wave of 0.7 m bends around a person.

This is a replay and qualifies no hardware. The data has now been seen, so it cannot test a future method.

### Afterwards: a better count, not yet tested

The office showed why people were missed. Its links stray only about 0.7 dB from the model, not 2 dB, so SeeFi asked too much proof for each person. It now judges the count by the error that is left over. This was tuned on all the data above, so these figures are **not a test**:

| Count right, single readings | Sealed test | After the change |
|---|---:|---:|
| Utah office, 1 / 2 / 3 people | 61% / 12% / 0% | 89% / 70% / 28% |
| Utah apartment, 2 people | 78% | 83% |
| Antwerp, 1 person | 69% | 67% |

Empty rooms stayed as empty as before: 0 of 225 Utah readings and 1 of 100 UWB readings showed a person. Four people are still almost never counted right.

The ring for one person at Antwerp now holds 73%, still far from 90%. The next test needs a dataset with an empty-room recording and one to three people that has not been seen.

**Ring error model update (`#8`, not yet tested on unseen data).** Inspecting why the ring missed one person in a sparse 15-node room while holding two and three people in a dense 32-node office pointed to four structural causes in `people.rs`:
1. **Quiet-link residual dilution:** dividing the room-wide residual `fit.cost` by all links diluted local path-loss mismatch when one person crossed only a small subset of links. `people.rs` now computes each person's active-link weighted local residual variance (with a bounded Kish effective-link leverage factor) and takes the maximum with the global residual variance.
2. **Single-width conditioning:** evaluating the posterior only at the single winning Fresnel width ignored position shifts across other plausible widths (`WIDTHS_M`), especially at longer wavelengths. `people.rs` now combines weighted cross-width position spread in quadrature.
3. **Close-proximity coupling:** holding other people fixed ignored joint position covariance when people share links. `people.rs` now scales each person's posterior temperature by its Gram-matrix variance inflation factor `(G^-1)_ii * G_ii` (clamped to `[1, 4]`).
4. **Empirical 90% posterior radius:** `people.rs` now takes the weighted 90th-percentile posterior radius directly rather than assuming an isotropic Gaussian `1.5 * RMS`, and exposes `RingErrorBudget` diagnostics (`find_with_diagnostics`) plus pre-registered sealed-test gate checks (`PeopleReport::evaluate_ring_gates`).

These changes are verified on synthetic sparse sub-GHz, close-pair, and empty-room stress suites only. **The rings remain labelled uncalibrated** until an unseen multi-person dataset with an empty-room recording passes all gates separately for one, two and three people.

**Single-reading detection update (`#8`, synthetic stress-verified only).** Previously, `RtiSolver::reconstruct_with_noise` and `RtiSolver::noise_operator` applied a single room-wide flat threshold `max(MIN_ALERT, 5.0 * max_j null_std[j])`, so one noisy link or exposed edge pixel raised the threshold across quieter interior pixels and cost single-reading detections. `rti.rs` now uses per-pixel Constant False Alarm Rate (CFAR) thresholding (`max(MIN_ALERT, z_rf * null_std[j])`) where `z_rf` is solved from the Adler-Taylor 2D expected Euler characteristic (`L1`, `L2` Lipschitz-Killing curvatures of the interior noise-response manifold) at `TARGET_NULL_FWER = 0.0001` (clamped to `[3.5, 5.0]`), ranks qualifying peaks by excess ratio `field[j] / threshold[j]` while preserving unbiased MAP peak coordinates, and applies iterative compact torso-scale Fresnel CLEAN (`r <= 0.30 m` via `W`) to remove secondary Tikhonov link-streak sidelobes while unmasking distinct people. On the synthetic single-reading comparison suite (`seefi rti-verify`), recall improved on both heterogeneous-noise fixtures (`82.0% -> 89.2%` on 16-link UWB-style 1- to 3-person scenes and `90.8% -> 96.7%` on 12-node through-wall scenes) while producing `0/300` empty-room false hotspots across all four 300-image stress regimes (ideal Gaussian, 4x heterogeneous noise, whole-dB quantized with `N=100` calibration, and heavy-tailed Student-t `df=12` with `N=100` finite calibration). Re-running `seefi field-rti` on the UWB recordings and testing on an unseen multi-person dataset with an empty-room recording remain required before changing any real-world claim above.

**In the app.** Live radio tomography (`seefi live-rti`, `seefi-ui --live-rti`) now places its markers with this method. People who cost a link less than about 3 dB can go unseen in a small mesh. In the recordings with few links, people typically cost 5 dB or more.

## Reproduce

The datasets are not copied into this repository. Fetch the exact versions used here, then run:

```sh
git clone https://github.com/hyojun01/UWB-RTI-Experimental-Dataset
git -C UWB-RTI-Experimental-Dataset checkout 2f06d14559bba98efd839a905786aaf1083ad246
seefi field-rti UWB-RTI-Experimental-Dataset --metric rss --average 20
seefi field-rti UWB-RTI-Experimental-Dataset --metric first-path --average 20

git clone https://github.com/AndrewDemsDS/esp32-wifi-csi-presence
git -C esp32-wifi-csi-presence checkout 6e861818bdbf032a8ac4552259d6173aadca2989
seefi field-csi esp32-wifi-csi-presence

# 435 MB, MD5 98f28239be0ab228a41429f78cfa6178; unpacks to 2.5 GB
curl -L -o 3DO.zip https://zenodo.org/api/records/10925351/files/3DO.zip/content
unzip 3DO.zip
seefi field-csi 3DO

# 135 MB, MD5 57a0b9baa3532e1172b25d756536071a
curl -L -o wallhack1.8k.zip https://zenodo.org/api/records/15147388/files/wallhack1.8k.zip/content
unzip wallhack1.8k.zip
seefi field-csi wallhack1.8k

# 30 MB, MD5 6ba704003d1296459a7ddb12cf74ccfc; the two lists go next to the unpacked folders
mkdir bluetooth && cd bluetooth
for f in data.zip mapping.csv outdoor_mapping.csv; do
  curl -L -o $f https://zenodo.org/api/records/17347695/files/$f/content
done
unzip data.zip && cd ..
seefi field-ranging bluetooth --files

seefi field-people UWB-RTI-Experimental-Dataset --readings 200
seefi field-people UWB-RTI-Experimental-Dataset --readings 200 --metric first-path

git clone https://github.com/mauriziobocca/MTT_dataSet
git -C MTT_dataSet checkout a12ccf6fcc4b64deaefe6a241292b6076a5ab682
seefi field-people MTT_dataSet/apartment --readings 435
seefi field-people MTT_dataSet/office_space --readings 200

# 11 MB, MD5 of db_exports.zip 9c62d6f2f6b17ab639ed1f9e9c31fc0f
mkdir antwerp && cd antwerp
for f in db_exports.zip coordinates.zip; do
  curl -L -o $f https://zenodo.org/api/records/3941249/files/$f/content
  unzip $f
done
cd .. && seefi field-people antwerp --readings 200
```

Sections 3 and 4 used earlier versions of the detector. To repeat them exactly, build commits `6d623c3` and `cdff492`. The current version prints the figures of section 5.

`field-rti` also prints the results of the old fixed threshold and the planner's prediction for comparison.

## Dataset readiness

Every parser below is pure Rust (zero external crates), enforces byte/element caps, and drops MAC addresses, SSIDs, and `device_id` fields at the ingest boundary. Unseen holdout datasets remain untouched until their pre-registered scoring step.

| Format | Parser module | Used by | Status |
|---|---|---|---|
| 3DO / Wallhack `.mat` (MAT v5) | `mat_file.rs`, `field_csi.rs` | `seefi field-csi` | Tested on 3DO & Wallhack |
| Nexmon CSI `.pcap` (i16 & BCM43684 float) | `nexmon_pcap.rs`, `heldout_motion.rs` | `seefi verify-nexmon-pcap` | Synthetic-verified (`#7`); MAC-scrubbed, awaiting 51.77 GB Brescia archive |
| ESP32 `CSI_DATA` CSV | `csi_frame.rs`, `live_csi.rs` | `seefi watch-motion`, `seefi live-csi`, `seefi home-test` | Tested & ready |
| ESPectre HTTP V8 stream | `espectre.rs` | `seefi watch-motion --espectre`, `seefi live-csi --espectre` | Loopback verified |
| NumPy `.npz` / `.npy` (stored & deflate, CRC-32) | `npz_csi.rs` | `seefi watch-motion`, `seefi home-test score` | Reader ready (`#23`); pending ESPectre data terms |
| RTI mesh CSV / NDJSON | `rti_ingest.rs` | `seefi room-replay`, `seefi-ui --live-rti`, browser viewer | Tested on UWB/Utah/Antwerp & synthetic |
| SigMF, HackRF Sweep CSV, RTL-Power CSV | `sigmf.rs`, `hackrf_sweep.rs`, `rtl_power.rs` | `seefi`, `seefi-ui`, browser viewer | Parity verified (`a24a9399b71f2513`) |

The NPZ reader requires one timestamp per frame when a clock is present.
Integer microsecond and millisecond clocks retain single-tick differences above
2^53. A conversion that exceeds the integer microsecond or elapsed nanosecond
range stops the import. These checks use synthetic arrays only.

### Queued sealed tests (`#23`)

No unseen file listed below has been opened or scored. The Brescia rule stays in force. The frozen pre-opening queue manifest is committed in [sealed-motion-queue.json](sealed-motion-queue.json) and checked offline with `seefi verify-sealed-queue docs/sealed-motion-queue.json` (add `--rehearsal` to exercise the 8-gate synthetic batch rehearsal and split-leakage negative controls). Once a dataset's blocking gate clears, score a SHA-256-pinned `seefi.sealed-batch-manifest.v1` batch offline with `seefi score-sealed-queue <PLAN_JSON> --manifest <BATCH_JSON> --data-dir <DIR> [--json] [--out <RECEIPT>]`, which verifies every archive SHA-256 and design-recording denylist before decoding, computes 95% Wilson / exact one-sided Clopper-Pearson intervals in non-overlapping 4-second units plus conservative paired motion-minus-empty intervals, and reports `INSUFFICIENT_EVIDENCE` whenever available coverage or class counts are too small.

| Dataset | Source / Size | Reader status | Blocking gate |
|---|---|---|---|
| Brescia / Monash Wi-Fi 6 | Zenodo `21335109` (`51.77 GB`) | `.pcap` reader exists (`nexmon_pcap.rs`, synthetic-verified); MAT 7.3 (HDF5) still unsupported | Multi-day archive transfer & live archive check |
| ESPectre corpus | `francescopace/espectre` (`181 MB`, `120 .npz`) | reader exists (`npz_csi.rs`, CRC-32 + `i1`/`i2`/`f32`) | Author confirmation on data terms |
| Ghostline | Zenodo `23337813` (`258 MB`, CC BY 4.0) | format unknown (`raw.bin` payload) | Author reply on payload layout |
| Intel Wi-Fi CSI | Zenodo `20122379` (`165 MB`, CC BY 4.0) | format unknown (CSV columns / rate) | Column layout & sampling-rate check |

See also: [CSI offline verification](csi-offline-verification.md) · [Hardware guide](hardware-mesh-guide.md) · [Roadmap](roadmap.md)
