//! Privacy-safe consenting home test seal & score-only receipt (Issue #25).
//!
//! Lets any consenting household turn their own recording into a single-use unseen
//! test of `b7-motion-share` where **raw CSI never leaves the machine**.
//! The seal commits SHA-256 hashes of the recording and labels before scoring runs.
//! The receipt carries **only** aggregate durations, alarm shares, false-alarm count,
//! and its Garwood 95% upper bound — zero time series, zero wall-clock times, zero MACs,
//! zero floorplan or location fields.

use crate::csi::MotionVerdict;
use crate::csi_eval::garwood_poisson_rate_ci95;
use crate::csi_frame::CsiFrame;
use crate::error::CoreError;
use crate::json::Json;
use crate::motion::{DETECTOR_ID, detect_motion};
use crate::sha256::sha256_hex;

/// Format tag for home-test seal files.
pub const SEAL_FORMAT: &str = "seefi-home-test-seal-v1";
/// Format tag for home-test score-only receipt files.
pub const RECEIPT_FORMAT: &str = "seefi-home-test-receipt-v1";
/// Fixed evidence classification reminding readers receipts are user reports.
pub const EVIDENCE_CLASS: &str = "user-report-not-project-sealed";

const ALLOWED_RECEIPT_KEYS: &[&str] = &[
    "format",
    "evidence_class",
    "seefi_version",
    "detector_id",
    "seal_sha256",
    "chip",
    "band",
    "motion_duration_s",
    "empty_duration_s",
    "still_duration_s",
    "unavailable_duration_s",
    "motion_alarm_share",
    "empty_alarm_share",
    "still_alarm_share",
    "empty_false_alarms",
    "far_upper_95_per_hour",
];

/// Label assigned to a time interval inside a consenting household recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeLabelKind {
    /// Room empty of people/pets.
    Empty,
    /// Active walking or movement inside the room.
    Motion,
    /// Person present but sitting/lying still (reported separately; neither hit nor false alarm).
    Still,
}

/// One labeled time interval `[start_s, end_s)` inside a home-test recording.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HomeTestLabel {
    /// Start offset from recording start in seconds.
    pub start_s: f64,
    /// End offset from recording start in seconds.
    pub end_s: f64,
    /// Ground-truth label.
    pub kind: HomeLabelKind,
}

/// Pre-scoring hash seal committing inputs before `b7-motion-share` runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomeTestSeal {
    /// Format identifier (`seefi-home-test-seal-v1`).
    pub format: String,
    /// SeeFi version used to create the seal.
    pub seefi_version: String,
    /// Fixed detector ID (`b7-motion-share`).
    pub detector_id: String,
    /// SHA-256 hex digest of the raw recording bytes.
    pub recording_sha256: String,
    /// SHA-256 hex digest of the labels CSV bytes.
    pub labels_sha256: String,
    /// Radio chip family (e.g. `esp32-s3`, `esp32-c5`).
    pub chip: String,
    /// Band (e.g. `2.4GHz`, `5GHz`).
    pub band: String,
    /// Confirmation that everyone present consented.
    pub consent_all_present: bool,
}

/// Aggregate score-only receipt safe to share publicly (never contains raw CSI or wall clocks).
#[derive(Debug, Clone, PartialEq)]
pub struct HomeTestReceipt {
    /// Format identifier (`seefi-home-test-receipt-v1`).
    pub format: String,
    /// Always `"user-report-not-project-sealed"`.
    pub evidence_class: String,
    /// SeeFi version that scored the recording.
    pub seefi_version: String,
    /// Detector ID (`b7-motion-share`).
    pub detector_id: String,
    /// SHA-256 hex digest of the seal JSON bytes.
    pub seal_sha256: String,
    /// Radio chip family.
    pub chip: String,
    /// Band.
    pub band: String,
    /// Total scored motion-label duration (seconds).
    pub motion_duration_s: f64,
    /// Total scored empty-label duration (seconds).
    pub empty_duration_s: f64,
    /// Total scored still-presence duration (seconds).
    pub still_duration_s: f64,
    /// Total unavailable (abstained) duration across labeled intervals (seconds).
    pub unavailable_duration_s: f64,
    /// Share of available motion windows in alarm (`0.0..=1.0`).
    pub motion_alarm_share: f64,
    /// Share of available empty windows in alarm (`0.0..=1.0`).
    pub empty_alarm_share: f64,
    /// Share of available still-presence windows in alarm (`0.0..=1.0`).
    pub still_alarm_share: f64,
    /// Count of rising-edge alarm events during empty intervals.
    pub empty_false_alarms: u64,
    /// Two-sided Garwood 95% upper bound on empty false alarms per hour.
    pub far_upper_95_per_hour: f64,
}

