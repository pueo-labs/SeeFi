//! Record, freeze, and score real CSI sessions (Issue #1, Gate G5).
//!
//! The runbook's protocol only means something if the holdout cannot influence the detector, so
//! the three steps are separate files with separate digests:
//!
//! 1. A **session file** (`.seefi-csi`) holds subcarrier amplitudes, gain telemetry and device
//!    time. It holds no MAC address, no phase and no packet payload.
//! 2. A **freeze file** (`.seefi-freeze`) holds the four Day-1 detectors and the digests of the
//!    sessions they were calibrated on.
//! 3. A **qualification report** scores later sessions against the freeze file and lists each
//!    runbook gate. Synthetic and replayed sessions can only ever produce a rehearsal.

use std::fmt::Write as _;
use std::io::Write;

use crate::csi_detectors::{BaselineKind, FrozenBaseline, calibrate_and_freeze};
use crate::csi_eval::{BaselineAccumulator, BaselineEvalReport};
use crate::csi_frame::{CsiFrame, CsiSession, CsiSessionLabel};
use crate::error::CoreError;
use crate::motion::{
    DETECTOR_ID as MOTION_SHARE_ID, TRIGGER as MOTION_SHARE_TRIGGER, detect_motion,
};
use crate::provenance::SourceKind;
use crate::sha256::{Sha256, bytes_to_hex, sha256_hex};
use crate::units::{MonotonicNs, TimestampPair, TimestampProvenance};

const SESSION_MAGIC: &[u8; 8] = b"SEEFICS1";
const FREEZE_MAGIC: &str = "seefi-csi-freeze-v1";
/// Largest share of still time a detector may spend in alarm.
pub const MAX_H0_ALARM_FRACTION: f64 = 0.01;
const DIGEST_LEN: usize = 32;
const END_MARK: u64 = u64::MAX;
const NO_GAIN: i16 = i16::MIN;

/// Minimum separation between the last Day-1 capture and the first holdout capture. Two captures
/// either side of midnight are not two days, so elapsed time is used instead of the calendar date.
pub const MIN_HOLDOUT_SEPARATION_S: u64 = 12 * 3_600;
/// Minimum qualified `H0` exposure in hours (runbook step 3).
pub const MIN_H0_HOURS: f64 = 3.0;
/// Maximum two-sided Garwood 95% upper bound on false alarms per hour (runbook step 3).
pub const MAX_FAR_UPPER_PER_HOUR: f64 = 1.23;

const LABELS: [(&str, CsiSessionLabel); 9] = [
    ("quiet-empty", CsiSessionLabel::QuietEmpty),
    ("quiet-static", CsiSessionLabel::QuietStaticObject),
    ("radial", CsiSessionLabel::FixtureMotionRadial),
    (
        "blindspot",
        CsiSessionLabel::FixtureMotionTangentialBlindSpot,
    ),
    ("fan", CsiSessionLabel::NegativeControlFan),
    ("agc-jump", CsiSessionLabel::NegativeControlAgcJump),
    ("packet-drop", CsiSessionLabel::NegativeControlPacketDrop),
    ("layout-shift", CsiSessionLabel::NegativeControlLayoutShift),
    (
        "spillover",
        CsiSessionLabel::NegativeControlOutOfZoneSpillover,
    ),
];

/// Parse a command-line session label such as `quiet-empty` or `radial`.
pub fn parse_session_label(text: &str) -> Result<CsiSessionLabel, CoreError> {
    LABELS
        .iter()
        .find(|(name, _)| *name == text)
        .map(|&(_, label)| label)
        .ok_or_else(|| {
            let names: Vec<&str> = LABELS.iter().map(|(n, _)| *n).collect();
            format_err(format!(
                "unknown session label '{text}' (expected one of: {})",
                names.join(", ")
            ))
        })
}

fn format_err(msg: impl Into<String>) -> CoreError {
    CoreError::Format(msg.into())
}

fn io_err(e: std::io::Error) -> CoreError {
    CoreError::Io(e.to_string())
}

/// Facts about a session that are fixed when recording starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsiSessionHeader {
    /// Unique session identifier.
    pub session_id: String,
    /// Where the frames came from.
    pub source: SourceKind,
    /// Experimental regime being recorded.
    pub label: CsiSessionLabel,
    /// Host wall-clock time at the start of capture, in Unix seconds. `None` when unknown.
    pub captured_unix_s: Option<u64>,
}

/// Streams a session to disk one frame at a time.
pub struct CsiSessionWriter<W: Write> {
    out: W,
    digest: Sha256,
    subcarriers: Option<usize>,
    frames: u64,
}

impl<W: Write> CsiSessionWriter<W> {
    /// Write the header and return a writer ready for frames.
    pub fn new(out: W, header: &CsiSessionHeader) -> Result<Self, CoreError> {
        let id = header.session_id.as_bytes();
        let id_len = u16::try_from(id.len())
            .ok()
            .filter(|&n| n > 0)
            .ok_or_else(|| format_err("session id must be 1..=65535 bytes"))?;
        let label = LABELS
            .iter()
            .position(|(_, l)| *l == header.label)
            .unwrap_or(0) as u8;
        let source = match header.source {
            SourceKind::Synthetic => 0u8,
            SourceKind::Replay => 1,
            SourceKind::Live => 2,
        };
        let mut w = Self {
            out,
            digest: Sha256::new(),
            subcarriers: None,
            frames: 0,
        };
        let mut buf = SESSION_MAGIC.to_vec();
        buf.extend_from_slice(&[source, label]);
        buf.extend_from_slice(&header.captured_unix_s.unwrap_or(0).to_le_bytes());
        buf.extend_from_slice(&id_len.to_le_bytes());
        buf.extend_from_slice(id);
        w.put(&buf)?;
        Ok(w)
    }

