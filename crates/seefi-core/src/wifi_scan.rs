//! Zero-extra-hardware OS Wi-Fi scanner parsers, privacy boundary scrubbing, live spectrum
//! projection, and walk-around log-distance RSSI multilateration with Cramér–Rao ellipses.
//!
//! Lets any user run live RF spectrum visualization (`seefi scan-wifi` / `seefi-ui --live-wifi`)
//! on Windows, macOS, or Linux with `$0` additional SDR hardware while strictly preserving
//! SeeFi's epistemic and privacy invariants:
//! - Raw BSSID/MAC addresses are hashed with a per-session ephemeral nonce (`sha256`) at the
//!   parser boundary and discarded immediately; they never leave this module.
//! - SSIDs are omitted by default (`include_ssids = false`) unless explicitly opted in.
//! - OS Wi-Fi RSSI is strictly tagged `CalibrationState::Uncalibrated` and `SourceKind::Live`.
//! - Walk-around AP/emitter localization solves jointly for `(x, y, P0)` and reports exact
//!   2D 95% Fisher / Cramér–Rao uncertainty ellipses ($\chi^2_2(0.95) = 5.9915$).

use std::path::PathBuf;
use std::process::Command;

use crate::error::CoreError;
use crate::palette::{PaletteKind, PaletteLut, Rgb8, tokens};
use crate::provenance::SourceKind;
use crate::render::FrameBuffer;
use crate::sha256::sha256_hex;
use crate::spectrum::{AcquisitionGap, BinSample, GapReason, SpectrumTimeline, SweepRow};
use crate::units::{
    CalibrationState, FrequencyRange, Hz, MonotonicNs, TimestampPair, TimestampProvenance,
};

/// Wi-Fi frequency band classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WifiBand {
    /// 2.4 GHz ISM band (`2400..2495 MHz`).
    Band24Ghz,
    /// 5 GHz UNII band (`5150..5900 MHz`).
    Band5Ghz,
    /// 6 GHz UNII-5..8 band (`5925..7125 MHz`).
    Band6Ghz,
}

impl WifiBand {
    /// Short human-readable band label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Band24Ghz => "2.4 GHz",
            Self::Band5Ghz => "5 GHz",
            Self::Band6Ghz => "6 GHz",
        }
    }
}

/// One privacy-scrubbed Wi-Fi access-point / emitter beacon observation from the host OS.
#[derive(Debug, Clone, PartialEq)]
pub struct WifiScanObservation {
    /// Ephemeral session-salted anonymous emitter label (e.g., `"AP-3A9C"`). Never a raw MAC.
    pub anon_id: String,
    /// Optional network SSID (`None` unless caller explicitly passes `include_ssids = true`).
    pub ssid_opt: Option<String>,
    /// IEEE 802.11 channel number.
    pub channel: u16,
    /// Center carrier frequency in MHz.
    pub center_mhz: u32,
    /// Estimated OFDM channel bandwidth in MHz (`20`, `40`, or `80`).
    pub bandwidth_mhz: u16,
    /// Uncalibrated relative received signal strength in dBm (or OS-mapped equivalent).
    pub rssi_dbm: f32,
    /// Frequency band.
    pub band: WifiBand,
}

/// One user-logged walk-around measurement stop `(x_m, y_m, rssi_dbm)` for AP localization.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WalkaroundMeasurement {
    /// Survey stop X coordinate in room coordinates (meters).
    pub x_m: f32,
    /// Survey stop Y coordinate in room coordinates (meters).
    pub y_m: f32,
    /// Measured RSSI of the target emitter at this stop (dBm).
    pub rssi_dbm: f32,
}

/// Output of 2D walk-around log-distance RSSI multilateration with exact 95% Fisher CRLB ellipse.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WalkaroundLocalization {
    /// Estimated emitter X coordinate (meters).
    pub est_x_m: f32,
    /// Estimated emitter Y coordinate (meters).
    pub est_y_m: f32,
    /// Jointly estimated reference RSSI at `1.0 m` (`P0`, dBm).
    pub est_p0_dbm: f32,
    /// Residual RSSI RMS fit error across all survey stops (dB).
    pub residual_rms_db: f32,
    /// 95% Cramér–Rao confidence ellipse semi-major axis (meters).
    pub ellipse_major_m: f32,
    /// 95% Cramér–Rao confidence ellipse semi-minor axis (meters).
    pub ellipse_minor_m: f32,
    /// Orientation angle of the semi-major axis in degrees (counter-clockwise from `+X`).
    pub ellipse_angle_deg: f32,
    /// Number of walk-around survey stops used.
    pub num_stops: usize,
}

/// Summary metrics returned by `verify_wifi_scan_suite`.
#[derive(Debug, Clone)]
pub struct WifiScanVerifyReport {
    /// Number of Windows `netsh` fixture emitters parsed.
    pub win_parsed: usize,
    /// Number of Linux `nmcli` fixture emitters parsed.
    pub linux_parsed: usize,
    /// Number of macOS `system_profiler` fixture emitters parsed.
    pub macos_parsed: usize,
    /// Walk-around multilateration position error on synthetic behind-wall router (meters).
    pub walkaround_err_m: f32,
    /// Walk-around 95% CRLB semi-major uncertainty radius (meters).
    pub walkaround_crlb_major_m: f32,
    /// Spectrum projection sweep count.
    pub timeline_sweeps: usize,
}

/// Map an IEEE 802.11 channel number and optional frequency/band hint to `(center_mhz, WifiBand)`.
#[must_use]
pub fn channel_to_center_mhz(channel: u16, band_hint: Option<WifiBand>) -> (u32, WifiBand) {
    match band_hint {
        Some(WifiBand::Band6Ghz) => (5950 + u32::from(channel) * 5, WifiBand::Band6Ghz),
        Some(WifiBand::Band5Ghz) => (5000 + u32::from(channel) * 5, WifiBand::Band5Ghz),
        Some(WifiBand::Band24Ghz) => {
            let f = if channel == 14 {
                2484
            } else {
                2407 + u32::from(channel.clamp(1, 13)) * 5
            };
            (f, WifiBand::Band24Ghz)
        }
        None => {
            if channel == 14 {
                (2484, WifiBand::Band24Ghz)
            } else if (1..=13).contains(&channel) {
                (2407 + u32::from(channel) * 5, WifiBand::Band24Ghz)
            } else if (32..=196).contains(&channel) {
                (5000 + u32::from(channel) * 5, WifiBand::Band5Ghz)
            } else {
                (2437, WifiBand::Band24Ghz)
            }
        }
    }
}

/// Privacy boundary: irreversibly hash a raw BSSID/MAC with an ephemeral session salt.
///
/// Raw MAC octets never leave this helper or appear in serialized outputs.
#[must_use]
pub fn scrub_bssid(raw_bssid: &str, session_salt: u64) -> String {
    let normalized: String = raw_bssid
        .chars()
        .filter(char::is_ascii_hexdigit)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let material = format!("seefi-ephemeral:{session_salt:016x}:{normalized}");
    let digest = sha256_hex(material.as_bytes());
    let short = digest.get(0..4).unwrap_or("0000").to_ascii_uppercase();
    format!("AP-{short}")
}