/// Parse a `start_s,end_s,label` CSV (`empty`, `walking`/`motion`, or `still`).
pub fn parse_home_labels_csv(csv: &str) -> Result<Vec<HomeTestLabel>, CoreError> {
    let mut out = Vec::new();
    for (idx, raw) in csv.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if out.is_empty() && line.to_ascii_lowercase().starts_with("start_s,") {
            continue;
        }
        let parts: Vec<&str> = line.split(',').map(str::trim).collect();
        if parts.len() < 3 {
            return Err(CoreError::Format(format!(
                "labels CSV line {} requires start_s,end_s,label",
                idx + 1
            )));
        }
        let start_s = parts[0]
            .parse::<f64>()
            .map_err(|_| CoreError::Format(format!("invalid start_s on line {}", idx + 1)))?;
        let end_s = parts[1]
            .parse::<f64>()
            .map_err(|_| CoreError::Format(format!("invalid end_s on line {}", idx + 1)))?;
        if !start_s.is_finite() || !end_s.is_finite() || start_s < 0.0 || end_s <= start_s {
            return Err(CoreError::Format(format!(
                "invalid time interval [{start_s}, {end_s}] on line {}",
                idx + 1
            )));
        }
        let kind = match parts[2].to_ascii_lowercase().as_str() {
            "empty" => HomeLabelKind::Empty,
            "walking" | "motion" => HomeLabelKind::Motion,
            "still" | "static" | "sitting" => HomeLabelKind::Still,
            other => {
                return Err(CoreError::Format(format!(
                    "unknown label '{other}' on line {} (use empty, walking, motion, or still)",
                    idx + 1
                )));
            }
        };
        out.push(HomeTestLabel {
            start_s,
            end_s,
            kind,
        });
    }
    if out.is_empty() {
        return Err(CoreError::Format(
            "labels CSV contains no valid intervals".to_owned(),
        ));
    }
    Ok(out)
}

/// Create a pre-scoring seal over raw recording and labels bytes.
pub fn create_seal(
    recording_bytes: &[u8],
    labels_bytes: &[u8],
    chip: &str,
    band: &str,
    consent_all_present: bool,
) -> Result<HomeTestSeal, CoreError> {
    if !consent_all_present {
        return Err(CoreError::Format(
            "refusing to seal: confirm everyone present consented with --consent-all-present"
                .to_owned(),
        ));
    }
    let chip_clean = sanitize_tag(chip, "chip")?;
    let band_clean = sanitize_tag(band, "band")?;
    Ok(HomeTestSeal {
        format: SEAL_FORMAT.to_owned(),
        seefi_version: env!("CARGO_PKG_VERSION").to_owned(),
        detector_id: DETECTOR_ID.to_owned(),
        recording_sha256: sha256_hex(recording_bytes),
        labels_sha256: sha256_hex(labels_bytes),
        chip: chip_clean,
        band: band_clean,
        consent_all_present: true,
    })
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn sanitize_tag(s: &str, field: &str) -> Result<String, CoreError> {
    let t = s.trim();
    if t.is_empty()
        || t.len() > 32
        || !t
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(CoreError::Format(format!(
            "invalid {field} '{s}' (use 1..=32 ASCII letters, digits, '-', '_', or '.')"
        )));
    }
    Ok(t.to_owned())
}