    fn put(&mut self, bytes: &[u8]) -> Result<(), CoreError> {
        self.digest.update(bytes);
        self.out.write_all(bytes).map_err(io_err)
    }

    /// Append one frame. Every frame must have the same subcarrier count.
    pub fn push(&mut self, frame: &CsiFrame) -> Result<(), CoreError> {
        let count = frame.subcarriers().len();
        let mut buf = Vec::with_capacity(16 + 4 * count);
        match self.subcarriers {
            None => {
                let k = u16::try_from(count).map_err(|_| format_err("too many subcarriers"))?;
                buf.extend_from_slice(&k.to_le_bytes());
                buf.extend_from_slice(&frame.channel.to_le_bytes());
                buf.extend_from_slice(&frame.bandwidth_mhz.to_le_bytes());
                self.subcarriers = Some(count);
            }
            Some(k) if k != count => {
                return Err(format_err(format!(
                    "frame has {count} subcarriers, not {k}"
                )));
            }
            Some(_) => {}
        }
        buf.extend_from_slice(&frame.timestamp.monotonic.as_ns().to_le_bytes());
        for gain in [frame.agc_gain_db, frame.fft_gain_db] {
            buf.extend_from_slice(&gain.map_or(NO_GAIN, i16::from).to_le_bytes());
        }
        for amp in frame.amplitudes() {
            buf.extend_from_slice(&(amp as f32).to_le_bytes());
        }
        self.frames += 1;
        self.put(&buf)
    }

    /// Write the frame count and SHA-256 trailer. Returns the digest in hex.
    pub fn finish(mut self) -> Result<String, CoreError> {
        if self.frames == 0 {
            return Err(format_err("no CSI frames were recorded"));
        }
        let mut tail = END_MARK.to_le_bytes().to_vec();
        tail.extend_from_slice(&self.frames.to_le_bytes());
        self.put(&tail)?;
        let digest = self.digest.finalize();
        self.out.write_all(&digest).map_err(io_err)?;
        self.out.flush().map_err(io_err)?;
        Ok(bytes_to_hex(&digest))
    }
}

/// A verified session file.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordedCsiSession {
    /// Capture start in Unix seconds, if the recorder knew it.
    pub captured_unix_s: Option<u64>,
    /// SHA-256 of the file contents.
    pub sha256: String,
    /// The session. `day_index` and `motion_onset_ms` are set by the caller.
    pub session: CsiSession,
}

struct Cursor<'a> {
    bytes: &'a [u8],
}

impl Cursor<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], CoreError> {
        let (head, rest) = self
            .bytes
            .split_first_chunk::<N>()
            .ok_or_else(|| format_err("CSI session file is truncated"))?;
        self.bytes = rest;
        Ok(*head)
    }

    fn u16(&mut self) -> Result<u16, CoreError> {
        self.take().map(u16::from_le_bytes)
    }

    fn u64(&mut self) -> Result<u64, CoreError> {
        self.take().map(u64::from_le_bytes)
    }

    fn gain(&mut self) -> Result<Option<i8>, CoreError> {
        Ok(i8::try_from(self.take().map(i16::from_le_bytes)?).ok())
    }
}

/// Read a session file, checking its digest before trusting any field.
pub fn read_csi_session(bytes: &[u8]) -> Result<RecordedCsiSession, CoreError> {
    let split = bytes
        .len()
        .checked_sub(DIGEST_LEN)
        .ok_or_else(|| format_err("CSI session file is truncated"))?;
    let (body, trailer) = bytes.split_at(split);
    if !body.starts_with(SESSION_MAGIC) {
        return Err(format_err("not a SeeFi CSI session file"));
    }
    let actual = sha256_hex(body);
    let expected = bytes_to_hex(trailer);
    if actual != expected {
        return Err(CoreError::IntegrityMismatch { expected, actual });
    }

    let mut cur = Cursor {
        bytes: &body[SESSION_MAGIC.len()..],
    };
    let [source, label] = cur.take::<2>()?;
    let source = match source {
        0 => SourceKind::Synthetic,
        1 => SourceKind::Replay,
        2 => SourceKind::Live,
        other => return Err(format_err(format!("unknown source kind {other}"))),
    };
    let label = LABELS
        .get(usize::from(label))
        .map(|&(_, l)| l)
        .ok_or_else(|| format_err("unknown session label"))?;
    let captured = cur.u64()?;
    let id_len = usize::from(cur.u16()?);
    if cur.bytes.len() < id_len {
        return Err(format_err("CSI session file is truncated"));
    }
    let (id, rest) = cur.bytes.split_at(id_len);
    cur.bytes = rest;
    let session_id =
        String::from_utf8(id.to_vec()).map_err(|_| format_err("session id is not valid UTF-8"))?;
    let subcarriers = usize::from(cur.u16()?);
    let channel = cur.u16()?;
    let bandwidth_mhz = cur.u16()?;

    let provenance = match source {
        SourceKind::Synthetic => TimestampProvenance::SyntheticDeterministic,
        SourceKind::Replay | SourceKind::Live => TimestampProvenance::DeviceClock,
    };
    let mut frames = Vec::with_capacity(cur.bytes.len() / (12 + 4 * subcarriers));
    loop {
        let ts = cur.u64()?;
        if ts == END_MARK {
            break;
        }
        let agc = cur.gain()?;
        let fft = cur.gain()?;
        let mut amps = Vec::with_capacity(subcarriers);
        for _ in 0..subcarriers {
            amps.push((cur.take().map(f32::from_le_bytes)?, 0.0));
        }
        frames.push(CsiFrame::try_new(
            TimestampPair {
                monotonic: MonotonicNs::new(ts),
                wall_utc: None,
                provenance,
            },
            amps,
            agc,
            fft,
            channel,
            bandwidth_mhz,
            None,
        )?);
    }
    if cur.u64()? != frames.len() as u64 || !cur.bytes.is_empty() {
        return Err(format_err("CSI session frame count does not match"));
    }
    Ok(RecordedCsiSession {
        captured_unix_s: (captured > 0).then_some(captured),
        sha256: expected,
        session: CsiSession {
            session_id,
            day_index: 0,
            source,
            label,
            motion_onset_ms: None,
            frames,
        },
    })
}