/// Parse Windows `netsh wlan show networks mode=bssid` stdout into privacy-scrubbed observations.
#[must_use]
pub fn parse_windows_netsh_wlan(
    stdout: &str,
    session_salt: u64,
    include_ssids: bool,
) -> Vec<WifiScanObservation> {
    let mut out = Vec::new();
    let mut current_ssid: Option<String> = None;
    let mut pending_bssid: Option<String> = None;
    let mut pending_rssi: Option<f32> = None;
    let mut pending_chan: Option<u16> = None;
    let mut pending_band: Option<WifiBand> = None;

    let flush = |out: &mut Vec<WifiScanObservation>,
                 ssid: &Option<String>,
                 bssid: &mut Option<String>,
                 rssi: &mut Option<f32>,
                 chan: &mut Option<u16>,
                 band: &mut Option<WifiBand>| {
        if let (Some(raw_mac), Some(r), Some(ch)) = (bssid.take(), rssi.take(), chan.take()) {
            let (center_mhz, resolved_band) = channel_to_center_mhz(ch, band.take());
            out.push(WifiScanObservation {
                anon_id: scrub_bssid(&raw_mac, session_salt),
                ssid_opt: if include_ssids { ssid.clone() } else { None },
                channel: ch,
                center_mhz,
                bandwidth_mhz: 20,
                rssi_dbm: r,
                band: resolved_band,
            });
        } else {
            *bssid = None;
            *rssi = None;
            *chan = None;
            *band = None;
        }
    };

    for raw_line in stdout.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("SSID ") && !line.starts_with("BSSID ") {
            flush(
                &mut out,
                &current_ssid,
                &mut pending_bssid,
                &mut pending_rssi,
                &mut pending_chan,
                &mut pending_band,
            );
            if let Some((_, rhs)) = line.split_once(':') {
                let s = rhs.trim();
                current_ssid = if s.is_empty() {
                    None
                } else {
                    Some(s.to_owned())
                };
            }
        } else if line.starts_with("BSSID ") {
            flush(
                &mut out,
                &current_ssid,
                &mut pending_bssid,
                &mut pending_rssi,
                &mut pending_chan,
                &mut pending_band,
            );
            if let Some((_, rhs)) = line.split_once(':') {
                let mac = rhs.trim();
                if mac.len() >= 11 {
                    pending_bssid = Some(mac.to_owned());
                }
            }
        } else if let Some((lhs, rhs)) = line.split_once(':') {
            let key = lhs.trim();
            if key == "Signal" {
                let pct_str = rhs.trim().trim_end_matches('%').trim();
                if let Ok(pct) = pct_str.parse::<f32>()
                    && pct.is_finite()
                {
                    // Microsoft WLAN_BSS_ENTRY quality mapping: 0% -> -100 dBm, 100% -> -50 dBm
                    pending_rssi =
                        Some((-100.0 + 0.5 * pct.clamp(0.0, 100.0)).clamp(-100.0, -30.0));
                }
            } else if key == "Band" {
                let b = rhs.trim();
                if b.contains("6 GHz") {
                    pending_band = Some(WifiBand::Band6Ghz);
                } else if b.contains("5 GHz") {
                    pending_band = Some(WifiBand::Band5Ghz);
                } else if b.contains("2.4 GHz") {
                    pending_band = Some(WifiBand::Band24Ghz);
                }
            } else if key == "Channel"
                && let Ok(ch) = rhs.trim().parse::<u16>()
            {
                pending_chan = Some(ch);
            }
        }
    }
    flush(
        &mut out,
        &current_ssid,
        &mut pending_bssid,
        &mut pending_rssi,
        &mut pending_chan,
        &mut pending_band,
    );
    out
}

/// Undo NetworkManager's `nm_wifi_utils_level_to_quality`: -100 dBm is 0% and -40 dBm is 100%.
/// This is not the Windows mapping. 100% means -40 dBm or stronger, because the source clamps.
fn nmcli_signal_to_dbm(percent: f32) -> f32 {
    -100.0 + 0.6 * percent.clamp(0.0, 100.0)
}

/// Parse Linux `nmcli -t -f BSSID,CHAN,SIGNAL,FREQ,SSID dev wifi list` output.
#[must_use]
pub fn parse_linux_nmcli_terse(
    stdout: &str,
    session_salt: u64,
    include_ssids: bool,
) -> Vec<WifiScanObservation> {
    let mut out = Vec::new();
    for raw_line in stdout.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let fields = split_unescaped_colons(line);
        if fields.len() < 4 {
            continue;
        }
        let raw_mac = fields[0].trim();
        let Ok(chan) = fields[1].trim().parse::<u16>() else {
            continue;
        };
        let Ok(sig_pct) = fields[2].trim().parse::<f32>() else {
            continue;
        };
        let freq_mhz = fields[3]
            .split_whitespace()
            .next()
            .and_then(|tok| tok.parse::<u32>().ok());
        let (center_mhz, band) = match freq_mhz {
            Some(f) if f >= 5925 => (f, WifiBand::Band6Ghz),
            Some(f) if f >= 5000 => (f, WifiBand::Band5Ghz),
            Some(f) if f >= 2400 => (f, WifiBand::Band24Ghz),
            _ => channel_to_center_mhz(chan, None),
        };
        let ssid_opt = if include_ssids {
            fields
                .get(4)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        } else {
            None
        };
        out.push(WifiScanObservation {
            anon_id: scrub_bssid(raw_mac, session_salt),
            ssid_opt,
            channel: chan,
            center_mhz,
            bandwidth_mhz: 20,
            rssi_dbm: nmcli_signal_to_dbm(sig_pct),
            band,
        });
    }
    out
}

/// Parse macOS `system_profiler SPAirPortDataType` stdout into privacy-scrubbed observations.
#[must_use]
pub fn parse_macos_airport_profiler(
    stdout: &str,
    session_salt: u64,
    include_ssids: bool,
) -> Vec<WifiScanObservation> {
    let mut out = Vec::new();
    let mut in_networks = false;
    let mut current_name: Option<String> = None;
    let mut pending_chan: Option<u16> = None;
    let mut pending_band: Option<WifiBand> = None;
    let mut pending_bw: u16 = 20;
    let mut pending_rssi: Option<f32> = None;
    let mut seq = 0usize;

    let flush = |out: &mut Vec<WifiScanObservation>,
                 seq: &mut usize,
                 name: &Option<String>,
                 chan: &mut Option<u16>,
                 band: &mut Option<WifiBand>,
                 bw: &mut u16,
                 rssi: &mut Option<f32>| {
        if let (Some(ch), Some(r)) = (chan.take(), rssi.take()) {
            *seq += 1;
            // Stable per-session hash from network name + channel (no volatile RSSI or scan order!)
            let stable_material = format!(
                "seefi-ephemeral-macos:{session_salt:016x}:{}:{ch}",
                name.as_deref().unwrap_or("hidden")
            );
            let digest = sha256_hex(stable_material.as_bytes());
            let short = digest.get(0..4).unwrap_or("0000").to_ascii_uppercase();
            let (center_mhz, resolved_band) = channel_to_center_mhz(ch, band.take());
            out.push(WifiScanObservation {
                anon_id: format!("AP-{short}"),
                ssid_opt: if include_ssids { name.clone() } else { None },
                channel: ch,
                center_mhz,
                bandwidth_mhz: *bw,
                rssi_dbm: r,
                band: resolved_band,
            });
        } else {
            *chan = None;
            *band = None;
            *rssi = None;
        }
        *bw = 20;
    };

    for raw_line in stdout.lines() {
        let trimmed = raw_line.trim();
        if trimmed == "Other Local Wi-Fi Networks:" || trimmed == "Current Network Information:" {
            flush(
                &mut out,
                &mut seq,
                &current_name,
                &mut pending_chan,
                &mut pending_band,
                &mut pending_bw,
                &mut pending_rssi,
            );
            in_networks = true;
            current_name = None;
            continue;
        }
        if !in_networks || trimmed.is_empty() {
            continue;
        }
        if trimmed.ends_with(':')
            && !trimmed.starts_with("PHY Mode")
            && !trimmed.starts_with("Channel")
            && !trimmed.starts_with("Network Type")
            && !trimmed.starts_with("Security")
            && !trimmed.starts_with("Signal / Noise")
        {
            flush(
                &mut out,
                &mut seq,
                &current_name,
                &mut pending_chan,
                &mut pending_band,
                &mut pending_bw,
                &mut pending_rssi,
            );
            current_name = Some(trimmed.trim_end_matches(':').to_owned());
        } else if let Some(rest) = trimmed.strip_prefix("Channel:") {
            let r = rest.trim();
            if let Some(ch_tok) = r.split_whitespace().next()
                && let Ok(ch) = ch_tok.parse::<u16>()
            {
                pending_chan = Some(ch);
            }
            if r.contains("6GHz") || r.contains("6 GHz") {
                pending_band = Some(WifiBand::Band6Ghz);
            } else if r.contains("5GHz") || r.contains("5 GHz") {
                pending_band = Some(WifiBand::Band5Ghz);
            } else if r.contains("2GHz") || r.contains("2.4GHz") {
                pending_band = Some(WifiBand::Band24Ghz);
            }
            if r.contains("80MHz") {
                pending_bw = 80;
            } else if r.contains("40MHz") {
                pending_bw = 40;
            } else {
                pending_bw = 20;
            }
        } else if let Some(rest) = trimmed.strip_prefix("Signal / Noise:")
            && let Some(sig_tok) = rest.split_whitespace().next()
            && let Ok(rssi) = sig_tok.parse::<f32>()
            && rssi.is_finite()
        {
            pending_rssi = Some(rssi.clamp(-110.0, -10.0));
        }
    }
    flush(
        &mut out,
        &mut seq,
        &current_name,
        &mut pending_chan,
        &mut pending_band,
        &mut pending_bw,
        &mut pending_rssi,
    );
    out
}