impl HomeTestSeal {
    /// Serialize the seal to canonical JSON text.
    #[must_use]
    pub fn to_json(&self) -> String {
        format!(
            "{{\n  \"format\": \"{}\",\n  \"seefi_version\": \"{}\",\n  \"detector_id\": \"{}\",\n  \"recording_sha256\": \"{}\",\n  \"labels_sha256\": \"{}\",\n  \"chip\": \"{}\",\n  \"band\": \"{}\",\n  \"consent_all_present\": {}\n}}\n",
            self.format,
            self.seefi_version,
            self.detector_id,
            self.recording_sha256,
            self.labels_sha256,
            self.chip,
            self.band,
            self.consent_all_present
        )
    }

    /// Parse and validate a seal JSON file.
    pub fn from_json(text: &str) -> Result<Self, CoreError> {
        let j = Json::parse(text)?;
        let req_str = |k: &str| {
            j.get(k)
                .and_then(Json::str)
                .map(str::to_owned)
                .ok_or_else(|| CoreError::Format(format!("seal missing string field '{k}'")))
        };
        let format = req_str("format")?;
        if format != SEAL_FORMAT {
            return Err(CoreError::Format(format!(
                "unsupported seal format '{format}'"
            )));
        }
        let consent = match j.get("consent_all_present") {
            Some(Json::Bool(b)) => *b,
            _ => {
                return Err(CoreError::Format(
                    "seal missing boolean 'consent_all_present'".to_owned(),
                ));
            }
        };
        if !consent {
            return Err(CoreError::Format(
                "seal does not record consent_all_present=true".to_owned(),
            ));
        }
        let seefi_version = sanitize_tag(&req_str("seefi_version")?, "seefi_version")?;
        let detector_id = req_str("detector_id")?;
        if detector_id != DETECTOR_ID {
            return Err(CoreError::Format(format!(
                "unsupported detector_id '{detector_id}' (expected '{DETECTOR_ID}')"
            )));
        }
        let recording_sha256 = req_str("recording_sha256")?;
        if !is_sha256_hex(&recording_sha256) {
            return Err(CoreError::Format(
                "seal recording_sha256 must be 64 lowercase hex characters".to_owned(),
            ));
        }
        let labels_sha256 = req_str("labels_sha256")?;
        if !is_sha256_hex(&labels_sha256) {
            return Err(CoreError::Format(
                "seal labels_sha256 must be 64 lowercase hex characters".to_owned(),
            ));
        }
        let chip = sanitize_tag(&req_str("chip")?, "chip")?;
        let band = sanitize_tag(&req_str("band")?, "band")?;
        Ok(Self {
            format,
            seefi_version,
            detector_id,
            recording_sha256,
            labels_sha256,
            chip,
            band,
            consent_all_present: true,
        })
    }
}