/// Choice of primary detector named before the holdout is scored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrimaryDetector {
    /// One of the four Day-1 calibrated baselines (`b1`–`b4`).
    Baseline(BaselineKind),
    /// The calibration-free motion-share detector shipped by `seefi watch-motion`.
    MotionShare,
}

impl PrimaryDetector {
    /// Human-readable comma-separated list of all valid `--primary` identifiers.
    pub const ALL_IDS_HELP: &str =
        "b7-motion-share, b1-espectre-mvs, b2-rmt-eigen, b3-widetect-acf, b4-cusum-glrt";

    /// Stable identifier written into `.seefi-freeze` and reports.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Baseline(k) => k.id(),
            Self::MotionShare => MOTION_SHARE_ID,
        }
    }

    /// Parse a `--primary` detector identifier.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        if id == MOTION_SHARE_ID {
            Some(Self::MotionShare)
        } else {
            BaselineKind::from_id(id).map(Self::Baseline)
        }
    }
}

/// Frozen detector specification plus the evidence of what it was calibrated on.
#[derive(Debug, Clone, PartialEq)]
pub struct CsiFreeze {
    /// Weakest provenance among the calibration sessions (or `Live` when `b7` is frozen without sessions).
    pub source: SourceKind,
    /// When the detectors were frozen, in Unix seconds.
    pub created_unix_s: u64,
    /// Latest calibration capture time, if every session recorded one.
    pub last_capture_unix_s: Option<u64>,
    /// Digests of the calibration sessions (may be empty for `b7-motion-share`).
    pub day1_sha256: Vec<String>,
    /// The one detector the holdout can qualify. It is chosen before the holdout exists, because
    /// picking the best afterwards would inflate the chance of a false pass.
    pub primary: PrimaryDetector,
    /// SeeFi version recorded at freeze time, if present.
    pub seefi_version: Option<String>,
    /// The frozen calibrated baseline detectors, in canonical order (empty for `b7`-only freezes).
    pub baselines: Vec<FrozenBaseline>,
}

/// Synthetic is weaker than replay, which is weaker than live.
fn weaker(a: SourceKind, b: SourceKind) -> SourceKind {
    match (a, b) {
        (SourceKind::Synthetic, _) | (_, SourceKind::Synthetic) => SourceKind::Synthetic,
        (SourceKind::Replay, _) | (_, SourceKind::Replay) => SourceKind::Replay,
        _ => SourceKind::Live,
    }
}

/// Calibrate all four Day-1 baselines and freeze them with `primary` as the judged detector.
pub fn freeze_baselines(
    day1: &[RecordedCsiSession],
    primary: BaselineKind,
    created_unix_s: u64,
) -> Result<CsiFreeze, CoreError> {
    freeze_primary(day1, PrimaryDetector::Baseline(primary), created_unix_s)
}

/// Freeze `primary` (including calibration-free `b7-motion-share`).
///
/// For `PrimaryDetector::MotionShare`, `day1` may be empty because `b7` requires no calibration;
/// when quiet sessions are supplied, `b1`–`b4` are also calibrated as exploratory comparators.
pub fn freeze_primary(
    day1: &[RecordedCsiSession],
    primary: PrimaryDetector,
    created_unix_s: u64,
) -> Result<CsiFreeze, CoreError> {
    if day1.is_empty() {
        if primary != PrimaryDetector::MotionShare {
            return Err(format_err(
                "calibrated baselines b1-b4 require at least one quiet Day-1 session",
            ));
        }
        return Ok(CsiFreeze {
            source: SourceKind::Live,
            created_unix_s,
            last_capture_unix_s: Some(created_unix_s),
            day1_sha256: Vec::new(),
            primary,
            seefi_version: Some(env!("CARGO_PKG_VERSION").to_owned()),
            baselines: Vec::new(),
        });
    }
    if let Some(bad) = day1.iter().find(|r| {
        !matches!(
            r.session.label,
            CsiSessionLabel::QuietEmpty | CsiSessionLabel::QuietStaticObject
        )
    }) {
        return Err(format_err(format!(
            "'{}' is labelled {}; only quiet sessions may calibrate a detector",
            bad.session.session_id,
            bad.session.label.as_label()
        )));
    }
    let shape = |r: &RecordedCsiSession| r.session.frames.first().map(|f| f.subcarriers().len());
    if day1.windows(2).any(|p| shape(&p[0]) != shape(&p[1])) {
        return Err(format_err(
            "Day-1 sessions have different subcarrier counts",
        ));
    }
    let sessions: Vec<&CsiSession> = day1.iter().map(|r| &r.session).collect();
    let baselines = BaselineKind::ALL
        .into_iter()
        .map(|kind| calibrate_and_freeze(kind, &sessions))
        .collect::<Result<_, _>>()?;
    Ok(CsiFreeze {
        source: day1
            .iter()
            .fold(SourceKind::Live, |acc, r| weaker(acc, r.session.source)),
        created_unix_s,
        last_capture_unix_s: day1
            .iter()
            .map(|r| r.captured_unix_s)
            .collect::<Option<Vec<_>>>()
            .and_then(|v| v.into_iter().max()),
        day1_sha256: day1.iter().map(|r| r.sha256.clone()).collect(),
        primary,
        seefi_version: Some(env!("CARGO_PKG_VERSION").to_owned()),
        baselines,
    })
}

