//! Everyday laptop Wi-Fi channel advisor & congestion chart renderer.
//!
//! Turns a privacy-scrubbed `WifiScanObservation` list into plain-English channel
//! recommendations for 2.4 GHz (accounting for 22 MHz overlap across channels 1–11)
//! and 5 GHz. Explicitly notes that a scan list sees Wi-Fi beacons only — not
//! airtime utilization or non-Wi-Fi interference such as microwaves.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::error::CoreError;
use crate::palette::{PaletteKind, Rgb8, tokens};
use crate::render::FrameBuffer;
use crate::wifi_scan::{WifiBand, WifiScanObservation};

/// Congestion score for one Wi-Fi channel.
#[derive(Debug, Clone, PartialEq)]
pub struct ChannelLoad {
    /// IEEE 802.11 channel number.
    pub channel: u16,
    /// Frequency band.
    pub band: WifiBand,
    /// Count of AP beacons overlapping this channel.
    pub overlapping_aps: usize,
    /// Power-weighted congestion score in relative milliwatt-equivalent units (`sum 10^((rssi+100)/20)`).
    pub load_score: f32,
}

/// Actionable home Wi-Fi channel summary built from a single scan list.
#[derive(Debug, Clone, PartialEq)]
pub struct HomeWifiReport {
    /// Total observed AP beacons across all bands.
    pub total_aps: usize,
    /// 2.4 GHz channel scores (channels 1..=11).
    pub band_24: Vec<ChannelLoad>,
    /// Recommended least-crowded non-overlapping 2.4 GHz channel (`1`, `6`, or `11`).
    pub best_24_channel: u16,
    /// 5 GHz channel scores for channels seen or standard non-DFS channels.
    pub band_5: Vec<ChannelLoad>,
    /// Recommended least-crowded 5 GHz channel among standard non-DFS choices.
    pub best_5_channel: u16,
    /// Count of weak signals (`<= -78 dBm`).
    pub weak_ap_count: usize,
    /// Strongest observed AP `(anon_id, band, channel, rssi_dbm)`.
    pub strongest_ap: Option<(String, WifiBand, u16, f32)>,
}

const STANDARD_24_NON_OVERLAP: [u16; 3] = [1, 6, 11];
const STANDARD_5_NON_DFS: [u16; 9] = [36, 40, 44, 48, 149, 153, 157, 161, 165];

/// Analyze a privacy-scrubbed scan list and recommend cleaner channels.
#[must_use]
pub fn analyze_home_wifi(obs: &[WifiScanObservation]) -> HomeWifiReport {
    let ap_weight = |rssi: f32| 10.0_f32.powf(((rssi + 100.0).clamp(0.0, 70.0)) / 20.0);

    let mut band_24 = Vec::with_capacity(11);
    for ch in 1u16..=11 {
        let mut count = 0usize;
        let mut load = 0.0_f32;
        for o in obs.iter().filter(|o| o.band == WifiBand::Band24Ghz) {
            let diff = o.channel.abs_diff(ch);
            // 802.11 2.4 GHz channels are 22 MHz wide spaced 5 MHz apart -> overlap up to ±4 channels.
            if diff <= 4 {
                let overlap = match diff {
                    0 => 1.0,
                    1 => 0.85,
                    2 => 0.55,
                    3 => 0.30,
                    _ => 0.12,
                };
                count += 1;
                load += ap_weight(o.rssi_dbm) * overlap;
            }
        }
        band_24.push(ChannelLoad {
            channel: ch,
            band: WifiBand::Band24Ghz,
            overlapping_aps: count,
            load_score: load,
        });
    }

    let best_24_channel = STANDARD_24_NON_OVERLAP
        .into_iter()
        .min_by(|a, b| {
            let la = band_24
                .iter()
                .find(|c| c.channel == *a)
                .map_or(0.0, |c| c.load_score);
            let lb = band_24
                .iter()
                .find(|c| c.channel == *b)
                .map_or(0.0, |c| c.load_score);
            la.total_cmp(&lb)
        })
        .unwrap_or(1);

    let mut counts_5: BTreeMap<u16, (usize, f32)> = BTreeMap::new();
    for ch in STANDARD_5_NON_DFS {
        counts_5.insert(ch, (0, 0.0));
    }
    for o in obs.iter().filter(|o| o.band == WifiBand::Band5Ghz) {
        let entry = counts_5.entry(o.channel).or_insert((0, 0.0));
        entry.0 += 1;
        entry.1 += ap_weight(o.rssi_dbm);
    }
    let band_5: Vec<ChannelLoad> = counts_5
        .into_iter()
        .map(|(channel, (overlapping_aps, load_score))| ChannelLoad {
            channel,
            band: WifiBand::Band5Ghz,
            overlapping_aps,
            load_score,
        })
        .collect();

    let best_5_channel = STANDARD_5_NON_DFS
        .into_iter()
        .min_by(|a, b| {
            let la = band_5
                .iter()
                .find(|c| c.channel == *a)
                .map_or(0.0, |c| c.load_score);
            let lb = band_5
                .iter()
                .find(|c| c.channel == *b)
                .map_or(0.0, |c| c.load_score);
            la.total_cmp(&lb)
        })
        .unwrap_or(36);

    let weak_ap_count = obs.iter().filter(|o| o.rssi_dbm <= -78.0).count();
    let strongest_ap = obs
        .iter()
        .max_by(|a, b| a.rssi_dbm.total_cmp(&b.rssi_dbm))
        .map(|o| (o.anon_id.clone(), o.band, o.channel, o.rssi_dbm));

    HomeWifiReport {
        total_aps: obs.len(),
        band_24,
        best_24_channel,
        band_5,
        best_5_channel,
        weak_ap_count,
        strongest_ap,
    }
}