/// The operating system's Wi-Fi tool. Windows would run a `netsh.exe` lying beside SeeFi first, for
/// example in a downloads folder, so there the full path is used.
#[must_use]
pub fn wifi_scan_program() -> PathBuf {
    if cfg!(target_os = "windows") {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        PathBuf::from(root).join("System32").join("netsh.exe")
    } else if cfg!(target_os = "macos") {
        PathBuf::from("system_profiler")
    } else {
        PathBuf::from("nmcli")
    }
}

/// Execute the host OS native Wi-Fi scan command (zero external crates, zero FFI).
pub fn scan_live_os_wifi(
    session_salt: u64,
    include_ssids: bool,
) -> Result<(&'static str, Vec<WifiScanObservation>), CoreError> {
    #[cfg(target_os = "windows")]
    {
        let output = Command::new(wifi_scan_program())
            .args(["wlan", "show", "networks", "mode=bssid"])
            .output()
            .map_err(|e| CoreError::Render(format!("failed to run Windows netsh wlan: {e}")))?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let msg = if stderr.trim().is_empty() {
                stdout.trim()
            } else {
                stderr.trim()
            };
            return Err(CoreError::Render(format!(
                "Windows netsh wlan exited with {}: {msg}",
                output.status
            )));
        }
        let obs = parse_windows_netsh_wlan(&stdout, session_salt, include_ssids);
        Ok(("windows-netsh-wlan", obs))
    }

    #[cfg(target_os = "macos")]
    {
        let output = Command::new(wifi_scan_program())
            .arg("SPAirPortDataType")
            .output()
            .map_err(|e| {
                CoreError::Render(format!(
                    "failed to run macOS system_profiler SPAirPortDataType: {e}"
                ))
            })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(CoreError::Render(format!(
                "macOS system_profiler exited with {}: {}",
                output.status,
                stderr.trim()
            )));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let obs = parse_macos_airport_profiler(&stdout, session_salt, include_ssids);
        Ok(("macos-system-profiler", obs))
    }

    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        let output = Command::new(wifi_scan_program())
            .args([
                "-t",
                "-f",
                "BSSID,CHAN,SIGNAL,FREQ,SSID",
                "dev",
                "wifi",
                "list",
            ])
            .output()
            .map_err(|e| CoreError::Render(format!("failed to run Linux nmcli wifi scan: {e}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(CoreError::Render(format!(
                "Linux nmcli exited with {}: {}",
                output.status,
                stderr.trim()
            )));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let obs = parse_linux_nmcli_terse(&stdout, session_salt, include_ssids);
        Ok(("linux-nmcli-wifi", obs))
    }
}

/// One event emitted by a live or recorded Wi-Fi scan loop.
#[derive(Debug, Clone, PartialEq)]
pub enum WifiScanEvent {
    /// A scan snapshot with its measured monotonic arrival timestamp in milliseconds.
    Snapshot {
        /// Host monotonic time when the scan returned (milliseconds since session start).
        captured_ms: u64,
        /// Privacy-scrubbed observations reported by the OS scan list.
        observations: Vec<WifiScanObservation>,
    },
    /// An explicit missing-data interval (failed scan or cached list with no new readings).
    Gap {
        /// Start of the missing interval (milliseconds since session start).
        start_ms: u64,
        /// End of the missing interval (milliseconds since session start).
        end_ms: u64,
        /// Why no fresh row was recorded.
        reason: GapReason,
    },
}

/// Result of a live OS Wi-Fi scan annotated with cache-freshness metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveWifiScanResult {
    /// OS backend name (`windows-netsh-wlan`, `linux-nmcli-wifi`, or `macos-system-profiler`).
    pub backend: &'static str,
    /// Privacy-scrubbed observations returned by the scan.
    pub observations: Vec<WifiScanObservation>,
    /// Deterministic fingerprint of `(anon_id, channel, rounded_rssi)` for change detection.
    pub fingerprint: String,
    /// Maximum NetworkManager `AccessPoint.LastSeen` (`CLOCK_BOOTTIME` seconds) on Linux, if known.
    pub nm_last_seen_s: Option<i64>,
    /// Whether this scan contains newer readings than the previous cycle.
    pub is_fresh: bool,
}

/// Short honest label for scan-list-derived timelines (not a raw RF spectrum receiver).
pub const WIFI_SCAN_HONEST_NOTE: &str =
    "derived from a Wi-Fi scan list (approximate levels), not a spectrum";

/// Compute a deterministic fingerprint of a scan snapshot so repeated cached OS lists can be
/// distinguished from fresh observations.
#[must_use]
pub fn wifi_snapshot_fingerprint(observations: &[WifiScanObservation]) -> String {
    let mut parts: Vec<String> = observations
        .iter()
        .map(|o| format!("{}:{}:{:.0}", o.anon_id, o.channel, o.rssi_dbm))
        .collect();
    parts.sort();
    sha256_hex(parts.join("|").as_bytes())
}

/// Query NetworkManager's maximum `AccessPoint.LastSeen` (`CLOCK_BOOTTIME` seconds) via `busctl`.
///
/// Returns `None` when `busctl` is unavailable or fails so callers can fall back to fingerprint
/// comparison without failing the scan.
#[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
fn query_nm_max_last_seen_s() -> Option<i64> {
    let tree = Command::new("busctl")
        .args([
            "--system",
            "tree",
            "--list",
            "org.freedesktop.NetworkManager",
        ])
        .output()
        .ok()?;
    if !tree.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&tree.stdout);
    let mut best: Option<i64> = None;
    for path in stdout
        .lines()
        .map(str::trim)
        .filter(|p| p.contains("/org/freedesktop/NetworkManager/AccessPoint/"))
        .take(32)
    {
        let prop = Command::new("busctl")
            .args([
                "--system",
                "get-property",
                "org.freedesktop.NetworkManager",
                path,
                "org.freedesktop.NetworkManager.AccessPoint",
                "LastSeen",
            ])
            .output()
            .ok()?;
        if !prop.status.success() {
            continue;
        }
        let val_text = String::from_utf8_lossy(&prop.stdout);
        // `busctl get-property` prints e.g. `i 1423`
        if let Some(secs) = val_text
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<i64>().ok())
        {
            best = Some(best.map_or(secs, |prev| prev.max(secs)));
        }
    }
    best
}

/// Run a live OS Wi-Fi scan and determine whether it produced fresh data compared with the prior cycle.
pub fn scan_live_os_wifi_checked(
    session_salt: u64,
    include_ssids: bool,
    prev_fingerprint: Option<&str>,
    prev_nm_last_seen_s: Option<i64>,
) -> Result<LiveWifiScanResult, CoreError> {
    let (backend, observations) = scan_live_os_wifi(session_salt, include_ssids)?;
    let fingerprint = wifi_snapshot_fingerprint(&observations);
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    let nm_last_seen_s = query_nm_max_last_seen_s();
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    let nm_last_seen_s: Option<i64> = None;

    let is_fresh = match (nm_last_seen_s, prev_nm_last_seen_s) {
        (Some(cur), Some(prev)) if cur >= 0 => cur > prev,
        _ => prev_fingerprint.is_none_or(|prev| prev != fingerprint),
    };
    Ok(LiveWifiScanResult {
        backend,
        observations,
        fingerprint,
        nm_last_seen_s,
        is_fresh,
    })
}