fn hex_f64s(vals: &[f64]) -> String {
    let words: Vec<String> = vals
        .iter()
        .map(|v| format!("{:016x}", v.to_bits()))
        .collect();
    words.join(",")
}

impl CsiFreeze {
    /// Serialize to text. Floats are stored as exact bit patterns, so a reload scores identically.
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut s = format!("{FREEZE_MAGIC}\n");
        let _ = writeln!(s, "source={}", self.source.badge());
        let _ = writeln!(s, "created_unix_s={}", self.created_unix_s);
        let _ = writeln!(
            s,
            "last_capture_unix_s={}",
            self.last_capture_unix_s.unwrap_or(0)
        );
        let _ = writeln!(s, "day1_sha256={}", self.day1_sha256.join(","));
        let _ = writeln!(s, "primary={}", self.primary.id());
        if let Some(ref ver) = self.seefi_version {
            let _ = writeln!(s, "seefi_version={ver}");
        }
        for b in &self.baselines {
            let selected: Vec<String> = b
                .selected_subcarriers
                .iter()
                .map(usize::to_string)
                .collect();
            let _ = writeln!(s, "baseline={}", b.kind.id());
            let _ = writeln!(s, "frames={},{}", b.window_frames, b.stride_frames);
            let _ = writeln!(s, "selected={}", selected.join(","));
            let _ = writeln!(
                s,
                "scalars={}",
                hex_f64s(&[
                    b.min_packet_rate_hz,
                    b.max_gap_ms,
                    b.max_static_profile_drift,
                    b.threshold,
                    b.cusum_kappa,
                ])
            );
            let _ = writeln!(s, "mean={}", hex_f64s(&b.quiet_mean_profile));
            let _ = writeln!(s, "std={}", hex_f64s(&b.quiet_std_profile));
        }
        let digest = sha256_hex(s.as_bytes());
        let _ = writeln!(s, "sha256={digest}");
        s
    }

    /// Parse and verify a freeze file.
    pub fn from_text(text: &str) -> Result<Self, CoreError> {
        let text = text.replace("\r\n", "\n");
        let (body, digest) = text
            .rsplit_once("sha256=")
            .ok_or_else(|| format_err("freeze file has no digest"))?;
        let actual = sha256_hex(body.as_bytes());
        if actual != digest.trim() {
            return Err(CoreError::IntegrityMismatch {
                expected: digest.trim().to_owned(),
                actual,
            });
        }
        let mut lines = body.lines();
        if lines.next() != Some(FREEZE_MAGIC) {
            return Err(format_err("not a SeeFi CSI freeze file"));
        }
        let mut next = |key: &str| -> Result<String, CoreError> {
            lines
                .next()
                .and_then(|l| l.strip_prefix(key)?.strip_prefix('='))
                .map(str::to_owned)
                .ok_or_else(|| format_err(format!("freeze file: expected '{key}'")))
        };
        let source = match next("source")?.as_str() {
            "LIVE" => SourceKind::Live,
            "REPLAY" => SourceKind::Replay,
            _ => SourceKind::Synthetic,
        };
        let created_unix_s = parse_num(&next("created_unix_s")?)?;
        let last: u64 = parse_num(&next("last_capture_unix_s")?)?;
        let day1_raw = next("day1_sha256")?;
        let day1_sha256: Vec<String> = if day1_raw.is_empty() {
            Vec::new()
        } else {
            day1_raw.split(',').map(str::to_owned).collect()
        };
        let primary = PrimaryDetector::from_id(&next("primary")?)
            .ok_or_else(|| format_err("freeze file: unknown primary detector"))?;
        let mut lines = lines.peekable();
        let seefi_version = if let Some(peek) = lines.peek()
            && let Some(ver) = peek.strip_prefix("seefi_version=")
        {
            let v = ver.to_owned();
            let _ = lines.next();
            Some(v)
        } else {
            None
        };
        let mut baselines = Vec::new();
        if lines.peek().is_some() {
            baselines.reserve(BaselineKind::ALL.len());
            for kind in BaselineKind::ALL {
                let b_val = lines
                    .next()
                    .and_then(|l| l.strip_prefix("baseline="))
                    .ok_or_else(|| format_err("freeze file: expected 'baseline'"))?;
                if b_val != kind.id() {
                    return Err(format_err(format!("freeze file: expected {}", kind.id())));
                }
                let mut take_kv = |key: &str| -> Result<String, CoreError> {
                    lines
                        .next()
                        .and_then(|l| l.strip_prefix(key)?.strip_prefix('='))
                        .map(str::to_owned)
                        .ok_or_else(|| format_err(format!("freeze file: expected '{key}'")))
                };
                let frames: Vec<usize> = parse_list(&take_kv("frames")?)?;
                let selected_subcarriers: Vec<usize> = parse_list(&take_kv("selected")?)?;
                let scalars = parse_hex_f64s(&take_kv("scalars")?)?;
                let quiet_mean_profile = parse_hex_f64s(&take_kv("mean")?)?;
                let quiet_std_profile = parse_hex_f64s(&take_kv("std")?)?;
                let (&[window_frames, stride_frames], &[rate, gap, drift, threshold, kappa]) =
                    (frames.as_slice(), scalars.as_slice())
                else {
                    return Err(format_err("freeze file: wrong parameter count"));
                };
                baselines.push(FrozenBaseline {
                    kind,
                    window_frames,
                    stride_frames,
                    min_packet_rate_hz: rate,
                    max_gap_ms: gap,
                    selected_subcarriers,
                    quiet_mean_profile,
                    quiet_std_profile,
                    max_static_profile_drift: drift,
                    threshold,
                    cusum_kappa: kappa,
                });
            }
        } else if primary != PrimaryDetector::MotionShare {
            return Err(format_err(
                "freeze file: calibrated primary detector requires baseline parameters",
            ));
        }
        Ok(Self {
            source,
            created_unix_s,
            last_capture_unix_s: (last > 0).then_some(last),
            day1_sha256,
            primary,
            seefi_version,
            baselines,
        })
    }
}