/// Deterministic synthetic neighborhood Wi-Fi scan for demos and offline testing.
#[must_use]
pub fn synthetic_home_wifi_scan() -> Vec<WifiScanObservation> {
    let ap = |id: &str, ch: u16, band: WifiBand, rssi: f32| WifiScanObservation {
        anon_id: id.to_owned(),
        ssid_opt: None,
        channel: ch,
        center_mhz: match band {
            WifiBand::Band24Ghz => 2407 + u32::from(ch) * 5,
            WifiBand::Band5Ghz => 5000 + u32::from(ch) * 5,
            WifiBand::Band6Ghz => 5950 + u32::from(ch) * 5,
        },
        bandwidth_mhz: 20,
        rssi_dbm: rssi,
        band,
    };
    vec![
        ap("AP-1001", 6, WifiBand::Band24Ghz, -48.0),
        ap("AP-1002", 6, WifiBand::Band24Ghz, -57.0),
        ap("AP-1003", 5, WifiBand::Band24Ghz, -63.0),
        ap("AP-1004", 7, WifiBand::Band24Ghz, -66.0),
        ap("AP-1005", 1, WifiBand::Band24Ghz, -62.0),
        ap("AP-1006", 11, WifiBand::Band24Ghz, -81.0),
        ap("AP-2001", 36, WifiBand::Band5Ghz, -52.0),
        ap("AP-2002", 36, WifiBand::Band5Ghz, -64.0),
        ap("AP-2003", 44, WifiBand::Band5Ghz, -72.0),
        ap("AP-2004", 157, WifiBand::Band5Ghz, -80.0),
    ]
}

/// Format plain-English home Wi-Fi channel advice.
#[must_use]
pub fn format_home_wifi_report(report: &HomeWifiReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "SEEFI HOME WI-FI CHECK ({} AP beacon(s))",
        report.total_aps
    );
    let _ = writeln!(
        out,
        "  2.4 GHz pick: channel {} (least overlap among 1, 6, 11)",
        report.best_24_channel
    );
    let _ = writeln!(
        out,
        "  5 GHz pick:   channel {} (least crowded non-DFS channel)",
        report.best_5_channel
    );
    if let Some((ref id, band, ch, rssi)) = report.strongest_ap {
        let _ = writeln!(
            out,
            "  Strongest AP: {id} on {} ch {ch} (~{rssi:.0} dBm approx)",
            band.label()
        );
    }
    if report.weak_ap_count > 0 {
        let _ = writeln!(
            out,
            "  Weak signals: {} AP(s) at or below -78 dBm",
            report.weak_ap_count
        );
    }
    out.push_str(
        "  Note: scan lists see Wi-Fi beacons only, not airtime load or non-Wi-Fi noise like microwaves.\n",
    );
    out
}

/// Format a [`HomeWifiReport`] as JSON.
#[must_use]
pub fn home_wifi_report_json(report: &HomeWifiReport) -> String {
    format!(
        "{{\n  \"total_aps\": {},\n  \"best_24_channel\": {},\n  \"best_5_channel\": {},\n  \"weak_ap_count\": {},\n  \"note\": \"scan list beacons only; not airtime utilization or non-Wi-Fi interference\"\n}}\n",
        report.total_aps, report.best_24_channel, report.best_5_channel, report.weak_ap_count
    )
}