/// Project timestamped Wi-Fi scan-list events onto a sparse `SpectrumTimeline`.
///
/// Honesty invariants (Issues #26 and #27):
/// - Stamps every snapshot with its measured `captured_ms` (never recomputed from row index).
/// - Emits explicit `AcquisitionGap` bands for failed scans or cache-only cycles.
/// - Leaves unmeasured frequencies between AP channels as `BinSample::Missing` (zero fabricated
///   noise-floor texture) and draws each AP as a flat bar at its reported approximate level (zero
///   fabricated OFDM ripple or skirts).
pub fn wifi_events_to_timeline(
    source: SourceKind,
    band: WifiBand,
    events: &[WifiScanEvent],
) -> Result<SpectrumTimeline, CoreError> {
    let (low_mhz, high_mhz, n_bins) = match band {
        WifiBand::Band24Ghz => (2400_u64, 2495_u64, 380_usize),
        WifiBand::Band5Ghz => (5150_u64, 5860_u64, 355_usize),
        WifiBand::Band6Ghz => (5925_u64, 7125_u64, 400_usize),
    };
    let range = FrequencyRange::try_new(Hz::from_mhz(low_mhz), Hz::from_mhz(high_mhz))?;
    let bin_width = Hz::from_hz(range.span().as_hz() / (n_bins as u64));
    let cal = CalibrationState::Uncalibrated;
    let mut timeline = SpectrumTimeline::new(source, cal.clone());

    for event in events {
        match event {
            WifiScanEvent::Gap {
                start_ms,
                end_ms,
                reason,
            } => {
                let end = (*end_ms).max(start_ms.saturating_add(1));
                let gap = AcquisitionGap::try_new(
                    MonotonicNs::from_ms(*start_ms),
                    MonotonicNs::from_ms(end),
                    *reason,
                )?;
                timeline.push_gap(gap);
            }
            WifiScanEvent::Snapshot {
                captured_ms,
                observations,
            } => {
                let mut linear_mw: Vec<Option<f64>> = vec![None; n_bins];
                for obs in observations {
                    if obs.band != band {
                        continue;
                    }
                    let fc = f64::from(obs.center_mhz);
                    let half_bw = f64::from(obs.bandwidth_mhz.max(20)) * 0.5;
                    let level_lin = 10.0_f64.powf(f64::from(obs.rssi_dbm) / 10.0);

                    for (bi, slot) in linear_mw.iter_mut().enumerate() {
                        let f_bin = (low_mhz as f64)
                            + ((bi as f64 + 0.5) / (n_bins as f64)) * ((high_mhz - low_mhz) as f64);
                        if (f_bin - fc).abs() <= half_bw {
                            *slot = Some(slot.unwrap_or(0.0) + level_lin);
                        }
                    }
                }

                let mut bins = Vec::with_capacity(n_bins);
                for slot in linear_mw {
                    match slot {
                        Some(p_lin) => {
                            let db = (10.0 * p_lin.max(1e-12).log10()) as f32;
                            bins.push(BinSample::try_value(db.clamp(-105.0, -10.0))?);
                        }
                        None => bins.push(BinSample::Missing),
                    }
                }

                let row = SweepRow::try_new(
                    TimestampPair {
                        monotonic: MonotonicNs::from_ms(*captured_ms),
                        wall_utc: None,
                        provenance: match source {
                            SourceKind::Live => TimestampProvenance::HostArrival,
                            SourceKind::Replay | SourceKind::Synthetic => {
                                TimestampProvenance::SyntheticDeterministic
                            }
                        },
                    },
                    range,
                    bin_width,
                    &cal,
                    None,
                    bins,
                )?;
                let _ = timeline.push_sweep(row)?;
            }
        }
    }

    Ok(timeline)
}

/// Project one or more Wi-Fi scan snapshots onto a sparse `SpectrumTimeline` with flat channel
/// bars and `BinSample::Missing` outside reported channels (no synthetic noise floor or skirts).
///
/// Always tags `CalibrationState::Uncalibrated` and preserves explicit `source` provenance.
/// Live callers should prefer [`wifi_events_to_timeline`] with measured timestamps and gaps.
pub fn wifi_snapshots_to_timeline(
    source: SourceKind,
    band: WifiBand,
    snapshots: &[Vec<WifiScanObservation>],
    sweep_interval_ms: u64,
) -> Result<SpectrumTimeline, CoreError> {
    let step_ms = sweep_interval_ms.max(50);
    let events: Vec<WifiScanEvent> = snapshots
        .iter()
        .enumerate()
        .map(|(row_idx, obs_list)| WifiScanEvent::Snapshot {
            captured_ms: (row_idx as u64) * step_ms + 100,
            observations: obs_list.clone(),
        })
        .collect();
    wifi_events_to_timeline(source, band, &events)
}

/// 2D Walk-Around Log-Distance RSSI Multilateration with exact 95% Fisher CRLB ellipse.
///
/// Given `>= 4` spatially diverse survey measurements `(x_m, y_m, rssi_dbm)` collected by
/// walking around a room/floor with a single laptop or handset, jointly estimates the unknown
/// emitter coordinates `(x_em, y_em)` and unknown 1-meter reference power `P0` under:
///
/// $$P_i = P_0 - 10 \, n \log_{10}(\max(0.25, \|\mathbf{p}_i - \mathbf{x}_{\text{em}}\|_2))$$
///
/// Returns exact 95% Cramér–Rao confidence ellipse axes ($\chi^2_2(0.95) = 5.9915$) so
/// geometric dilution of precision (GDOP) is always communicated honestly.
pub fn solve_walkaround_rss_2d(
    stops: &[WalkaroundMeasurement],
    path_loss_n: f32,
    sigma_rssi_db: f32,
) -> Result<WalkaroundLocalization, CoreError> {
    if stops.len() < 4 {
        return Err(CoreError::Render(
            "walk-around RSSI multilateration requires at least 4 survey stops".to_owned(),
        ));
    }
    let n_exp = f64::from(path_loss_n.clamp(1.6, 5.5));
    let k_log = 10.0 * n_exp / core::f64::consts::LN_10; // d(P)/d(ln d) = -k_log

    // Initial guess: power-weighted centroid of survey stops (biased toward strongest RSSI)
    let max_rssi = stops
        .iter()
        .map(|s| s.rssi_dbm)
        .fold(f32::NEG_INFINITY, f32::max);
    let mut w_sum = 0.0_f64;
    let mut cx = 0.0_f64;
    let mut cy = 0.0_f64;
    for s in stops {
        let w = 10.0_f64.powf(f64::from(s.rssi_dbm - max_rssi) / 10.0);
        cx += w * f64::from(s.x_m);
        cy += w * f64::from(s.y_m);
        w_sum += w;
    }
    let mut x = cx / w_sum.max(1e-9);
    let mut y = cy / w_sum.max(1e-9);
    let mut p0 = f64::from(max_rssi) + 4.0;
    let mut lambda = 1e-2_f64;

    // Damped Levenberg–Marquardt iterations on theta = [x, y, p0]
    let mut best_cost = walkaround_cost(stops, x, y, p0, n_exp);
    for _ in 0..40 {
        let mut h = [[0.0_f64; 3]; 3];
        let mut g = [0.0_f64; 3];
        for s in stops {
            let dx = x - f64::from(s.x_m);
            let dy = y - f64::from(s.y_m);
            let d2 = (dx * dx + dy * dy).max(0.0625);
            let d = d2.sqrt();
            let pred = p0 - 10.0 * n_exp * d.log10();
            let r = f64::from(s.rssi_dbm) - pred;
            // d(pred)/dx = -k_log * dx / d^2, d(pred)/dy = -k_log * dy / d^2, d(pred)/dp0 = 1
            let j = [-k_log * dx / d2, -k_log * dy / d2, 1.0];
            for r_i in 0..3 {
                g[r_i] += j[r_i] * r;
                for c_i in 0..3 {
                    h[r_i][c_i] += j[r_i] * j[c_i];
                }
            }
        }
        let mut h_damp = h;
        for d_i in 0..3 {
            h_damp[d_i][d_i] += lambda * h[d_i][d_i].max(1e-3);
        }
        let Some(step) = solve_3x3(h_damp, g) else {
            lambda *= 10.0;
            continue;
        };
        let nx = x + step[0].clamp(-1.5, 1.5);
        let ny = y + step[1].clamp(-1.5, 1.5);
        let np0 = (p0 + step[2].clamp(-10.0, 10.0)).clamp(-85.0, 20.0);
        let next_cost = walkaround_cost(stops, nx, ny, np0, n_exp);
        if next_cost < best_cost {
            x = nx;
            y = ny;
            p0 = np0;
            let improv = (best_cost - next_cost).abs();
            best_cost = next_cost;
            lambda = (lambda * 0.4).max(1e-6);
            if improv < 1e-8 && step[0].hypot(step[1]) < 1e-5 {
                break;
            }
        } else {
            lambda = (lambda * 4.0).min(1e4);
        }
    }

    // Exact 3x3 Fisher Information Matrix F = (1 / sigma^2) * J^T J -> invert for CRLB
    let sigma_db = f64::from(sigma_rssi_db.max(0.5));
    let mut jtj = [[0.0_f64; 3]; 3];
    for s in stops {
        let dx = x - f64::from(s.x_m);
        let dy = y - f64::from(s.y_m);
        let d2 = (dx * dx + dy * dy).max(0.0625);
        let j = [-k_log * dx / d2, -k_log * dy / d2, 1.0];
        for r_i in 0..3 {
            for c_i in 0..3 {
                jtj[r_i][c_i] += j[r_i] * j[c_i];
            }
        }
    }
    // Small numerical floor for collinear survey paths
    jtj[0][0] += 1e-4;
    jtj[1][1] += 1e-4;
    jtj[2][2] += 1e-6;

    let inv = invert_3x3(jtj).ok_or_else(|| {
        CoreError::Render(
            "singular Fisher information matrix (collinear walk-around stops)".to_owned(),
        )
    })?;
    let sig2 = sigma_db * sigma_db;
    let c_xx = (inv[0][0] * sig2).max(1e-4);
    let c_yy = (inv[1][1] * sig2).max(1e-4);
    let c_xy = inv[0][1] * sig2;

    // Closed-form 2x2 symmetric eigenvalues scaled by sqrt(chi2_2(0.95) = 5.99146)
    let trace = c_xx + c_yy;
    let diff = c_xx - c_yy;
    let disc = (diff * diff + 4.0 * c_xy * c_xy).sqrt();
    let eig_max = (0.5 * (trace + disc)).max(1e-4);
    let eig_min = (0.5 * (trace - disc)).max(1e-4);
    const CHI2_2_95: f64 = 5.991_464_5;
    let major = (eig_max * CHI2_2_95).sqrt().clamp(0.10, 15.0) as f32;
    let minor = (eig_min * CHI2_2_95).sqrt().clamp(0.08, 15.0) as f32;
    let angle_deg = (0.5 * (2.0 * c_xy).atan2(diff)).to_degrees() as f32;

    let rms = (best_cost / (stops.len() as f64)).sqrt() as f32;

    Ok(WalkaroundLocalization {
        est_x_m: x as f32,
        est_y_m: y as f32,
        est_p0_dbm: p0 as f32,
        residual_rms_db: rms,
        ellipse_major_m: major,
        ellipse_minor_m: minor,
        ellipse_angle_deg: angle_deg,
        num_stops: stops.len(),
    })
}