fn parse_num<T: core::str::FromStr>(s: &str) -> Result<T, CoreError> {
    s.trim()
        .parse()
        .map_err(|_| format_err(format!("invalid number '{s}'")))
}

fn parse_list<T: core::str::FromStr>(s: &str) -> Result<Vec<T>, CoreError> {
    s.split(',').map(parse_num).collect()
}

fn parse_hex_f64s(s: &str) -> Result<Vec<f64>, CoreError> {
    s.split(',')
        .map(|w| {
            u64::from_str_radix(w, 16)
                .map(f64::from_bits)
                .ok()
                .filter(|v| v.is_finite())
                .ok_or_else(|| format_err(format!("invalid float '{w}'")))
        })
        .collect()
}

/// One holdout session listed in a manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoldoutEntry {
    /// Session file path, relative to the manifest.
    pub file: String,
    /// Measured motion onset in session time. Required for motion sessions.
    pub onset_ms: Option<u64>,
}

/// Parse a `file,onset_ms` holdout manifest. Blank lines and `#` comments are ignored.
pub fn parse_holdout_manifest(text: &str) -> Result<Vec<HoldoutEntry>, CoreError> {
    let mut entries = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') || line.starts_with("file,") {
            continue;
        }
        let (file, onset) = line.split_once(',').unwrap_or((line, ""));
        entries.push(HoldoutEntry {
            file: file.trim().to_owned(),
            onset_ms: match onset.trim() {
                "" => None,
                v => Some(parse_num(v)?),
            },
        });
    }
    if entries.is_empty() {
        return Err(format_err("holdout manifest lists no sessions"));
    }
    Ok(entries)
}

/// Outcome of one detector against the runbook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QualificationStatus {
    /// Every gate passed on live captures.
    Passed,
    /// A gate was tested and failed.
    Failed,
    /// Nothing failed, but required evidence is missing.
    Incomplete,
    /// Not the detector chosen before the holdout, so its numbers are descriptive only.
    Exploratory,
    /// Synthetic or replayed input. Never evidence about a room or a radio.
    Rehearsal,
}

impl QualificationStatus {
    /// Report wording.
    #[must_use]
    pub const fn as_label(self) -> &'static str {
        match self {
            Self::Passed => "GATES PASSED",
            Self::Failed => "UNQUALIFIED",
            Self::Incomplete => "INCOMPLETE",
            Self::Exploratory => "EXPLORATORY",
            Self::Rehearsal => "REHEARSAL ONLY",
        }
    }
}

/// One detector's qualification result.
#[derive(Debug, Clone, PartialEq)]
pub struct BaselineQualification {
    /// Stable detector identifier (`b7-motion-share` or `b1`–`b4`).
    pub detector_id: &'static str,
    /// Full metrics.
    pub report: BaselineEvalReport,
    /// Gates that were tested and failed.
    pub failures: Vec<String>,
    /// Evidence the runbook requires that this holdout does not contain.
    pub missing: Vec<String>,
    /// Whether this is the detector chosen at freeze time.
    pub primary: bool,
    /// Overall outcome.
    pub status: QualificationStatus,
}

/// Scores holdout sessions one at a time against a freeze file.
pub struct CsiQualifier {
    freeze: CsiFreeze,
    accumulators: Vec<BaselineAccumulator>,
    motion_acc: Option<BaselineAccumulator>,
    expected_subcarriers: Option<usize>,
    source: SourceKind,
    seen_sha256: Vec<String>,
    order_unverified: bool,
}

