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
    /// Strongest overlapping AP RSSI in dBm, if any beacon overlapped this channel.
    pub peak_rssi_dbm: Option<f32>,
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
        let mut peak: Option<f32> = None;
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
                peak = Some(peak.map_or(o.rssi_dbm, |p| p.max(o.rssi_dbm)));
            }
        }
        band_24.push(ChannelLoad {
            channel: ch,
            band: WifiBand::Band24Ghz,
            overlapping_aps: count,
            load_score: load,
            peak_rssi_dbm: peak,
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

    let mut counts_5: BTreeMap<u16, (usize, f32, Option<f32>)> = BTreeMap::new();
    for ch in STANDARD_5_NON_DFS {
        counts_5.insert(ch, (0, 0.0, None));
    }
    for o in obs.iter().filter(|o| o.band == WifiBand::Band5Ghz) {
        let entry = counts_5.entry(o.channel).or_insert((0, 0.0, None));
        entry.0 += 1;
        entry.1 += ap_weight(o.rssi_dbm);
        entry.2 = Some(entry.2.map_or(o.rssi_dbm, |p| p.max(o.rssi_dbm)));
    }
    let band_5: Vec<ChannelLoad> = counts_5
        .into_iter()
        .map(
            |(channel, (overlapping_aps, load_score, peak_rssi_dbm))| ChannelLoad {
                channel,
                band: WifiBand::Band5Ghz,
                overlapping_aps,
                load_score,
                peak_rssi_dbm,
            },
        )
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
    if width < 640 || height < 420 || width > 4_096 || height > 4_096 {
        return Err(CoreError::Render(
            "home Wi-Fi chart viewport must be within 640x420..=4096x4096 pixels".to_owned(),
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
        10.0,
        1.12,
        tokens::TEXT_PRIMARY,
        0.96,
    );
    if width >= 820 {
        let items = [
            (good, "RECOMMENDED"),
            (accent, "CROWDED"),
            (muted_bar, "MODERATE"),
        ];
        let mut lx = width as f32 - 285.0;
        for (col, label) in items {
            fb.fill_rect(lx as i32, 16, 10, 10, col);
            fb.draw_text_aa(lx + 14.0, 16.0, label, 7.6, 1.0, tokens::TEXT_MUTED, 0.92);
            lx += label.len() as f32 * 5.6 + 28.0;
        }
    }

    let panel_h = (height as i32 - 144) / 2;
    draw_band_bars(
        &mut fb,
        "2.4 GHZ OVERLAPPING CHANNEL CONGESTION  (UNDERLINED = NON-OVERLAPPING 1 / 6 / 11)",
        &report.band_24,
        report.best_24_channel,
        true,
        24,
        62,
        width as i32 - 48,
        panel_h,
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
        false,
        24,
        82 + panel_h,
        width as i32 - 48,
        panel_h,
        good,
        muted_bar,
        accent,
        border,
    );

    fb.fill_rect(0, height as i32 - 30, width as i32, 30, tokens::BAR_BG);
    fb.hline(0, width as i32 - 1, height as i32 - 30, border);
    let strongest = report.strongest_ap.as_ref().map_or_else(
        || "NO AP DETECTED".to_owned(),
        |(id, band, ch, rssi)| format!("STRONGEST: {id} ({} CH {ch}, {rssi:.0} dBm)", band.label()),
    );
    fb.draw_text_aa(
        18.0,
        height as f32 - 19.0,
        &format!("SCAN LIST BEACONS ONLY (APPROX) · NO AIRTIME / MICROWAVE DATA · {strongest}"),
        7.8,
        1.03,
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
    mark_non_overlap: bool,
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
        8.6,
        1.08,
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
    let slot_w = (w - 40) / channels.len() as i32;
    let max_bar_h = (h - 76).max(16);
    let base_y = y + h - 28;
    let grid_col = Rgb8::new(0x1C, 0x25, 0x33);
    for frac in [0.25_f32, 0.50, 0.75, 1.0] {
        let gy = base_y - (frac * max_bar_h as f32).round() as i32;
        fb.hline(x + 14, x + w - 14, gy, grid_col);
    }
    fb.hline(x + 14, x + w - 14, base_y, border);

    for (i, c) in channels.iter().enumerate() {
        let bx = x + 20 + i as i32 * slot_w + 5;
        let bw = (slot_w - 10).max(8);
        let bh = ((c.load_score / max_load) * max_bar_h as f32)
            .round()
            .max(if c.overlapping_aps > 0 { 5.0 } else { 2.0 }) as i32;
        let col = if c.channel == best_ch {
            good
        } else if c.load_score > max_load * 0.65 {
            accent
        } else {
            bar_col
        };
        fb.fill_rect(bx, base_y - bh, bw, bh, col);
        if c.overlapping_aps > 0 {
            let ap_lbl = format!("{} AP", c.overlapping_aps);
            fb.draw_text_aa(
                (bx + bw / 2 - 12).max(x + 4) as f32,
                (base_y - bh - 22).max(y + 24) as f32,
                &ap_lbl,
                7.2,
                1.0,
                tokens::TEXT_PRIMARY,
                0.92,
            );
            if let Some(peak) = c.peak_rssi_dbm {
                fb.draw_text_aa(
                    (bx + bw / 2 - 15).max(x + 4) as f32,
                    (base_y - bh - 12).max(y + 34) as f32,
                    &format!("{peak:.0}dB"),
                    6.8,
                    1.0,
                    tokens::TEXT_MUTED,
                    0.88,
                );
            }
        }
        let is_std = mark_non_overlap && STANDARD_24_NON_OVERLAP.contains(&c.channel);
        let ch_lbl = format!("{}", c.channel);
        fb.draw_text_aa(
            (bx + bw / 2 - if ch_lbl.len() > 2 { 10 } else { 7 }) as f32,
            (base_y + 7) as f32,
            &ch_lbl,
            8.4,
            1.0,
            if c.channel == best_ch {
                good
            } else if is_std {
                tokens::TEXT_PRIMARY
            } else {
                tokens::TEXT_MUTED
            },
            0.94,
        );
        if is_std {
            fb.hline(bx + 2, bx + bw - 2, base_y + 21, good);
        }
    }
}

/// One measured Wi-Fi signal point on a home floorplan (survey CSV row).
#[derive(Debug, Clone, PartialEq)]
pub struct WifiMapPoint {
    /// X coordinate in meters (room-centered frame).
    pub x_m: f32,
    /// Y coordinate in meters.
    pub y_m: f32,
    /// Measured AP RSSI in dBm (approximate, scan list only).
    pub rssi_dbm: f32,
    /// Optional human-readable label (e.g., `"Couch"`, `"Desk"`).
    pub label: Option<String>,
}

/// Room-level Wi-Fi signal health summary aggregated strictly from measured survey spots.
#[derive(Debug, Clone, PartialEq)]
pub struct RoomWifiHealth {
    /// Floorplan zone name.
    pub zone: String,
    /// `true` if outside the interior floorplan ring.
    pub outside_ring: bool,
    /// Number of measured survey points inside this zone.
    pub sample_count: usize,
    /// Median measured RSSI in dBm (`None` when unmeasured).
    pub median_rssi_dbm: Option<f32>,
    /// Weakest measured RSSI in dBm (`None` when unmeasured).
    pub min_rssi_dbm: Option<f32>,
    /// Honest categorical label: `"STRONG"`, `"FAIR"`, `"WEAK"`, or `"UNMEASURED"`.
    pub status: &'static str,
}

/// Parse a walk-around home Wi-Fi survey CSV (`x_m,y_m,rssi_dbm[,label]`).
pub fn parse_wifi_survey_csv(text: &str) -> Result<Vec<WifiMapPoint>, CoreError> {
    let mut pts = Vec::new();
    for (lineno, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split(',').map(str::trim).collect();
        if cols.len() < 3 {
            return Err(CoreError::Format(format!(
                "Wi-Fi survey line {} needs x_m,y_m,rssi_dbm",
                lineno + 1
            )));
        }
        if lineno <= 2 && (cols[0].eq_ignore_ascii_case("x_m") || cols[0].eq_ignore_ascii_case("x"))
        {
            continue;
        }
        let x_m: f32 = cols[0]
            .parse()
            .map_err(|_| CoreError::Format(format!("invalid x_m on line {}", lineno + 1)))?;
        let y_m: f32 = cols[1]
            .parse()
            .map_err(|_| CoreError::Format(format!("invalid y_m on line {}", lineno + 1)))?;
        let rssi_dbm: f32 = cols[2]
            .parse()
            .map_err(|_| CoreError::Format(format!("invalid rssi_dbm on line {}", lineno + 1)))?;
        if !x_m.is_finite()
            || !y_m.is_finite()
            || !rssi_dbm.is_finite()
            || x_m.abs() > 50.0
            || y_m.abs() > 50.0
            || !(-110.0..=-10.0).contains(&rssi_dbm)
        {
            return Err(CoreError::Format(format!(
                "Wi-Fi survey values out of bounds on line {}",
                lineno + 1
            )));
        }
        let label = cols
            .get(3)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().filter(|c| !c.is_control()).take(20).collect());
        pts.push(WifiMapPoint {
            x_m,
            y_m,
            rssi_dbm,
            label,
        });
        if pts.len() > 10_000 {
            return Err(CoreError::Format(
                "Wi-Fi survey exceeds 10,000 measurement rows".to_owned(),
            ));
        }
    }
    if pts.is_empty() {
        return Err(CoreError::Format(
            "Wi-Fi survey CSV contained no valid rows".to_owned(),
        ));
    }
    Ok(pts)
}

/// Deterministic synthetic home Wi-Fi dead-zone survey (Dining intentionally left unmeasured).
#[must_use]
pub fn synthetic_home_wifi_survey(fp: &crate::home_map::HomeFloorplan) -> Vec<WifiMapPoint> {
    let sx = fp.room.width_m / 8.0;
    let sy = fp.room.depth_m / 6.0;
    let pt = |x: f32, y: f32, rssi: f32, lbl: &str| WifiMapPoint {
        x_m: x * sx,
        y_m: y * sy,
        rssi_dbm: rssi,
        label: Some(lbl.to_owned()),
    };
    vec![
        pt(-3.1, -2.0, -47.0, "Router"),
        pt(-2.2, -1.3, -53.0, "Sofa"),
        pt(-1.3, -2.1, -55.0, "TV"),
        pt(-0.2, 0.3, -62.0, "Hall"),
        pt(0.7, 0.9, -65.0, "Stairs"),
        pt(0.3, 2.2, -68.0, "Window"),
        pt(2.4, -2.0, -64.0, "Counter"),
        pt(3.1, -0.8, -69.0, "Fridge"),
        pt(-2.0, 1.4, -77.0, "Bed"),
        pt(-3.2, 2.1, -83.0, "Corner"),
    ]
}

/// Aggregate room-by-room Wi-Fi health from measured survey spots without guessing empty rooms.
#[must_use]
pub fn analyze_room_wifi_health(
    fp: &crate::home_map::HomeFloorplan,
    pts: &[WifiMapPoint],
) -> Vec<RoomWifiHealth> {
    fp.zones
        .iter()
        .map(|z| {
            let mut vals: Vec<f32> = pts
                .iter()
                .filter(|p| z.contains(p.x_m, p.y_m))
                .map(|p| p.rssi_dbm)
                .collect();
            if vals.is_empty() {
                return RoomWifiHealth {
                    zone: z.name.clone(),
                    outside_ring: z.outside_ring,
                    sample_count: 0,
                    median_rssi_dbm: None,
                    min_rssi_dbm: None,
                    status: "UNMEASURED",
                };
            }
            vals.sort_by(f32::total_cmp);
            let min_rssi = vals[0];
            let med = if vals.len().is_multiple_of(2) {
                0.5 * (vals[vals.len() / 2 - 1] + vals[vals.len() / 2])
            } else {
                vals[vals.len() / 2]
            };
            let status = if med >= -60.0 {
                "STRONG"
            } else if med >= -75.0 {
                "FAIR"
            } else {
                "WEAK"
            };
            RoomWifiHealth {
                zone: z.name.clone(),
                outside_ring: z.outside_ring,
                sample_count: vals.len(),
                median_rssi_dbm: Some(med),
                min_rssi_dbm: Some(min_rssi),
                status,
            }
        })
        .collect()
}

/// Format plain-English room-by-room Wi-Fi dead-zone report.
#[must_use]
pub fn format_room_wifi_health(health: &[RoomWifiHealth]) -> String {
    let mut out = String::from("SEEFI HOME WI-FI DEAD-ZONE SUMMARY\n");
    for r in health {
        let safe_zone = crate::error::printable(&r.zone);
        if let (Some(med), Some(min)) = (r.median_rssi_dbm, r.min_rssi_dbm) {
            let _ = writeln!(
                out,
                "  {safe_zone:<22} {:<10} med {:>5.1} dBm  min {:>5.1} dBm  ({} spot(s))",
                r.status, med, min, r.sample_count
            );
        } else {
            let _ = writeln!(
                out,
                "  {safe_zone:<22} UNMEASURED (0 spots; no estimate fabricated)"
            );
        }
    }
    out.push_str(
        "  Note: halos stay within 1.25 m of measured spots; unmeasured rooms stay blank.\n",
    );
    out
}

/// Serialize room-by-room Wi-Fi health to JSON.
#[must_use]
pub fn room_wifi_health_json(health: &[RoomWifiHealth]) -> String {
    let mut s = String::from("[");
    for (i, r) in health.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        let med = r
            .median_rssi_dbm
            .map_or_else(|| "null".to_owned(), |v| format!("{v:.1}"));
        let min = r
            .min_rssi_dbm
            .map_or_else(|| "null".to_owned(), |v| format!("{v:.1}"));
        let mut esc = String::with_capacity(r.zone.len());
        for c in r.zone.chars() {
            match c {
                '\\' => esc.push_str("\\\\"),
                '"' => esc.push_str("\\\""),
                c if c.is_control() => {}
                c => esc.push(c),
            }
        }
        let _ = write!(
            s,
            "{{\"zone\":\"{esc}\",\"outside_ring\":{},\"samples\":{},\"median_rssi_dbm\":{med},\"min_rssi_dbm\":{min},\"status\":\"{}\"}}",
            r.outside_ring, r.sample_count, r.status
        );
    }
    s.push(']');
    s
}

/// Render an honest room-by-room Wi-Fi dead-zone floorplan PNG with localized `<= 1.25 m` halos
/// around measured spots and a right-hand `ROOM WI-FI HEALTH` sidebar (when `width >= 1000`).
pub fn render_home_wifi_map_png(
    fp: &crate::home_map::HomeFloorplan,
    pts: &[WifiMapPoint],
    health: &[RoomWifiHealth],
    width: u32,
    height: u32,
    palette: PaletteKind,
    source: crate::provenance::SourceKind,
) -> Result<Vec<u8>, CoreError> {
    if width < 640 || height < 420 || width > 4_096 || height > 4_096 {
        return Err(CoreError::Render(
            "home Wi-Fi map viewport must be within 640x420..=4096x4096 pixels".to_owned(),
        ));
    }
    let mut fb = FrameBuffer::new(width, height, tokens::CHASSIS);
    let sidebar_w = if width >= 1000 { 340u32 } else { 0u32 };
    let map_w = width - sidebar_w;
    let b = crate::home_map::home_map_plot_bounds(fp, map_w, height);
    let border = Rgb8::new(0x36, 0x45, 0x5A);
    let grid_col = Rgb8::new(0x1E, 0x27, 0x34);
    let wall_col = Rgb8::new(0xC8, 0xC2, 0xB4);
    let good = match palette {
        PaletteKind::RadioLight => Rgb8::new(0x4D, 0xD0, 0x8A),
        PaletteKind::Mono => Rgb8::new(0xE4, 0xE4, 0xE4),
    };
    let fair = match palette {
        PaletteKind::RadioLight => tokens::AMBER_ACCENT,
        PaletteKind::Mono => Rgb8::new(0xA6, 0xA6, 0xA6),
    };
    let weak = match palette {
        PaletteKind::RadioLight => Rgb8::new(0xE0, 0x62, 0x62),
        PaletteKind::Mono => Rgb8::new(0x64, 0x64, 0x64),
    };
    let color_for_rssi = |rssi: f32| {
        if rssi >= -60.0 {
            good
        } else if rssi >= -75.0 {
            fair
        } else {
            weak
        }
    };

    fb.fill_rect(b.x, b.y, b.w, b.h, Rgb8::new(0x0C, 0x11, 0x19));
    fb.stroke_rect(b.x - 1, b.y - 1, b.w + 2, b.h + 2, border);

    let hx = fp.room.width_m * 0.5;
    let hy = fp.room.depth_m * 0.5;
    for gx in (-hx).floor() as i32..=hx.ceil() as i32 {
        let (px, _) = b.to_px(gx as f32, 0.0);
        let pi = px.round() as i32;
        if pi > b.x && pi < b.x + b.w {
            fb.vline(pi, b.y, b.y + b.h - 1, grid_col);
        }
    }
    for gy in (-hy).floor() as i32..=hy.ceil() as i32 {
        let (_, py) = b.to_px(0.0, gy as f32);
        let pi = py.round() as i32;
        if pi > b.y && pi < b.y + b.h {
            fb.hline(b.x, b.x + b.w - 1, pi, grid_col);
        }
    }

    // Localized IDW halos strictly within 1.25 m of measured survey points (zero global extrapolation).
    const RADIUS_M: f32 = 1.25;
    let step = 4i32;
    let mut py = b.y;
    while py < b.y + b.h {
        let mut px = b.x;
        while px < b.x + b.w {
            if let Some((xm, ym)) = b.to_room_xy(px as f32 + 2.0, py as f32 + 2.0) {
                let mut w_sum = 0.0_f32;
                let mut rssi_sum = 0.0_f32;
                let mut min_d = f32::INFINITY;
                for p in pts {
                    let d = (xm - p.x_m).hypot(ym - p.y_m);
                    if d <= RADIUS_M {
                        let w = 1.0 / (d * d + 0.08);
                        w_sum += w;
                        rssi_sum += w * p.rssi_dbm;
                        min_d = min_d.min(d);
                    }
                }
                if w_sum > 0.0 && min_d <= RADIUS_M {
                    let est = rssi_sum / w_sum;
                    let fade = (1.0 - min_d / RADIUS_M).clamp(0.0, 1.0);
                    let alpha = fade * fade * 0.56;
                    fb.fill_rect_alpha(px, py, step, step, color_for_rssi(est), alpha);
                }
            }
            px += step;
        }
        py += step;
    }

    // Zones (blind spots hatched, zero-sample interior rooms marked UNMEASURED).
    for z in &fp.zones {
        let (p0x, p0y) = b.to_px(z.x_min, z.y_max);
        let (p1x, p1y) = b.to_px(z.x_max, z.y_min);
        let (x0, y0) = (p0x.round() as i32, p0y.round() as i32);
        let (rw, rh) = (
            (p1x - p0x).round().max(1.0) as i32,
            (p1y - p0y).round().max(1.0) as i32,
        );
        if z.outside_ring {
            fb.fill_rect_alpha(x0, y0, rw, rh, Rgb8::new(0x1E, 0x22, 0x2A), 0.55);
            let mut sx = -rh;
            while sx < rw {
                let t_min = 0.max(-sx);
                let t_max = (rh - 1).min((rw - 1) - sx);
                if t_min < t_max {
                    fb.draw_line_aa(
                        (x0 + sx + t_min) as f32,
                        (y0 + t_min) as f32,
                        (x0 + sx + t_max) as f32,
                        (y0 + t_max) as f32,
                        1.0,
                        Rgb8::new(0x5A, 0x64, 0x76),
                        0.6,
                    );
                }
                sx += 10;
            }
        }
        fb.stroke_rect(x0, y0, rw, rh, Rgb8::new(0x2F, 0x3C, 0x4E));
        if z.outside_ring {
            let (cx, cy) = z.center();
            let (lx, ly) = b.to_px(cx, cy);
            let est_w = z.name.len() as f32 * 5.0;
            fb.draw_text_aa(
                (lx - est_w * 0.5).max(b.x as f32 + 4.0),
                (ly - 4.0).clamp(b.y as f32 + 6.0, (b.y + b.h - 18) as f32),
                &z.name,
                8.2,
                1.02,
                tokens::TEXT_PRIMARY,
                0.86,
            );
        } else {
            let label = z.name.to_uppercase();
            fb.draw_text_aa(
                (x0 + 8).max(b.x + 4) as f32,
                (y0 + 8).max(b.y + 4) as f32,
                &label,
                7.6,
                1.04,
                Rgb8::new(0x9A, 0xA8, 0xBC),
                0.9,
            );
            let unmeasured = health
                .iter()
                .any(|h| h.zone == z.name && h.sample_count == 0);
            if unmeasured {
                let (cx, cy) = z.center();
                let (lx, ly) = b.to_px(cx, cy);
                fb.draw_text_aa(
                    (lx - 28.0).max(b.x as f32 + 4.0),
                    (ly - 4.0).clamp(b.y as f32 + 16.0, (b.y + b.h - 16) as f32),
                    "UNMEASURED",
                    7.4,
                    1.02,
                    tokens::TEXT_MUTED,
                    0.85,
                );
            }
        }
    }

    // Outer room boundary & interior walls.
    let (rx0, ry0) = b.to_px(-hx, hy);
    let (rx1, ry1) = b.to_px(hx, -hy);
    fb.stroke_rect(
        rx0.round() as i32,
        ry0.round() as i32,
        (rx1 - rx0).round().max(1.0) as i32,
        (ry1 - ry0).round().max(1.0) as i32,
        wall_col,
    );
    for w in &fp.walls {
        let (x0, y0) = b.to_px(w.x1, w.y1);
        let (x1, y1) = b.to_px(w.x2, w.y2);
        fb.draw_line_aa(x0, y0, x1, y1, 2.5, wall_col, 0.92);
    }

    // Survey measurement markers and compact dBm labels.
    for p in pts {
        let (px, py) = b.to_px(p.x_m, p.y_m);
        let col = color_for_rssi(p.rssi_dbm);
        fb.fill_circle_aa(px, py, 5.2, col, 0.98);
        fb.draw_circle_ring_aa(px, py, 6.2, 1.1, Rgb8::new(0x0B, 0x0F, 0x16), 0.9);
        let tag = format!("{:.0}", p.rssi_dbm);
        fb.fill_rounded_rect_aa(
            (px + 7.0) as i32,
            (py - 8.0) as i32,
            (tag.len() as i32 * 6) + 6,
            13,
            3.0,
            Rgb8::new(0x0B, 0x11, 0x1A),
            0.85,
            Some((col, 0.65)),
        );
        fb.draw_text_aa(
            px + 10.0,
            py - 5.0,
            &tag,
            7.2,
            1.0,
            tokens::TEXT_PRIMARY,
            0.96,
        );
    }

    // 1.0 m scale bar (bottom-left).
    let bar_px = b.scale.clamp(24.0, 140.0);
    let meters = bar_px / b.scale.max(1.0);
    let sbx = (b.x + 12) as f32;
    let sby = (b.y + b.h - 11) as f32;
    fb.draw_line_aa(sbx, sby, sbx + bar_px, sby, 1.5, wall_col, 0.9);
    fb.draw_line_aa(sbx, sby - 4.0, sbx, sby + 2.0, 1.2, wall_col, 0.9);
    fb.draw_line_aa(
        sbx + bar_px,
        sby - 4.0,
        sbx + bar_px,
        sby + 2.0,
        1.2,
        wall_col,
        0.9,
    );
    fb.draw_text_aa(
        sbx + bar_px + 6.0,
        sby - 5.0,
        &format!("{meters:.1} m"),
        7.5,
        1.0,
        tokens::TEXT_MUTED,
        0.92,
    );

    // Header & footer chrome.
    fb.fill_rect(0, 0, width as i32, 38, tokens::BAR_BG);
    fb.hline(0, width as i32 - 1, 38, border);
    let badge = source.badge();
    let badge_w = (badge.len() as i32 * 7 + 16).max(66);
    fb.fill_rounded_rect_aa(
        12,
        9,
        badge_w,
        20,
        4.0,
        Rgb8::new(0x28, 0x22, 0x17),
        0.95,
        Some((fair, 0.85)),
    );
    fb.draw_text_aa(20.0, 14.5, badge, 8.6, 1.15, fair, 0.98);
    fb.draw_text_aa(
        (20 + badge_w) as f32,
        14.0,
        &format!(
            "HOME WI-FI DEAD-ZONE MAP · {} · {} MEASURED SPOTS",
            fp.name.to_uppercase(),
            pts.len()
        ),
        9.2,
        1.08,
        tokens::TEXT_PRIMARY,
        0.96,
    );

    if sidebar_w > 0 {
        let sx = map_w as i32;
        let sw = sidebar_w as i32;
        fb.fill_rect(sx, 39, sw, height as i32 - 67, Rgb8::new(0x0E, 0x13, 0x1B));
        fb.vline(sx, 39, height as i32 - 29, border);
        fb.draw_text_aa(
            (sx + 14) as f32,
            52.0,
            "ROOM WI-FI HEALTH",
            9.0,
            1.08,
            tokens::TEXT_PRIMARY,
            0.96,
        );
        fb.draw_text_aa(
            (sx + 14) as f32,
            68.0,
            "STRONG >=-60 · FAIR -75..-60 · WEAK <-75",
            7.2,
            1.0,
            tokens::TEXT_MUTED,
            0.88,
        );
        fb.hline(sx + 12, sx + sw - 12, 82, Rgb8::new(0x25, 0x31, 0x42));
        let mut cy = 96.0_f32;
        for r in health {
            if cy > height as f32 - 60.0 {
                break;
            }
            let badge_col = match r.status {
                "STRONG" => good,
                "FAIR" => fair,
                "WEAK" => weak,
                _ => Rgb8::new(0x6E, 0x76, 0x86),
            };
            fb.fill_rounded_rect_aa(
                sx + 14,
                cy as i32,
                74,
                16,
                3.0,
                Rgb8::new(0x16, 0x1C, 0x26),
                0.95,
                Some((badge_col, 0.72)),
            );
            fb.draw_text_aa(
                (sx + 20) as f32,
                cy + 4.0,
                r.status,
                6.8,
                1.0,
                badge_col,
                0.96,
            );
            let zname: String = r.zone.chars().take(24).collect();
            fb.draw_text_aa(
                (sx + 96) as f32,
                cy + 3.0,
                &zname,
                8.0,
                1.02,
                tokens::TEXT_PRIMARY,
                0.92,
            );
            let detail = r.median_rssi_dbm.map_or_else(
                || "0 spots (not estimated)".to_owned(),
                |m| format!("med {m:.0} dBm · {} spot(s)", r.sample_count),
            );
            fb.draw_text_aa(
                (sx + 96) as f32,
                cy + 16.0,
                &detail,
                7.2,
                1.0,
                tokens::TEXT_MUTED,
                0.86,
            );
            cy += 38.0;
        }
    }

    fb.fill_rect(0, height as i32 - 28, width as i32, 28, tokens::BAR_BG);
    fb.hline(0, width as i32 - 1, height as i32 - 28, border);
    fb.draw_text_aa(
        14.0,
        height as f32 - 18.0,
        "MEASURED SPOTS ONLY (<= 1.25 M RADIUS) · UNMEASURED ROOMS NEVER GUESSED · BEACONS ONLY",
        7.8,
        1.02,
        tokens::TEXT_MUTED,
        0.9,
    );
    Ok(fb.to_png_bytes())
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

        // Backslash, quote, and ANSI escape inside zone name produce valid JSON & safe terminal output.
        let tricky = vec![RoomWifiHealth {
            zone: "Den\\A \"1\"\x1b[31m".to_owned(),
            outside_ring: false,
            sample_count: 1,
            median_rssi_dbm: Some(-58.0),
            min_rssi_dbm: Some(-58.0),
            status: "STRONG",
        }];
        let js = room_wifi_health_json(&tricky);
        assert!(crate::json::Json::parse(&js).is_ok(), "invalid JSON: {js}");
        let formatted = format_room_wifi_health(&tricky);
        assert!(!formatted.contains('\x1b'));
    }

    #[test]
    fn parses_wifi_survey_honors_unmeasured_rooms_and_renders_map() {
        let csv = "# home survey\nx_m,y_m,rssi_dbm,label\n-2.5,-1.5,-50,Router\n-2.1,1.6,-80,Bed\n";
        let pts = parse_wifi_survey_csv(csv).unwrap();
        assert_eq!(pts.len(), 2);
        let fp = crate::home_map::HomePreset::RanchHome.floorplan();
        let health = analyze_room_wifi_health(&fp, &pts);
        assert!(
            health
                .iter()
                .any(|h| h.zone == "Living Room" && h.status == "STRONG")
        );
        assert!(
            health
                .iter()
                .any(|h| h.zone == "Bedroom" && h.status == "WEAK")
        );
        assert!(
            health
                .iter()
                .any(|h| h.zone == "Dining" && h.status == "UNMEASURED")
        );
        assert!(room_wifi_health_json(&health).contains("UNMEASURED"));
        let png = render_home_wifi_map_png(
            &fp,
            &synthetic_home_wifi_survey(&fp),
            &analyze_room_wifi_health(&fp, &synthetic_home_wifi_survey(&fp)),
            1280,
            720,
            PaletteKind::RadioLight,
            crate::provenance::SourceKind::Synthetic,
        )
        .unwrap();
        assert_eq!(&png[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);

        // Backslash, quote, and ANSI escape inside zone name produce valid JSON & safe terminal output.
        let tricky = vec![RoomWifiHealth {
            zone: "Den\\A \"1\"\x1b[31m".to_owned(),
            outside_ring: false,
            sample_count: 1,
            median_rssi_dbm: Some(-58.0),
            min_rssi_dbm: Some(-58.0),
            status: "STRONG",
        }];
        let js = room_wifi_health_json(&tricky);
        assert!(crate::json::Json::parse(&js).is_ok(), "invalid JSON: {js}");
        let formatted = format_room_wifi_health(&tricky);
        assert!(!formatted.contains('\x1b'));
    }
}