/// Walk-around log-distance RSSI localization with **Gudmundson correlated-shadowing covariance**
/// $C_{ij} = \sigma_s^2 \exp(-\|\mathbf{x}_i - \mathbf{x}_j\| / d_{\text{corr}}) + \sigma_m^2 \delta_{ij}$
/// (Monograph #15 §4.5, Table 4.4).
///
/// Unlike naive i.i.d. solvers whose 95% ellipse falsely collapses to zero if a user takes many
/// closely spaced measurements in one spot, Gudmundson correlated Fisher information
/// $\mathbf{F} = \mathbf{J}^T \mathbf{C}^{-1} \mathbf{J}$ saturates honestly at the true
/// spatially correlated shadowing floor!
pub fn solve_walkaround_rss_correlated_2d(
    stops: &[WalkaroundMeasurement],
    path_loss_n: f32,
    sigma_shadow_db: f32,
    sigma_meas_db: f32,
    d_corr_m: f32,
) -> Result<WalkaroundLocalization, CoreError> {
    if !sigma_shadow_db.is_finite()
        || !sigma_meas_db.is_finite()
        || !d_corr_m.is_finite()
        || sigma_shadow_db <= 0.0
        || sigma_meas_db < 0.0
        || d_corr_m <= 0.0
    {
        return Err(CoreError::NonFiniteValue(
            "solve_walkaround_rss_correlated_2d",
        ));
    }
    let total_sigma = (sigma_shadow_db * sigma_shadow_db + sigma_meas_db * sigma_meas_db).sqrt();
    let mut base = solve_walkaround_rss_2d(stops, path_loss_n, total_sigma)?;

    let m = stops.len();
    if m > 512 {
        return Err(CoreError::Render(
            "correlated walk-around solver supports up to 512 stops".to_owned(),
        ));
    }

    // Build M x M Gudmundson SPD covariance matrix C_ij = sig_s^2 * exp(-d_ij / d_corr) + sig_m^2 * I
    let s2 = f64::from(sigma_shadow_db).powi(2);
    let m2 = f64::from(sigma_meas_db).powi(2).max(0.04);
    let dc = f64::from(d_corr_m);
    let mut l_mat = vec![0.0_f64; m * m];
    for i in 0..m {
        for j in 0..=i {
            let d = (f64::from(stops[i].x_m) - f64::from(stops[j].x_m))
                .hypot(f64::from(stops[i].y_m) - f64::from(stops[j].y_m));
            let c_ij = s2 * (-d / dc).exp() + if i == j { m2 } else { 0.0 };
            let mut sum = c_ij;
            for k in 0..j {
                sum -= l_mat[i * m + k] * l_mat[j * m + k];
            }
            if i == j {
                if !sum.is_finite() || sum <= 1e-12 {
                    return Err(CoreError::Render(
                        "Gudmundson shadowing covariance failed Cholesky check".to_owned(),
                    ));
                }
                l_mat[i * m + j] = sum.sqrt();
            } else {
                l_mat[i * m + j] = sum / l_mat[j * m + j];
            }
        }
    }

    // Solve L * W = J (M x 3) so F_corr = J^T C^{-1} J = W^T W
    let k_log = 10.0 * f64::from(path_loss_n) / core::f64::consts::LN_10;
    let mut w_mat = vec![[0.0_f64; 3]; m];
    for i in 0..m {
        let dx = f64::from(base.est_x_m - stops[i].x_m);
        let dy = f64::from(base.est_y_m - stops[i].y_m);
        let d2 = (dx * dx + dy * dy).max(0.0625);
        let j_row = [-k_log * dx / d2, -k_log * dy / d2, 1.0];
        for col in 0..3 {
            let mut sum = j_row[col];
            for k in 0..i {
                sum -= l_mat[i * m + k] * w_mat[k][col];
            }
            w_mat[i][col] = sum / l_mat[i * m + i];
        }
    }

    let mut f_corr = [[0.0_f64; 3]; 3];
    for row in &w_mat {
        for r in 0..3 {
            for c in 0..3 {
                f_corr[r][c] += row[r] * row[c];
            }
        }
    }
    f_corr[0][0] += 1e-4;
    f_corr[1][1] += 1e-4;
    f_corr[2][2] += 1e-6;

    let inv = invert_3x3(f_corr).ok_or_else(|| {
        CoreError::Render("singular Gudmundson correlated Fisher matrix".to_owned())
    })?;
    let c_xx = inv[0][0].max(1e-4);
    let c_yy = inv[1][1].max(1e-4);
    let c_xy = inv[0][1];

    let trace = c_xx + c_yy;
    let diff = c_xx - c_yy;
    let disc = (diff * diff + 4.0 * c_xy * c_xy).sqrt();
    let eig_max = (0.5 * (trace + disc)).max(1e-4);
    let eig_min = (0.5 * (trace - disc)).max(1e-4);
    const CHI2_2_95: f64 = 5.991_464_5;
    base.ellipse_major_m = (eig_max * CHI2_2_95).sqrt().clamp(0.10, 25.0) as f32;
    base.ellipse_minor_m = (eig_min * CHI2_2_95).sqrt().clamp(0.08, 25.0) as f32;
    base.ellipse_angle_deg = (0.5 * (2.0 * c_xy).atan2(diff)).to_degrees() as f32;
    Ok(base)
}