impl CsiQualifier {
    /// Begin a holdout evaluation.
    #[must_use]
    pub fn new(freeze: CsiFreeze) -> Self {
        let motion_acc = (freeze.primary == PrimaryDetector::MotionShare).then(|| {
            BaselineAccumulator::new(FrozenBaseline {
                kind: BaselineKind::WiDetectAcf,
                window_frames: 80,
                stride_frames: 10,
                min_packet_rate_hz: 0.0,
                max_gap_ms: 0.0,
                selected_subcarriers: Vec::new(),
                quiet_mean_profile: Vec::new(),
                quiet_std_profile: Vec::new(),
                max_static_profile_drift: 0.0,
                threshold: MOTION_SHARE_TRIGGER,
                cusum_kappa: 0.0,
            })
        });
        let expected_subcarriers = freeze.baselines.first().map(|b| b.quiet_mean_profile.len());
        Self {
            accumulators: freeze
                .baselines
                .iter()
                .cloned()
                .map(BaselineAccumulator::new)
                .collect(),
            motion_acc,
            expected_subcarriers,
            source: freeze.source,
            seen_sha256: Vec::new(),
            order_unverified: freeze.last_capture_unix_s.is_none(),
            freeze,
        }
    }

    /// Score one holdout session, refusing anything that would leak calibration data.
    pub fn push(
        &mut self,
        rec: &RecordedCsiSession,
        onset_ms: Option<u64>,
    ) -> Result<(), CoreError> {
        let id = &rec.session.session_id;
        if self.freeze.day1_sha256.contains(&rec.sha256) {
            return Err(format_err(format!(
                "data leakage: '{id}' was used for calibration"
            )));
        }
        if self.seen_sha256.contains(&rec.sha256) {
            return Err(format_err(format!("'{id}' is listed twice in the holdout")));
        }
        let k = rec.session.frames.first().map(|f| f.subcarriers().len());
        if let Some(frozen_k) = self.expected_subcarriers {
            if k != Some(frozen_k) {
                return Err(format_err(format!(
                    "'{id}' has a different subcarrier count from the frozen detector"
                )));
            }
        } else {
            self.expected_subcarriers = k;
        }
        if rec.session.label.is_target_motion() != onset_ms.is_some() {
            return Err(format_err(format!(
                "'{id}' ({}): onset_ms is required for motion sessions and only for them",
                rec.session.label.as_label()
            )));
        }
        match (rec.captured_unix_s, self.freeze.last_capture_unix_s) {
            (Some(t), Some(day1)) => {
                if t < self.freeze.created_unix_s {
                    return Err(format_err(format!(
                        "'{id}' was captured before the detectors were frozen, so it is not blind"
                    )));
                }
                if t < day1 + MIN_HOLDOUT_SEPARATION_S {
                    return Err(format_err(format!(
                        "'{id}' was captured less than 12 h after the last Day-1 session"
                    )));
                }
            }
            _ => self.order_unverified = true,
        }
        self.source = weaker(self.source, rec.session.source);
        self.seen_sha256.push(rec.sha256.clone());
        let mut session = rec.session.clone();
        session.motion_onset_ms = onset_ms;
        if let Some(acc) = &mut self.motion_acc {
            let verdicts = detect_motion(&session.frames);
            acc.push_verdicts(&session, &verdicts);
        }
        for acc in &mut self.accumulators {
            acc.push(&session);
        }
        Ok(())
    }

    /// Apply the runbook gates to each detector.
    #[must_use]
    pub fn finish(self) -> Vec<BaselineQualification> {
        let (source, order_unverified) = (self.source, self.order_unverified);
        let primary = self.freeze.primary;
        let mut out =
            Vec::with_capacity(self.accumulators.len() + usize::from(self.motion_acc.is_some()));
        if let Some(acc) = self.motion_acc {
            out.push(judge(
                MOTION_SHARE_ID,
                acc.finish(),
                primary,
                source,
                order_unverified,
            ));
        }
        for acc in self.accumulators {
            let report = acc.finish();
            out.push(judge(
                report.kind.id(),
                report,
                primary,
                source,
                order_unverified,
            ));
        }
        out
    }
}

fn judge(
    detector_id: &'static str,
    report: BaselineEvalReport,
    primary: PrimaryDetector,
    source: SourceKind,
    order_unverified: bool,
) -> BaselineQualification {
    let mut failures = Vec::new();
    let mut missing = Vec::new();
    for (name, label) in LABELS {
        // An AGC step cannot be commanded on demand, so it is scored when present, not required.
        if label != CsiSessionLabel::NegativeControlAgcJump
            && !report.session_rows.iter().any(|r| r.label == label)
        {
            missing.push(format!("no '{name}' session"));
        }
    }
    if order_unverified {
        missing.push("capture times unknown, so blind ordering is unverified".to_owned());
    }

    if report.h0_qualified_hours < MIN_H0_HOURS {
        missing.push(format!(
            "{:.2} h of qualified H0 exposure (need {MIN_H0_HOURS:.0} h)",
            report.h0_qualified_hours
        ));
    } else if report.far_ci_95.upper > MAX_FAR_UPPER_PER_HOUR {
        failures.push(format!(
            "false alarms: 95% upper bound {:.2}/h exceeds {MAX_FAR_UPPER_PER_HOUR}/h",
            report.far_ci_95.upper
        ));
    }
    if report.h0_alarm_fraction > MAX_H0_ALARM_FRACTION {
        failures.push(format!(
            "in alarm for {:.1}% of still time (limit {:.0}%)",
            report.h0_alarm_fraction * 100.0,
            MAX_H0_ALARM_FRACTION * 100.0
        ));
    }
    if report.spillover_rejection_db.is_some() && !report.spillover_gate_passed {
        failures.push("spillover could not be bounded (need 6 dB and no alarms)".to_owned());
    }
    for row in report
        .session_rows
        .iter()
        .filter(|r| r.label.expects_abstention())
    {
        if row.abstain_windows == 0 || row.change_windows > 0 {
            failures.push(format!("'{}' did not become unavailable", row.session_id));
        }
    }

    let is_primary = detector_id == primary.id();
    let status = if source != SourceKind::Live {
        QualificationStatus::Rehearsal
    } else if !is_primary {
        QualificationStatus::Exploratory
    } else if !failures.is_empty() {
        QualificationStatus::Failed
    } else if !missing.is_empty() {
        QualificationStatus::Incomplete
    } else {
        QualificationStatus::Passed
    };
    BaselineQualification {
        detector_id,
        report,
        failures,
        missing,
        primary: is_primary,
        status,
    }
}