/// Render a clean dark-studio 2D channel congestion bar chart PNG.
pub fn render_home_wifi_png(
    report: &HomeWifiReport,
    width: u32,
    height: u32,
    palette: PaletteKind,
) -> Result<Vec<u8>, CoreError> {
    if width < 640 || height < 420 {
        return Err(CoreError::Render(
            "home Wi-Fi chart viewport must be at least 640x420 pixels".to_owned(),
        ));
    }
    let mut fb = FrameBuffer::new(width, height, tokens::CHASSIS);
    let accent = match palette {
        PaletteKind::RadioLight => tokens::AMBER_ACCENT,
        PaletteKind::Mono => tokens::TEXT_PRIMARY,
    };
    let good = match palette {
        PaletteKind::RadioLight => Rgb8::new(0x4D, 0xD0, 0x8A),
        PaletteKind::Mono => Rgb8::new(0xE0, 0xE0, 0xE0),
    };
    let muted_bar = match palette {
        PaletteKind::RadioLight => Rgb8::new(0x3D, 0x7A, 0x99),
        PaletteKind::Mono => Rgb8::new(0x88, 0x88, 0x88),
    };
    let border = Rgb8::new(0x36, 0x45, 0x5A);

    fb.fill_rect(0, 0, width as i32, 42, tokens::BAR_BG);
    fb.hline(0, width as i32 - 1, 42, border);
    fb.draw_text_aa(
        18.0,
        14.0,
        &format!(
            "SEEFI HOME WI-FI CHECK · {} BEACONS · 2.4G PICK CH {} · 5G PICK CH {}",
            report.total_aps, report.best_24_channel, report.best_5_channel
        ),
        10.5,
        1.15,
        tokens::TEXT_PRIMARY,
        0.96,
    );

    draw_band_bars(
        &mut fb,
        "2.4 GHZ OVERLAPPING CHANNEL CONGESTION",
        &report.band_24,
        report.best_24_channel,
        24,
        64,
        width as i32 - 48,
        (height as i32 - 140) / 2,
        good,
        muted_bar,
        accent,
        border,
    );
    draw_band_bars(
        &mut fb,
        "5 GHZ NON-DFS CHANNEL CROWDING",
        &report.band_5,
        report.best_5_channel,
        24,
        82 + (height as i32 - 140) / 2,
        width as i32 - 48,
        (height as i32 - 140) / 2,
        good,
        muted_bar,
        accent,
        border,
    );

    fb.draw_text_aa(
        18.0,
        height as f32 - 20.0,
        "SCAN LIST BEACONS ONLY (APPROX) · DOES NOT MEASURE AIRTIME OR MICROWAVE INTERFERENCE",
        8.2,
        1.05,
        tokens::TEXT_MUTED,
        0.9,
    );
    Ok(fb.to_png_bytes())
}

#[allow(clippy::too_many_arguments)]
fn draw_band_bars(
    fb: &mut FrameBuffer,
    title: &str,
    channels: &[ChannelLoad],
    best_ch: u16,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    good: Rgb8,
    bar_col: Rgb8,
    accent: Rgb8,
    border: Rgb8,
) {
    fb.fill_rect(x, y, w, h, Rgb8::new(0x0B, 0x0F, 0x16));
    fb.stroke_rect(x - 1, y - 1, w + 2, h + 2, border);
    fb.draw_text_aa(
        (x + 12) as f32,
        (y + 10) as f32,
        title,
        9.0,
        1.1,
        tokens::TEXT_MUTED,
        0.94,
    );
    if channels.is_empty() {
        return;
    }
    let max_load = channels
        .iter()
        .map(|c| c.load_score)
        .fold(1.0_f32, f32::max);
    let slot_w = (w - 32) / channels.len() as i32;
    let max_bar_h = (h - 58).max(16);
    let base_y = y + h - 24;
    for (i, c) in channels.iter().enumerate() {
        let bx = x + 16 + i as i32 * slot_w + 4;
        let bw = (slot_w - 8).max(6);
        let bh = ((c.load_score / max_load) * max_bar_h as f32)
            .round()
            .max(if c.overlapping_aps > 0 { 4.0 } else { 2.0 }) as i32;
        let col = if c.channel == best_ch {
            good
        } else if c.load_score > max_load * 0.65 {
            accent
        } else {
            bar_col
        };
        fb.fill_rect(bx, base_y - bh, bw, bh, col);
        fb.draw_text_aa(
            (bx + bw / 2 - 8) as f32,
            (base_y + 6) as f32,
            &format!("{}", c.channel),
            8.4,
            1.0,
            if c.channel == best_ch {
                good
            } else {
                tokens::TEXT_PRIMARY
            },
            0.94,
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn advises_least_crowded_channels_and_renders_png() {
        let obs = synthetic_home_wifi_scan();
        let report = analyze_home_wifi(&obs);
        // Channel 6 is heavily crowded, channel 11 has only one weak AP.
        assert_eq!(report.best_24_channel, 11);
        assert_ne!(report.best_5_channel, 36);
        assert!(format_home_wifi_report(&report).contains("channel 11"));
        let png = render_home_wifi_png(&report, 800, 500, PaletteKind::RadioLight).unwrap();
        assert_eq!(&png[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
    }
}