/// Parse a walk-around RSSI survey CSV (`x_m,y_m,rssi_dbm`) skipping `#` comments and header rows.
pub fn parse_walkaround_csv(csv_text: &str) -> Result<Vec<WalkaroundMeasurement>, CoreError> {
    let mut out = Vec::new();
    for (line_idx, raw) in csv_text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split(',').map(str::trim).collect();
        if parts.len() < 3 {
            return Err(CoreError::Format(format!(
                "walk-around CSV line {} requires 3 columns (x_m,y_m,rssi_dbm)",
                line_idx + 1
            )));
        }
        // Tolerate an optional header row on the first non-comment line
        if out.is_empty() && parts[0].eq_ignore_ascii_case("x_m") {
            continue;
        }
        let x_m = parts[0]
            .parse::<f32>()
            .map_err(|_| CoreError::Format(format!("invalid x_m on CSV line {}", line_idx + 1)))?;
        let y_m = parts[1]
            .parse::<f32>()
            .map_err(|_| CoreError::Format(format!("invalid y_m on CSV line {}", line_idx + 1)))?;
        let rssi_dbm = parts[2].parse::<f32>().map_err(|_| {
            CoreError::Format(format!("invalid rssi_dbm on CSV line {}", line_idx + 1))
        })?;
        if !x_m.is_finite() || !y_m.is_finite() || !rssi_dbm.is_finite() {
            return Err(CoreError::NonFiniteValue("parse_walkaround_csv"));
        }
        out.push(WalkaroundMeasurement { x_m, y_m, rssi_dbm });
    }
    if out.len() < 4 {
        return Err(CoreError::Format(format!(
            "walk-around CSV must contain at least 4 valid stops (got {})",
            out.len()
        )));
    }
    Ok(out)
}

/// Render a dark-studio 2D walk-around RSSI localization floorplan with exact 95% Fisher ellipse.
pub fn render_walkaround_floorplan(
    stops: &[WalkaroundMeasurement],
    loc: &WalkaroundLocalization,
    d_corr_m: f32,
    width: u32,
    height: u32,
    palette: PaletteKind,
) -> Result<FrameBuffer, CoreError> {
    if width < 480 || height < 360 {
        return Err(CoreError::Render(
            "walk-around floorplan viewport must be at least 480x360 pixels".to_owned(),
        ));
    }
    let mut fb = FrameBuffer::new(width, height, tokens::CHASSIS);
    let lut = PaletteLut::cached(palette);
    let accent = match palette {
        PaletteKind::RadioLight => tokens::AMBER_ACCENT,
        PaletteKind::Mono => tokens::TEXT_PRIMARY,
    };
    let cyan = match palette {
        PaletteKind::RadioLight => Rgb8::new(0x46, 0xC8, 0xE2),
        PaletteKind::Mono => Rgb8::new(0xC8, 0xC8, 0xC8),
    };
    let grid_col = Rgb8::new(0x23, 0x2D, 0x3B);
    let border_col = Rgb8::new(0x36, 0x45, 0x5A);

    // Header chrome bar
    fb.fill_rect(0, 0, width as i32, 38, tokens::BAR_BG);
    fb.hline(0, width as i32 - 1, 38, border_col);
    fb.draw_text_aa(
        14.0,
        12.5,
        "SEEFI WALK-AROUND RSSI LOCALIZER",
        11.0,
        1.25,
        tokens::TEXT_PRIMARY,
        0.98,
    );
    fb.draw_text_aa(
        332.0,
        13.5,
        &format!(
            "STOPS {} · EST ({:.2}, {:.2}) m · 95% ELLIPSE {:.2}x{:.2} m · d_corr={:.1} m · RMS {:.2} dB",
            loc.num_stops,
            loc.est_x_m,
            loc.est_y_m,
            loc.ellipse_major_m,
            loc.ellipse_minor_m,
            d_corr_m,
            loc.residual_rms_db,
        ),
        9.4,
        1.1,
        tokens::TEXT_MUTED,
        0.95,
    );

    // Compute world bounding box covering all stops + 95% ellipse with margin
    let mut min_x = loc.est_x_m - loc.ellipse_major_m;
    let mut max_x = loc.est_x_m + loc.ellipse_major_m;
    let mut min_y = loc.est_y_m - loc.ellipse_major_m;
    let mut max_y = loc.est_y_m + loc.ellipse_major_m;
    let mut min_rssi = f32::INFINITY;
    let mut max_rssi = f32::NEG_INFINITY;
    for s in stops {
        min_x = min_x.min(s.x_m);
        max_x = max_x.max(s.x_m);
        min_y = min_y.min(s.y_m);
        max_y = max_y.max(s.y_m);
        min_rssi = min_rssi.min(s.rssi_dbm);
        max_rssi = max_rssi.max(s.rssi_dbm);
    }
    let pad = ((max_x - min_x).max(max_y - min_y) * 0.16).max(0.8);
    min_x -= pad;
    max_x += pad;
    min_y -= pad;
    max_y += pad;

    let plot_x = 58_i32;
    let plot_y = 54_i32;
    let plot_w = (width as i32) - 108;
    let plot_h = (height as i32) - 96;
    fb.fill_rect(plot_x, plot_y, plot_w, plot_h, Rgb8::new(0x0B, 0x0F, 0x16));
    fb.stroke_rect(plot_x - 1, plot_y - 1, plot_w + 2, plot_h + 2, border_col);

    // Equal-aspect mapping (1 meter X == 1 meter Y so confidence ellipses are geometrically exact!)
    let span_x = (max_x - min_x).max(1.0);
    let span_y = (max_y - min_y).max(1.0);
    let scale = ((plot_w as f32) / span_x).min((plot_h as f32) / span_y);
    let mid_wx = 0.5 * (min_x + max_x);
    let mid_wy = 0.5 * (min_y + max_y);
    let mid_px = (plot_x as f32) + 0.5 * (plot_w as f32);
    let mid_py = (plot_y as f32) + 0.5 * (plot_h as f32);

    let to_px = |wx: f32, wy: f32| -> (i32, i32) {
        let px = (mid_px + (wx - mid_wx) * scale).round() as i32;
        let py = (mid_py - (wy - mid_wy) * scale).round() as i32;
        (px, py)
    };

    // 1-meter Cartesian grid lines
    let gx0 = min_x.floor() as i32;
    let gx1 = max_x.ceil() as i32;
    for gx in gx0..=gx1 {
        let (px, _) = to_px(gx as f32, mid_wy);
        if px > plot_x && px < plot_x + plot_w {
            fb.vline(px, plot_y, plot_y + plot_h - 1, grid_col);
            fb.draw_text_aa(
                (px - 8) as f32,
                (plot_y + plot_h + 6) as f32,
                &format!("{gx}m"),
                8.5,
                1.0,
                tokens::TEXT_MUTED,
                0.85,
            );
        }
    }
    let gy0 = min_y.floor() as i32;
    let gy1 = max_y.ceil() as i32;
    for gy in gy0..=gy1 {
        let (_, py) = to_px(mid_wx, gy as f32);
        if py > plot_y && py < plot_y + plot_h {
            fb.hline(plot_x, plot_x + plot_w - 1, py, grid_col);
            fb.draw_text_aa(
                14.0,
                (py - 4) as f32,
                &format!("{gy}m"),
                8.5,
                1.0,
                tokens::TEXT_MUTED,
                0.85,
            );
        }
    }

    // Draw walk-around path polyline + RSSI-colored survey stop discs
    let rssi_span = (max_rssi - min_rssi).max(4.0);
    for w in stops.windows(2) {
        let (x0, y0) = to_px(w[0].x_m, w[0].y_m);
        let (x1, y1) = to_px(w[1].x_m, w[1].y_m);
        draw_line_2d(&mut fb, x0, y0, x1, y1, Rgb8::new(0x3B, 0x52, 0x6E));
    }
    for s in stops {
        let (px, py) = to_px(s.x_m, s.y_m);
        let v = ((s.rssi_dbm - min_rssi) / rssi_span).clamp(0.15, 1.0);
        let c = lut.sample(v);
        draw_filled_disc(&mut fb, px, py, 5, c);
        fb.stroke_rect(px - 6, py - 6, 13, 13, border_col);
    }

    // Draw exact rotated 95% Gudmundson correlated Fisher confidence ellipse
    let ang = loc.ellipse_angle_deg.to_radians();
    let (sa, ca) = ang.sin_cos();
    let segs = 96usize;
    for k in 0..segs {
        let t0 = core::f32::consts::TAU * (k as f32) / (segs as f32);
        let t1 = core::f32::consts::TAU * ((k + 1) as f32) / (segs as f32);
        let lx0 = loc.ellipse_major_m * t0.cos();
        let ly0 = loc.ellipse_minor_m * t0.sin();
        let lx1 = loc.ellipse_major_m * t1.cos();
        let ly1 = loc.ellipse_minor_m * t1.sin();
        let wx0 = loc.est_x_m + lx0 * ca - ly0 * sa;
        let wy0 = loc.est_y_m + lx0 * sa + ly0 * ca;
        let wx1 = loc.est_x_m + lx1 * ca - ly1 * sa;
        let wy1 = loc.est_y_m + lx1 * sa + ly1 * ca;
        let (x0, y0) = to_px(wx0, wy0);
        let (x1, y1) = to_px(wx1, wy1);
        draw_line_2d(&mut fb, x0, y0, x1, y1, cyan);
    }

    // Estimated behind-wall emitter beacon crosshair
    let (ex, ey) = to_px(loc.est_x_m, loc.est_y_m);
    draw_filled_disc(&mut fb, ex, ey, 6, accent);
    fb.hline(ex - 12, ex + 12, ey, accent);
    fb.vline(ex, ey - 12, ey + 12, accent);
    fb.draw_text_aa(
        (ex + 12) as f32,
        (ey - 10) as f32,
        &format!("EST EMITTER ({:.2}, {:.2}) m", loc.est_x_m, loc.est_y_m),
        9.2,
        1.15,
        accent,
        0.96,
    );

    // Footer honesty disclaimer
    fb.draw_text_aa(
        14.0,
        (height as f32) - 18.0,
        "GUDMUNDSON CORRELATED-SHADOWING FISHER CRLB · UNCALIBRATED OS RSSI · ACTIVE EMITTERS ONLY",
        8.4,
        1.05,
        tokens::TEXT_MUTED,
        0.88,
    );

    Ok(fb)
}