/// Score a sealed recording once with `b7-motion-share`, verifying both input digests first.
pub fn score_sealed_frames(
    seal: &HomeTestSeal,
    seal_json_bytes: &[u8],
    recording_bytes: &[u8],
    labels_bytes: &[u8],
    frames: &[CsiFrame],
) -> Result<HomeTestReceipt, CoreError> {
    let rec_hash = sha256_hex(recording_bytes);
    if rec_hash != seal.recording_sha256 {
        return Err(CoreError::IntegrityMismatch {
            expected: seal.recording_sha256.clone(),
            actual: rec_hash,
        });
    }
    let lbl_hash = sha256_hex(labels_bytes);
    if lbl_hash != seal.labels_sha256 {
        return Err(CoreError::IntegrityMismatch {
            expected: seal.labels_sha256.clone(),
            actual: lbl_hash,
        });
    }
    let labels_text = core::str::from_utf8(labels_bytes)
        .map_err(|_| CoreError::Format("labels file is not valid UTF-8".to_owned()))?;
    let labels = parse_home_labels_csv(labels_text)?;
    let verdicts = detect_motion(frames);
    let t0_ms = frames
        .first()
        .map_or(0, |f| f.timestamp.monotonic.as_ns() / 1_000_000);

    let (mut mot_avail, mut mot_alarm) = (0u64, 0u64);
    let (mut emp_avail, mut emp_alarm) = (0u64, 0u64);
    let (mut stl_avail, mut stl_alarm) = (0u64, 0u64);
    let mut unavail = 0u64;
    let mut empty_fa = 0u64;
    let mut in_empty_alarm = false;
    let step_s = 0.5_f64;

    for wv in &verdicts {
        let rel_s = (wv.window_end_ms.saturating_sub(t0_ms)) as f64 / 1_000.0;
        let Some(lbl) = labels
            .iter()
            .find(|l| rel_s >= l.start_s && rel_s <= l.end_s)
        else {
            in_empty_alarm = false;
            continue;
        };
        match wv.verdict {
            MotionVerdict::Abstain(_) => {
                unavail += 1;
                in_empty_alarm = false;
            }
            MotionVerdict::ChangeDetected { .. } => match lbl.kind {
                HomeLabelKind::Motion => {
                    mot_avail += 1;
                    mot_alarm += 1;
                    in_empty_alarm = false;
                }
                HomeLabelKind::Empty => {
                    emp_avail += 1;
                    emp_alarm += 1;
                    if !in_empty_alarm {
                        empty_fa += 1;
                        in_empty_alarm = true;
                    }
                }
                HomeLabelKind::Still => {
                    stl_avail += 1;
                    stl_alarm += 1;
                    in_empty_alarm = false;
                }
            },
            MotionVerdict::NoChangeDetected { .. } => match lbl.kind {
                HomeLabelKind::Motion => {
                    mot_avail += 1;
                    in_empty_alarm = false;
                }
                HomeLabelKind::Empty => {
                    emp_avail += 1;
                    in_empty_alarm = false;
                }
                HomeLabelKind::Still => {
                    stl_avail += 1;
                    in_empty_alarm = false;
                }
            },
        }
    }

    let share = |a: u64, n: u64| if n > 0 { a as f64 / n as f64 } else { 0.0 };
    let empty_duration_s = emp_avail as f64 * step_s;
    let empty_hours = empty_duration_s / 3_600.0;
    let far_upper = if empty_hours > 0.0 {
        garwood_poisson_rate_ci95(empty_fa, empty_hours).upper
    } else {
        0.0
    };

    Ok(HomeTestReceipt {
        format: RECEIPT_FORMAT.to_owned(),
        evidence_class: EVIDENCE_CLASS.to_owned(),
        seefi_version: env!("CARGO_PKG_VERSION").to_owned(),
        detector_id: DETECTOR_ID.to_owned(),
        seal_sha256: sha256_hex(seal_json_bytes),
        chip: seal.chip.clone(),
        band: seal.band.clone(),
        motion_duration_s: mot_avail as f64 * step_s,
        empty_duration_s,
        still_duration_s: stl_avail as f64 * step_s,
        unavailable_duration_s: unavail as f64 * step_s,
        motion_alarm_share: share(mot_alarm, mot_avail),
        empty_alarm_share: share(emp_alarm, emp_avail),
        still_alarm_share: share(stl_alarm, stl_avail),
        empty_false_alarms: empty_fa,
        far_upper_95_per_hour: far_upper,
    })
}

impl HomeTestReceipt {
    /// Serialize the privacy-safe receipt to canonical JSON.
    #[must_use]
    pub fn to_json(&self) -> String {
        format!(
            "{{\n  \"format\": \"{}\",\n  \"evidence_class\": \"{}\",\n  \"seefi_version\": \"{}\",\n  \"detector_id\": \"{}\",\n  \"seal_sha256\": \"{}\",\n  \"chip\": \"{}\",\n  \"band\": \"{}\",\n  \"motion_duration_s\": {:.1},\n  \"empty_duration_s\": {:.1},\n  \"still_duration_s\": {:.1},\n  \"unavailable_duration_s\": {:.1},\n  \"motion_alarm_share\": {:.4},\n  \"empty_alarm_share\": {:.4},\n  \"still_alarm_share\": {:.4},\n  \"empty_false_alarms\": {},\n  \"far_upper_95_per_hour\": {:.4}\n}}\n",
            self.format,
            self.evidence_class,
            self.seefi_version,
            self.detector_id,
            self.seal_sha256,
            self.chip,
            self.band,
            self.motion_duration_s,
            self.empty_duration_s,
            self.still_duration_s,
            self.unavailable_duration_s,
            self.motion_alarm_share,
            self.empty_alarm_share,
            self.still_alarm_share,
            self.empty_false_alarms,
            self.far_upper_95_per_hour,
        )
    }
}

