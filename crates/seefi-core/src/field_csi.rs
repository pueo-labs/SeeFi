//! Test of the four frozen CSI motion detectors on recordings published by others.
//!
//! Reads the ESP32-S3 presence recordings of AndrewDemsDS (2026, MIT license,
//! <https://github.com/AndrewDemsDS/esp32-wifi-csi-presence>): three rooms, one person, labelled
//! blocks of an empty room, a still person and a moving person, plus empty-room takes with
//! someone walking in the corridor outside.
//!
//! Detectors are calibrated on the empty blocks of the first half of a room's sessions and then
//! scored on the later ones without retuning. The frames arrive at 20 Hz. SeeFi's own 100 Hz
//! requirement therefore makes every window unavailable, so the report also shows what happens
//! when that guard is lowered. Such results describe this dataset and qualify nothing.

use std::fmt::Write as _;

use crate::csi::MotionVerdict;
use crate::csi_detectors::{BaselineKind, calibrate_and_freeze, score_session};
use crate::csi_frame::{CsiFrame, CsiSession, CsiSessionLabel};
use crate::error::CoreError;
use crate::provenance::SourceKind;
use crate::units::{MonotonicNs, TimestampPair, TimestampProvenance};

/// The dataset's authors drop this much after and before each label change.
const TRIM_MS: (u64, u64) = (8_000, 3_000);

/// Ground truth of one block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Truth {
    /// Nobody in the room.
    Empty,
    /// One person sitting or standing still.
    Still,
    /// One person walking.
    Moving,
    /// Nobody in the room, someone walking in the corridor.
    Corridor,
}

impl Truth {
    const ALL: [Self; 4] = [Self::Empty, Self::Corridor, Self::Still, Self::Moving];

    const fn name(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::Still => "still person",
            Self::Moving => "moving person",
            Self::Corridor => "corridor traffic",
        }
    }
}

/// A run of frames with one label.
#[derive(Debug, Clone)]
pub struct Block {
    /// What was really happening.
    pub truth: Truth,
    session: CsiSession,
}

/// Parse `t_ms,rssi,label,a0,...,a63` rows into labelled blocks, with the block edges trimmed.
pub fn parse_blocks(name: &str, text: &str, corridor: bool) -> Result<Vec<Block>, CoreError> {
    let mut runs: Vec<(u32, Vec<(u64, CsiFrame)>)> = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') || line.starts_with("t_ms") {
            continue;
        }
        let cols = line
            .split(',')
            .map(|v| v.trim().parse::<i64>().ok())
            .collect::<Option<Vec<_>>>()
            .filter(|c| c.len() == 67 && c[0] >= 0 && (0..=2).contains(&c[2]))
            .ok_or_else(|| CoreError::Format(format!("{name}: expected 67 integer columns")))?;
        let t_ms = cols[0] as u64;
        let frame = CsiFrame::try_new(
            TimestampPair {
                monotonic: MonotonicNs::from_ms(t_ms),
                wall_utc: None,
                provenance: TimestampProvenance::DeviceClock,
            },
            // Only magnitudes were published; the detectors use nothing else.
            cols[3..].iter().map(|&a| (a as f32, 0.0)).collect(),
            None,
            None,
            0,
            20,
            None,
        )?;
        let label = cols[2] as u32;
        match runs.last_mut().filter(|(l, _)| *l == label) {
            Some((_, frames)) => frames.push((t_ms, frame)),
            None => runs.push((label, vec![(t_ms, frame)])),
        }
    }
    let mut blocks = Vec::new();
    for (i, (label, frames)) in runs.into_iter().enumerate() {
        let (Some(first), Some(last)) = (frames.first(), frames.last()) else {
            continue;
        };
        let (from, to) = (first.0 + TRIM_MS.0, last.0.saturating_sub(TRIM_MS.1));
        let truth = match label {
            0 if corridor => Truth::Corridor,
            0 => Truth::Empty,
            1 => Truth::Still,
            _ => Truth::Moving,
        };
        let frames: Vec<CsiFrame> = frames
            .into_iter()
            .filter(|(t, _)| (from..=to).contains(t))
            .map(|(_, f)| f)
            .collect();
        if !frames.is_empty() {
            blocks.push(Block {
                truth,
                session: CsiSession {
                    session_id: format!("{name}#{i}"),
                    day_index: 0,
                    source: SourceKind::Replay,
                    label: if truth == Truth::Moving {
                        CsiSessionLabel::FixtureMotionRadial
                    } else {
                        CsiSessionLabel::QuietEmpty
                    },
                    motion_onset_ms: None,
                    frames,
                },
            });
        }
    }
    Ok(blocks)
}

/// How one detector behaved during one kind of block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Tally {
    /// Blocks scored.
    pub blocks: usize,
    /// Blocks with at least one alarm.
    pub alarmed_blocks: usize,
    /// Windows scored.
    pub windows: usize,
    /// Windows in alarm.
    pub alarms: usize,
    /// Windows where the detector abstained.
    pub unavailable: usize,
}