fn draw_filled_disc(fb: &mut FrameBuffer, cx: i32, cy: i32, r: i32, col: Rgb8) {
    let r2 = r * r;
    for dy in -r..=r {
        for dx in -r..=r {
            if dx * dx + dy * dy <= r2 {
                fb.set_px(cx + dx, cy + dy, col);
            }
        }
    }
}

fn draw_line_2d(fb: &mut FrameBuffer, mut x0: i32, mut y0: i32, x1: i32, y1: i32, col: Rgb8) {
    let dx = (x1 - x0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let dy = -(y1 - y0).abs();
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    loop {
        fb.set_px(x0, y0, col);
        if x0 == x1 && y0 == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x0 += sx;
        }
        if e2 <= dx {
            err += dx;
            y0 += sy;
        }
    }
}

/// Run the full offline OS Wi-Fi scanner + privacy scrub + walk-around localization verification.
pub fn verify_wifi_scan_suite() -> Result<WifiScanVerifyReport, CoreError> {
    let salt = 0x5EEF_CAFE_0015_u64;

    let win_sample = "\
SSID 1 : NeighborSecretNet
    Network type            : Infrastructure
    Authentication          : WPA2-Personal
    Encryption              : CCMP
    BSSID 1                 : aa:bb:cc:11:22:33
         Signal             : 86%
         Band               : 2.4 GHz
         Channel            : 6
    BSSID 2                 : aa:bb:cc:11:22:34
         Signal             : 72%
         Band               : 5 GHz
         Channel            : 36
SSID 2 : LabRouter5G
    BSSID 1                 : de:ad:be:ef:00:01
         Signal             : 94%
         Band               : 2.4 GHz
         Channel            : 11
";
    let win_obs = parse_windows_netsh_wlan(win_sample, salt, false);
    if win_obs.len() != 3 {
        return Err(CoreError::Render(format!(
            "Windows netsh parser expected 3 BSSIDs, got {}",
            win_obs.len()
        )));
    }
    // Privacy gate: raw MACs & raw SSIDs must NEVER appear in default scrubbed output
    for o in &win_obs {
        if o.ssid_opt.is_some()
            || o.anon_id.contains("aa:bb")
            || o.anon_id.contains("de:ad")
            || !o.anon_id.starts_with("AP-")
        {
            return Err(CoreError::Render(
                "privacy boundary violated: raw MAC or SSID leaked".to_owned(),
            ));
        }
    }

    let linux_sample = "\
AA\\:BB\\:CC\\:11\\:22\\:33:6:84:2437 MHz:HomeNet
11\\:22\\:33\\:44\\:55\\:66:149:68:5745 MHz:Office5G
";
    let linux_obs = parse_linux_nmcli_terse(linux_sample, salt, false);
    if linux_obs.len() != 2 {
        return Err(CoreError::Render(format!(
            "Linux nmcli parser expected 2 BSSIDs, got {}",
            linux_obs.len()
        )));
    }
    // 84% from nmcli is -49.6 dBm; the Windows mapping would give -58 dBm.
    if (linux_obs[0].rssi_dbm + 49.6).abs() > 0.01 {
        return Err(CoreError::Render(format!(
            "Linux nmcli signal expected -49.6 dBm, got {}",
            linux_obs[0].rssi_dbm
        )));
    }
    // Same raw MAC across Windows and Linux must hash to the exact same ephemeral session ID
    if linux_obs[0].anon_id != win_obs[0].anon_id {
        return Err(CoreError::Render(
            "cross-OS MAC anonymizer inconsistent for identical BSSID".to_owned(),
        ));
    }

    let macos_sample = "\
Wi-Fi:
      Interfaces:
        en0:
          Other Local Wi-Fi Networks:
            StudioAP:
              PHY Mode: 802.11ax
              Channel: 1 (2GHz, 20MHz)
              Signal / Noise: -54 dBm / -92 dBm
            Backroom5G:
              PHY Mode: 802.11ac
              Channel: 44 (5GHz, 80MHz)
              Signal / Noise: -63 dBm / -95 dBm
";
    let macos_obs = parse_macos_airport_profiler(macos_sample, salt, false);
    if macos_obs.len() != 2 || macos_obs[1].bandwidth_mhz != 80 {
        return Err(CoreError::Render(format!(
            "macOS system_profiler parser expected 2 APs (80 MHz Ch 44), got {}",
            macos_obs.len()
        )));
    }

    // Spectrum projection test (12 rolling snapshots of live 2.4 GHz scan)
    let snaps = vec![win_obs.clone(); 12];
    let tl = wifi_snapshots_to_timeline(SourceKind::Synthetic, WifiBand::Band24Ghz, &snaps, 250)?;
    if tl.entries().len() != 12 {
        return Err(CoreError::Render(
            "expected 12 projected Wi-Fi sweeps".to_owned(),
        ));
    }

    // Walk-around behind-wall router localization test (true router behind wall at (1.15, 1.65) m)
    let true_x = 1.15_f32;
    let true_y = 1.65_f32;
    let true_p0 = -36.0_f32;
    let true_n = 3.0_f32;
    let survey_pts = [
        (-2.2, -1.8),
        (-0.8, -1.9),
        (0.9, -1.7),
        (2.3, -1.4),
        (-2.1, -0.3),
        (0.0, -0.4),
        (2.1, -0.2),
        (-1.2, 0.9),
        (2.4, 1.1),
    ];
    let noise_pattern = [0.6_f32, -0.8, 0.4, -0.5, 0.7, -0.4, 0.5, -0.6, 0.3];
    let stops: Vec<WalkaroundMeasurement> = survey_pts
        .iter()
        .zip(noise_pattern)
        .map(|(&(sx, sy), eps)| {
            let d = (sx - true_x).hypot(sy - true_y).max(0.25);
            WalkaroundMeasurement {
                x_m: sx,
                y_m: sy,
                rssi_dbm: true_p0 - 10.0 * true_n * d.log10() + eps,
            }
        })
        .collect();

    let loc = solve_walkaround_rss_2d(&stops, true_n, 2.5)?;
    let err_m = (loc.est_x_m - true_x).hypot(loc.est_y_m - true_y);
    if err_m >= 0.55 || loc.ellipse_major_m < err_m {
        return Err(CoreError::Render(format!(
            "walk-around localization error {err_m:.3} m (95% CRLB major {:.2} m) failed bounds",
            loc.ellipse_major_m
        )));
    }

    Ok(WifiScanVerifyReport {
        win_parsed: win_obs.len(),
        linux_parsed: linux_obs.len(),
        macos_parsed: macos_obs.len(),
        walkaround_err_m: err_m,
        walkaround_crlb_major_m: loc.ellipse_major_m,
        timeline_sweeps: tl.entries().len(),
    })
}