/// Strictly parse and validate a receipt JSON, failing on any unknown key (privacy firewall).
pub fn parse_and_validate_receipt(text: &str) -> Result<HomeTestReceipt, CoreError> {
    let j = Json::parse(text)?;
    let Json::Obj(entries) = &j else {
        return Err(CoreError::Format(
            "receipt must be a JSON object".to_owned(),
        ));
    };
    for (k, _) in entries {
        if !ALLOWED_RECEIPT_KEYS.contains(&k.as_str()) {
            return Err(CoreError::Format(format!(
                "receipt contains disallowed or unknown key '{k}' (privacy schema violation)"
            )));
        }
    }
    let req_str = |k: &str| {
        j.get(k)
            .and_then(Json::str)
            .map(str::to_owned)
            .ok_or_else(|| CoreError::Format(format!("receipt missing string field '{k}'")))
    };
    let req_num = |k: &str| {
        j.get(k)
            .and_then(Json::num)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .ok_or_else(|| CoreError::Format(format!("receipt missing valid number '{k}'")))
    };
    let format = req_str("format")?;
    if format != RECEIPT_FORMAT {
        return Err(CoreError::Format(format!(
            "unsupported receipt format '{format}'"
        )));
    }
    let evidence_class = req_str("evidence_class")?;
    if evidence_class != EVIDENCE_CLASS {
        return Err(CoreError::Format(format!(
            "invalid evidence_class '{evidence_class}'"
        )));
    }
    let seefi_version = sanitize_tag(&req_str("seefi_version")?, "seefi_version")?;
    let detector_id = sanitize_tag(&req_str("detector_id")?, "detector_id")?;
    let seal_sha256 = req_str("seal_sha256")?;
    if !is_sha256_hex(&seal_sha256) {
        return Err(CoreError::Format(
            "receipt seal_sha256 must be 64 lowercase hex characters".to_owned(),
        ));
    }
    let chip = sanitize_tag(&req_str("chip")?, "chip")?;
    let band = sanitize_tag(&req_str("band")?, "band")?;
    let motion_alarm_share = req_num("motion_alarm_share")?;
    let empty_alarm_share = req_num("empty_alarm_share")?;
    let still_alarm_share = req_num("still_alarm_share")?;
    if [motion_alarm_share, empty_alarm_share, still_alarm_share]
        .iter()
        .any(|&v| v > 1.0)
    {
        return Err(CoreError::Format(
            "receipt alarm share values must lie within 0.0..=1.0".to_owned(),
        ));
    }
    let fa_num = req_num("empty_false_alarms")?;
    if fa_num.fract() != 0.0 {
        return Err(CoreError::Format(
            "receipt empty_false_alarms must be an integer".to_owned(),
        ));
    }
    Ok(HomeTestReceipt {
        format,
        evidence_class,
        seefi_version,
        detector_id,
        seal_sha256,
        chip,
        band,
        motion_duration_s: req_num("motion_duration_s")?,
        empty_duration_s: req_num("empty_duration_s")?,
        still_duration_s: req_num("still_duration_s")?,
        unavailable_duration_s: req_num("unavailable_duration_s")?,
        motion_alarm_share,
        empty_alarm_share,
        still_alarm_share,
        empty_false_alarms: fa_num as u64,
        far_upper_95_per_hour: req_num("far_upper_95_per_hour")?,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::units::{MonotonicNs, TimestampPair, TimestampProvenance};

    fn synthetic_frames(seconds: u64, move_after_s: u64) -> Vec<CsiFrame> {
        let rate_hz = 20u64;
        let mut seed = 11u32;
        let mut next_noise = || {
            (0..12)
                .map(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    f64::from(seed >> 8) / 16_777_216.0
                })
                .sum::<f64>()
                - 6.0
        };
        (0..seconds * rate_hz)
            .map(|i| {
                let t = i as f64 / rate_hz as f64;
                let moving = t >= move_after_s as f64;
                let carriers = (0..32)
                    .map(|k| {
                        let k = f64::from(k);
                        let m = if moving {
                            0.25 * (core::f64::consts::TAU * 1.2 * t + k * 0.15).sin()
                        } else {
                            0.0
                        };
                        (
                            (1.0 + 0.2 * (k * 0.3).sin() + m + 0.03 * next_noise()) as f32,
                            0.0,
                        )
                    })
                    .collect();
                CsiFrame::try_new(
                    TimestampPair {
                        monotonic: MonotonicNs::from_ms(i * 1000 / rate_hz),
                        wall_utc: None,
                        provenance: TimestampProvenance::SyntheticDeterministic,
                    },
                    carriers,
                    None,
                    None,
                    6,
                    20,
                    None,
                )
                .unwrap()
            })
            .collect()
    }

    #[test]
    fn seal_score_tamper_and_strict_receipt_privacy_schema() {
        let frames = synthetic_frames(30, 15);
        let rec_bytes = b"synthetic-recording-placeholder";
        let labels_bytes = b"start_s,end_s,label\n4,14,empty\n18,29,walking\n";
        assert!(create_seal(rec_bytes, labels_bytes, "esp32-s3", "2.4GHz", false).is_err());

        let seal = create_seal(rec_bytes, labels_bytes, "esp32-s3", "2.4GHz", true).unwrap();
        let seal_json = seal.to_json();
        let reloaded = HomeTestSeal::from_json(&seal_json).unwrap();
        assert_eq!(reloaded, seal);

        // Tampered recording fails integrity check.
        assert!(matches!(
            score_sealed_frames(
                &reloaded,
                seal_json.as_bytes(),
                b"tampered",
                labels_bytes,
                &frames
            ),
            Err(CoreError::IntegrityMismatch { .. })
        ));

        let receipt = score_sealed_frames(
            &reloaded,
            seal_json.as_bytes(),
            rec_bytes,
            labels_bytes,
            &frames,
        )
        .unwrap();
        assert!(receipt.motion_alarm_share > 0.7);
        assert!(receipt.empty_alarm_share < 0.05);
        assert!(receipt.far_upper_95_per_hour.is_finite());

        let json = receipt.to_json();
        let validated = parse_and_validate_receipt(&json).unwrap();
        assert_eq!(validated.evidence_class, EVIDENCE_CLASS);

        // Injecting any unknown/PII key MUST fail strict validation.
        let leaky = json.replace(
            "\"empty_false_alarms\":",
            "\"mac\": \"aa:bb:cc:dd:ee:ff\",\n  \"empty_false_alarms\":",
        );
        assert!(parse_and_validate_receipt(&leaky).is_err());
        let leaky_ts = json.replace(
            "\"empty_false_alarms\":",
            "\"started_at_utc\": \"2026-12-24T12:00:00Z\",\n  \"empty_false_alarms\":",
        );
        assert!(parse_and_validate_receipt(&leaky_ts).is_err());

        // Crafted seal fields (injection, wrong detector, bad hex digest) must fail.
        let bad_chip = seal_json.replace("esp32-s3", "esp32\\nINJECT");
        assert!(HomeTestSeal::from_json(&bad_chip).is_err());
        let bad_det = seal_json.replace(DETECTOR_ID, "unknown-det");
        assert!(HomeTestSeal::from_json(&bad_det).is_err());
        let bad_sha = seal_json.replace(&seal.recording_sha256, "not-a-sha256");
        assert!(HomeTestSeal::from_json(&bad_sha).is_err());

        // Out-of-range alarm shares and bad receipt SHA-256 must fail.
        let bad_share = json.replace(
            &format!("\"motion_alarm_share\": {:.4}", receipt.motion_alarm_share),
            "\"motion_alarm_share\": 1.5000",
        );
        assert!(parse_and_validate_receipt(&bad_share).is_err());
        let bad_rec_sha = json.replace(&receipt.seal_sha256, "abcd");
        assert!(parse_and_validate_receipt(&bad_rec_sha).is_err());
    }
}