/// Format the qualification results as text. Miss rates are reported with their interval; the
/// runbook sets no pass limit for them.
#[must_use]
pub fn format_qualification(results: &[BaselineQualification]) -> String {
    let mut out = String::from("SEEFI CSI HOLDOUT QUALIFICATION (GATE G5)\n");
    for q in results {
        let r = &q.report;
        let _ = writeln!(
            out,
            "\n{}{}: {}",
            q.detector_id,
            if q.primary { " (primary)" } else { "" },
            q.status.as_label()
        );
        let _ = writeln!(
            out,
            "  false alarms   {} in {:.2} h = {:.2}/h (95% CI {:.2}..{:.2})",
            r.false_alarm_events,
            r.h0_qualified_hours,
            r.far_per_hour,
            r.far_ci_95.lower,
            r.far_ci_95.upper
        );
        let _ = writeln!(
            out,
            "  time in alarm  {:.2}% of still time",
            r.h0_alarm_fraction * 100.0
        );
        let _ = writeln!(
            out,
            "  radial misses  {}/{} (95% CI {:.0}%..{:.0}%), blind-spot misses {}/{}",
            r.radial_misses,
            r.radial_sessions,
            r.radial_fnr_ci_95.lower * 100.0,
            r.radial_fnr_ci_95.upper * 100.0,
            r.blindspot_misses,
            r.blindspot_sessions
        );
        if r.pre_onset_alarms > 0 {
            let _ = writeln!(
                out,
                "  {} motion session(s) were already in alarm at onset and count as misses",
                r.pre_onset_alarms
            );
        }
        let ms = |d: Option<u64>| d.map_or_else(|| "n/a".to_owned(), |v| format!("{v} ms"));
        let _ = writeln!(
            out,
            "  delay p50/p95  {} / {}, unavailable {:.1}%, spillover rejection {}",
            ms(r.delay_p50_ms),
            ms(r.delay_p95_ms),
            r.abstention_rate * 100.0,
            r.spillover_rejection_db
                .map_or_else(|| "n/a".to_owned(), |v| format!("{v:.1} dB"))
        );
        for f in &q.failures {
            let _ = writeln!(out, "  FAIL     {f}");
        }
        for m in &q.missing {
            let _ = writeln!(out, "  MISSING  {m}");
        }
    }
    out.push_str("\nNo change detected never means the room is empty.\n");
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::csi_fixture::generate_synthetic_csi_bank;

    const DAY1: u64 = 1_800_000_000;
    const PRIMARY: BaselineKind = BaselineKind::PageCusum;

    fn record(s: &CsiSession, source: SourceKind, at: Option<u64>) -> RecordedCsiSession {
        let mut bytes = Vec::new();
        let header = CsiSessionHeader {
            session_id: s.session_id.clone(),
            source,
            label: s.label,
            captured_unix_s: at,
        };
        let mut w = CsiSessionWriter::new(&mut bytes, &header).unwrap();
        for f in &s.frames {
            w.push(f).unwrap();
        }
        let digest = w.finish().unwrap();
        let rec = read_csi_session(&bytes).unwrap();
        assert_eq!(rec.sha256, digest);
        // Any flipped byte must be caught.
        let mid = bytes.len() / 2;
        bytes[mid] ^= 1;
        assert!(read_csi_session(&bytes).is_err());
        rec
    }

    fn day1(source: SourceKind) -> Vec<RecordedCsiSession> {
        generate_synthetic_csi_bank()
            .unwrap()
            .day1_calibration
            .iter()
            .filter(|s| !s.label.is_target_motion())
            .map(|s| record(s, source, Some(DAY1)))
            .collect()
    }

    fn run(source: SourceKind, primary: BaselineKind) -> Vec<BaselineQualification> {
        let freeze = freeze_baselines(&day1(source), primary, DAY1 + 60).unwrap();
        // Scoring must survive the round trip through the file bit for bit.
        let reloaded = CsiFreeze::from_text(&freeze.to_text()).unwrap();
        assert_eq!(reloaded, freeze);
        let mut q = CsiQualifier::new(reloaded);
        for s in &generate_synthetic_csi_bank().unwrap().day2_holdout {
            q.push(&record(s, source, Some(DAY1 + 90_000)), s.motion_onset_ms)
                .unwrap();
        }
        q.finish()
    }

    #[test]
    fn synthetic_sessions_only_ever_rehearse_and_match_the_in_memory_suite() {
        let results = run(SourceKind::Synthetic, BaselineKind::EspectreMvs);
        assert_eq!(results.len(), 4);
        for q in &results {
            assert_eq!(q.status, QualificationStatus::Rehearsal);
            assert_eq!(q.report.radial_misses, 0);
            assert_eq!(q.report.false_alarm_events, 0);
        }
        assert!(format_qualification(&results).contains("REHEARSAL ONLY"));
    }

    #[test]
    fn short_live_exposure_is_incomplete_and_unbounded_spillover_fails() {
        let results = run(SourceKind::Live, BaselineKind::EspectreMvs);
        assert_eq!(results[0].status, QualificationStatus::Incomplete);
        assert!(results[0].missing.iter().any(|m| m.contains("H0 exposure")));
        // Only the detector chosen in advance is judged; the others are never pass or fail.
        assert!(
            results[1..]
                .iter()
                .all(|q| q.status == QualificationStatus::Exploratory)
        );
        // b2-rmt-eigen misses the 6 dB spillover margin on this fixture.
        let results = run(SourceKind::Live, BaselineKind::RmtEigenRatio);
        assert_eq!(results[1].status, QualificationStatus::Failed);
        assert_eq!(results[0].status, QualificationStatus::Exploratory);
    }

    #[test]
    fn an_alarm_that_never_clears_fails_even_as_a_single_event() {
        let mut report = run(SourceKind::Live, PRIMARY).remove(3).report;
        report.h0_qualified_hours = 100.0;
        report.false_alarm_events = 1;
        report.far_ci_95 = crate::csi_eval::garwood_poisson_rate_ci95(1, 100.0);
        let ok = judge(
            PRIMARY.id(),
            report.clone(),
            PrimaryDetector::Baseline(PRIMARY),
            SourceKind::Live,
            false,
        );
        assert!(ok.failures.is_empty(), "{:?}", ok.failures);
        report.h0_alarm_fraction = 0.5;
        let stuck = judge(
            PRIMARY.id(),
            report,
            PrimaryDetector::Baseline(PRIMARY),
            SourceKind::Live,
            false,
        );
        assert_eq!(stuck.status, QualificationStatus::Failed);
    }

    #[test]
    fn b7_motion_share_can_freeze_without_day1_and_qualify_with_holdout_rules() {
        let freeze = freeze_primary(&[], PrimaryDetector::MotionShare, DAY1).unwrap();
        let reloaded = CsiFreeze::from_text(&freeze.to_text()).unwrap();
        assert_eq!(reloaded, freeze);
        assert!(reloaded.baselines.is_empty());
        assert_eq!(reloaded.primary, PrimaryDetector::MotionShare);

        // Holdout captured less than 12 h after freeze is refused.
        let bank = generate_synthetic_csi_bank().unwrap();
        let early = record(&bank.day2_holdout[0], SourceKind::Live, Some(DAY1 + 3_600));
        let mut q = CsiQualifier::new(reloaded.clone());
        assert!(q.push(&early, None).is_err());

        // Holdout captured >= 12 h later is scored as primary.
        for s in &bank.day2_holdout {
            q.push(
                &record(s, SourceKind::Live, Some(DAY1 + 90_000)),
                s.motion_onset_ms,
            )
            .unwrap();
        }
        let results = q.finish();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].detector_id, MOTION_SHARE_ID);
        assert!(results[0].primary);
        assert!(format_qualification(&results).contains("b7-motion-share (primary)"));

        // With Day-1 sessions supplied, b1-b4 are recorded as exploratory comparators.
        let with_cal = freeze_primary(
            &day1(SourceKind::Live),
            PrimaryDetector::MotionShare,
            DAY1 + 60,
        )
        .unwrap();
        let reloaded_cal = CsiFreeze::from_text(&with_cal.to_text()).unwrap();
        assert_eq!(reloaded_cal.baselines.len(), 4);
        let mut q2 = CsiQualifier::new(reloaded_cal);
        for s in &bank.day2_holdout {
            q2.push(
                &record(s, SourceKind::Live, Some(DAY1 + 90_000)),
                s.motion_onset_ms,
            )
            .unwrap();
        }
        let r2 = q2.finish();
        assert_eq!(r2.len(), 5);
        assert_eq!(r2[0].detector_id, MOTION_SHARE_ID);
        assert!(r2[0].primary);
        assert!(
            r2[1..]
                .iter()
                .all(|x| !x.primary && x.status == QualificationStatus::Exploratory)
        );
    }

    #[test]
    fn leakage_early_capture_and_missing_onset_are_refused() {
        let cal = day1(SourceKind::Live);
        let mut q = CsiQualifier::new(freeze_baselines(&cal, PRIMARY, DAY1 + 60).unwrap());
        assert!(q.push(&cal[0], None).is_err());
        let bank = generate_synthetic_csi_bank().unwrap();
        let quiet = &bank.day2_holdout[0];
        for too_early in [DAY1, DAY1 + 3_600] {
            assert!(
                q.push(&record(quiet, SourceKind::Live, Some(too_early)), None)
                    .is_err()
            );
        }
        let moving = &bank.day2_holdout[2];
        let rec = record(moving, SourceKind::Live, Some(DAY1 + 90_000));
        assert!(q.push(&rec, None).is_err());
        assert!(q.push(&rec, Some(1_000)).is_ok());
        assert!(q.push(&rec, Some(1_000)).is_err());
        // Motion sessions may not calibrate a detector.
        assert!(freeze_baselines(&[rec], PRIMARY, DAY1).is_err());
    }

    #[test]
    fn tampered_freeze_file_is_rejected() {
        let text = freeze_baselines(&day1(SourceKind::Live), PRIMARY, DAY1)
            .unwrap()
            .to_text();
        assert!(
            CsiFreeze::from_text(&text.replace("created_unix_s=18", "created_unix_s=17")).is_err()
        );
    }
}