/// One detector's behavior, in the order of [`BaselineKind::ALL`].
pub type Tallies = [[Tally; 4]; 4];

/// Calibrate on the empty blocks of `calibration` and score every block of `holdout`.
///
/// `guard` replaces the packet-rate floor (Hz) and gap limit (ms); `None` keeps SeeFi's own.
pub fn score_room(
    calibration: &[Block],
    holdout: &[Block],
    guard: Option<(f64, f64)>,
    tallies: &mut Tallies,
) -> Result<(), CoreError> {
    let quiet: Vec<&CsiSession> = calibration
        .iter()
        .filter(|b| b.truth == Truth::Empty)
        .map(|b| &b.session)
        .collect();
    for (kind, rows) in BaselineKind::ALL.into_iter().zip(tallies) {
        let mut frozen = calibrate_and_freeze(kind, &quiet)?;
        if let Some((rate_hz, gap_ms)) = guard {
            frozen.min_packet_rate_hz = rate_hz;
            frozen.max_gap_ms = gap_ms;
        }
        for (truth, tally) in Truth::ALL.into_iter().zip(rows) {
            for block in holdout.iter().filter(|b| b.truth == truth) {
                let verdicts = score_session(&frozen, &block.session);
                let alarms = verdicts
                    .iter()
                    .filter(|v| matches!(v.verdict, MotionVerdict::ChangeDetected { .. }))
                    .count();
                tally.blocks += 1;
                tally.alarmed_blocks += usize::from(alarms > 0);
                tally.windows += verdicts.len();
                tally.alarms += alarms;
                tally.unavailable += verdicts
                    .iter()
                    .filter(|v| v.verdict.is_unavailable())
                    .count();
            }
        }
    }
    Ok(())
}

/// Format the tallies as text.
#[must_use]
pub fn format_tallies(tallies: &Tallies) -> String {
    let mut s = String::from(
        "  DETECTOR          TRUTH             BLOCKS WITH ALARM   TIME IN ALARM   UNAVAILABLE\n",
    );
    for (kind, rows) in BaselineKind::ALL.iter().zip(tallies) {
        for (truth, t) in Truth::ALL.iter().zip(rows).filter(|(_, t)| t.blocks > 0) {
            let share = |n: usize| 100.0 * n as f64 / t.windows.max(1) as f64;
            let _ = writeln!(
                s,
                "  {:<16}  {:<16}  {:>8}/{:<8}  {:>12.1}%  {:>11.1}%",
                kind.id(),
                truth.name(),
                t.alarmed_blocks,
                t.blocks,
                share(t.alarms),
                share(t.unavailable)
            );
        }
    }
    s
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    /// One minute per label at 20 Hz. Motion ripples the amplitudes; stillness only dithers.
    fn recording(labels: &[u32]) -> String {
        let mut s = String::from("t_ms,rssi,label,a0\n# board message\n");
        for (b, label) in labels.iter().enumerate() {
            for i in 0..1_200usize {
                let _ = write!(s, "{},-60,{label}", (b * 1_200 + i) * 50);
                for k in 0..64usize {
                    let ripple = if *label == 2 {
                        12.0 * (i as f64 * 0.7 + k as f64 * 0.3).sin()
                    } else {
                        ((i * 7 + k * 3) % 5 == 0) as u8 as f64
                    };
                    let _ = write!(s, ",{}", (25.0 + ripple).round() as i64);
                }
                s.push('\n');
            }
        }
        s
    }

    #[test]
    fn blocks_are_split_and_trimmed_and_bad_rows_are_refused() {
        let blocks = parse_blocks("s", &recording(&[0, 2]), false).unwrap();
        assert_eq!(
            blocks.iter().map(|b| b.truth).collect::<Vec<_>>(),
            [Truth::Empty, Truth::Moving]
        );
        // 59.95 s of frames minus 8 s and 3 s.
        assert_eq!(blocks[0].session.frames.len(), 980);
        let corridor = parse_blocks("e", &recording(&[0]), true).unwrap();
        assert_eq!(corridor[0].truth, Truth::Corridor);
        assert!(parse_blocks("x", "1,-60,0,5\n", false).is_err());
    }

    #[test]
    fn low_rate_recordings_stay_unavailable_unless_the_guard_is_lowered() {
        let cal = parse_blocks("cal", &recording(&[0]), false).unwrap();
        let test = parse_blocks("test", &recording(&[0, 2]), false).unwrap();
        let mut guarded = Tallies::default();
        score_room(&cal, &test, None, &mut guarded).unwrap();
        let b1 = guarded[0];
        assert!(
            b1.iter()
                .all(|t| t.unavailable == t.windows && t.alarms == 0)
        );
        let mut lowered = Tallies::default();
        score_room(&cal, &test, Some((10.0, 500.0)), &mut lowered).unwrap();
        assert_eq!(lowered[0][0].alarmed_blocks, 0);
        assert_eq!((lowered[0][3].alarmed_blocks, lowered[0][3].blocks), (1, 1));
        assert!(format_tallies(&lowered).contains("moving person"));
    }
}