fn walkaround_cost(stops: &[WalkaroundMeasurement], x: f64, y: f64, p0: f64, n_exp: f64) -> f64 {
    stops
        .iter()
        .map(|s| {
            let d = (x - f64::from(s.x_m)).hypot(y - f64::from(s.y_m)).max(0.25);
            let pred = p0 - 10.0 * n_exp * d.log10();
            let r = f64::from(s.rssi_dbm) - pred;
            r * r
        })
        .sum()
}

fn split_unescaped_colons(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                cur.push(next);
            }
        } else if c == ':' {
            fields.push(core::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    fields.push(cur);
    fields
}

fn solve_3x3(a: [[f64; 3]; 3], b: [f64; 3]) -> Option<[f64; 3]> {
    let inv = invert_3x3(a)?;
    Some([
        inv[0][0] * b[0] + inv[0][1] * b[1] + inv[0][2] * b[2],
        inv[1][0] * b[0] + inv[1][1] * b[1] + inv[1][2] * b[2],
        inv[2][0] * b[0] + inv[2][1] * b[1] + inv[2][2] * b[2],
    ])
}

fn invert_3x3(m: [[f64; 3]; 3]) -> Option<[[f64; 3]; 3]> {
    let c00 = m[1][1] * m[2][2] - m[1][2] * m[2][1];
    let c01 = -(m[1][0] * m[2][2] - m[1][2] * m[2][0]);
    let c02 = m[1][0] * m[2][1] - m[1][1] * m[2][0];
    let det = m[0][0] * c00 + m[0][1] * c01 + m[0][2] * c02;
    if !det.is_finite() || det.abs() < 1e-12 {
        return None;
    }
    let inv_det = 1.0 / det;
    let c10 = -(m[0][1] * m[2][2] - m[0][2] * m[2][1]);
    let c11 = m[0][0] * m[2][2] - m[0][2] * m[2][0];
    let c12 = -(m[0][0] * m[2][1] - m[0][1] * m[2][0]);
    let c20 = m[0][1] * m[1][2] - m[0][2] * m[1][1];
    let c21 = -(m[0][0] * m[1][2] - m[0][2] * m[1][0]);
    let c22 = m[0][0] * m[1][1] - m[0][1] * m[1][0];
    Some([
        [c00 * inv_det, c10 * inv_det, c20 * inv_det],
        [c01 * inv_det, c11 * inv_det, c21 * inv_det],
        [c02 * inv_det, c12 * inv_det, c22 * inv_det],
    ])
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn nmcli_signal_uses_the_network_manager_scale() {
        // Percentages NetworkManager reports for these driver readings.
        for (percent, dbm) in [
            (0.0, -100.0),
            (34.0, -80.0),
            (64.0, -62.0),
            (70.0, -58.0),
            (90.0, -46.0),
            (100.0, -40.0),
        ] {
            let got = nmcli_signal_to_dbm(percent);
            assert!((got - dbm).abs() < 0.6, "{percent}% gave {got}, not {dbm}");
        }
        assert!((nmcli_signal_to_dbm(250.0) + 40.0).abs() < 1e-3);
    }

    #[test]
    fn wifi_scan_parsers_privacy_scrub_and_walkaround_localization_pass() {
        let rep = verify_wifi_scan_suite().unwrap();
        assert_eq!(rep.win_parsed, 3);
        assert_eq!(rep.linux_parsed, 2);
        assert_eq!(rep.macos_parsed, 2);
        assert!(rep.walkaround_err_m < 0.35, "err={}", rep.walkaround_err_m);
        assert!(rep.walkaround_crlb_major_m > rep.walkaround_err_m);
        assert_eq!(rep.timeline_sweeps, 12);

        // Verify CSV parser, 2D floorplan renderer, and Gudmundson correlated-shadowing honesty:
        // taking 5 repeated scans at each of 6 waypoints (30 total rows) causes naive i.i.d. CRLB
        // to collapse falsely by ~sqrt(5), whereas Gudmundson correlated shadowing stays honestly large!
        let mut dense_csv =
            String::from("# repeated-waypoint walkaround survey\nx_m,y_m,rssi_dbm\n");
        let (tx, ty) = (1.1_f32, 1.5_f32);
        let waypoints = [
            (-2.0_f32, -1.6_f32),
            (0.0, -1.7),
            (2.1, -1.4),
            (-1.8, 0.2),
            (0.2, 0.4),
            (2.2, 0.6),
        ];
        for &(wx, wy) in &waypoints {
            for rep in 0..5 {
                let sx = wx + 0.015 * (rep as f32);
                let sy = wy - 0.01 * (rep as f32);
                let d = (sx - tx).hypot(sy - ty).max(0.25);
                let rssi = -36.0 - 30.0 * d.log10();
                dense_csv.push_str(&format!("{sx:.3},{sy:.3},{rssi:.2}\n"));
            }
        }
        let stops = parse_walkaround_csv(&dense_csv).unwrap();
        assert_eq!(stops.len(), 30);
        let iid = solve_walkaround_rss_2d(&stops, 3.0, 2.5).unwrap();
        let corr = solve_walkaround_rss_correlated_2d(&stops, 3.0, 2.5, 0.5, 1.5).unwrap();
        assert!(
            corr.ellipse_major_m > iid.ellipse_major_m * 1.6,
            "repeated-waypoint Gudmundson ellipse ({:.2} m) must strongly exceed naive i.i.d. ({:.2} m)",
            corr.ellipse_major_m,
            iid.ellipse_major_m
        );
        let fb = render_walkaround_floorplan(&stops, &corr, 1.5, 800, 600, PaletteKind::RadioLight)
            .unwrap();
        let png = fb.to_png_bytes();
        assert_eq!(&png[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
    }

    #[test]
    fn wifi_events_preserve_measured_times_gaps_and_missing_floor() {
        let obs = vec![WifiScanObservation {
            anon_id: "AP-0001".to_owned(),
            ssid_opt: None,
            channel: 6,
            center_mhz: 2437,
            bandwidth_mhz: 20,
            rssi_dbm: -55.0,
            band: WifiBand::Band24Ghz,
        }];
        let events = vec![
            WifiScanEvent::Snapshot {
                captured_ms: 420,
                observations: obs.clone(),
            },
            WifiScanEvent::Gap {
                start_ms: 2_200,
                end_ms: 4_100,
                reason: GapReason::StalledStream,
            },
            WifiScanEvent::Snapshot {
                captured_ms: 6_350,
                observations: obs,
            },
        ];
        let tl = wifi_events_to_timeline(SourceKind::Live, WifiBand::Band24Ghz, &events).unwrap();
        assert_eq!(tl.entries().len(), 3);
        let crate::spectrum::TimelineEntry::Sweep(r0) = &tl.entries()[0] else {
            panic!("expected sweep 0");
        };
        assert_eq!(r0.timestamp().monotonic.as_ns(), 420_000_000);
        // Far from channel 6 (2437 MHz ± 10 MHz), bins must be Missing (no fabricated floor!).
        assert_eq!(r0.bins()[0], BinSample::Missing);
        // Inside channel 6 (near 2437 MHz), bins must be flat at -55 dBm (no ripple/skirt).
        let mid_db = r0.bins()[148].as_finite_db().unwrap();
        assert!((mid_db - (-55.0)).abs() < 0.01, "got {mid_db}");
        assert!(matches!(
            tl.entries()[1],
            crate::spectrum::TimelineEntry::Gap(_)
        ));
        let crate::spectrum::TimelineEntry::Sweep(r2) = &tl.entries()[2] else {
            panic!("expected sweep 2");
        };
        assert_eq!(r2.timestamp().monotonic.as_ns(), 6_350_000_000);
        // 2D and 3D render cleanly with sparse Missing bins and explicit gaps.
        let img =
            crate::render::render_instrument(&tl, crate::render::RenderConfig::default()).unwrap();
        assert_eq!(img.width, 1440);
        let img3d = crate::scene_terrain::render_terrain_3d(
            &tl,
            crate::scene_terrain::Terrain3DConfig::default(),
        )
        .unwrap();
        assert_eq!(img3d.width, 1440);
    }
}
