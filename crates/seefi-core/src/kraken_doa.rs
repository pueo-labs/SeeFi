//! KrakenSDR bearing-log import and multi-station triangulation (HQ-4 input path).
//!
//! Reads the "Kraken App" CSV rows that the vendor's `krakensdr_doa` software writes. Those rows
//! contain computed bearings, not I/Q. Array calibration, phase coherence and bearing accuracy
//! still have to be established on the bench; this module cannot vouch for them.

use std::collections::BTreeMap;

use crate::error::CoreError;
use crate::localize::{DfBearingObservation, PassiveGeoFix2D, solve_bearing_triangulation_2d};

const EARTH_RADIUS_M: f64 = 6_371_008.8;

/// One bearing report.
#[derive(Debug, Clone, PartialEq)]
pub struct KrakenBearing {
    /// Report time in Unix milliseconds.
    pub unix_ms: u64,
    /// Bearing clockwise from true north, in degrees `[0, 360)`.
    pub true_bearing_deg: f64,
    /// Tuned frequency in Hz.
    pub freq_hz: u64,
    /// Station name.
    pub station_id: String,
    /// Station latitude in degrees.
    pub lat_deg: f64,
    /// Station longitude in degrees.
    pub lon_deg: f64,
}

/// Parse one log row.
///
/// Columns: time, bearing, confidence, power, frequency, array type, latency, station, latitude,
/// longitude, heading, heading, ... The bearing is relative to the array, so the station heading
/// is added. A linear array cannot tell front from back, so its rows are rejected.
pub fn parse_kraken_row(line: &str) -> Result<KrakenBearing, CoreError> {
    let f: Vec<&str> = line.split(',').map(str::trim).collect();
    let bad = |what: &str| CoreError::Format(format!("KrakenSDR row: {what}"));
    let num = |i: usize, what: &str| -> Result<f64, CoreError> {
        f.get(i)
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .ok_or_else(|| bad(&format!("missing or invalid {what}")))
    };
    if f.get(5).is_some_and(|a| a.eq_ignore_ascii_case("ULA")) {
        return Err(bad("linear-array bearings are front/back ambiguous"));
    }
    let (lat, lon) = (num(8, "latitude")?, num(9, "longitude")?);
    // The software logs 0,0 when no position is configured.
    if !(-89.0..=89.0).contains(&lat)
        || !(-180.0..=180.0).contains(&lon)
        || (lat, lon) == (0.0, 0.0)
    {
        return Err(bad("station position is not set"));
    }
    Ok(KrakenBearing {
        unix_ms: num(0, "timestamp")? as u64,
        true_bearing_deg: (num(1, "bearing")? + num(10, "heading")?).rem_euclid(360.0),
        freq_hz: num(4, "frequency")? as u64,
        station_id: f[7].to_owned(),
        lat_deg: lat,
        lon_deg: lon,
    })
}

/// One line of bearing: every report from one station at one position.
#[derive(Debug, Clone, PartialEq)]
pub struct KrakenLob {
    /// Station name.
    pub station_id: String,
    /// Reports averaged.
    pub reports: usize,
    /// Circular mean bearing, degrees clockwise from true north.
    pub bearing_deg: f64,
    /// Standard deviation used in the fix, in degrees.
    pub sigma_deg: f64,
    /// Fitted minus measured bearing, in degrees.
    pub residual_deg: f64,
}

/// Triangulated transmitter position.
#[derive(Debug, Clone, PartialEq)]
pub struct KrakenFix {
    /// Estimated latitude in degrees.
    pub lat_deg: f64,
    /// Estimated longitude in degrees.
    pub lon_deg: f64,
    /// Local solution and 95% ellipse in meters (x east, y north).
    pub local: PassiveGeoFix2D,
    /// Lines of bearing used.
    pub lobs: Vec<KrakenLob>,
}

/// Triangulate one transmitter that is assumed not to move during the log.
///
/// Reports are averaged per station and position. The uncertainty is the larger of `sigma_deg`
/// and the observed spread, and it is not reduced by the number of reports: multipath and array
/// errors repeat from one report to the next, so averaging does not remove them.
pub fn triangulate_kraken(
    reports: &[KrakenBearing],
    sigma_deg: f64,
) -> Result<KrakenFix, CoreError> {
    if !sigma_deg.is_finite() || sigma_deg <= 0.0 {
        return Err(CoreError::Format(
            "bearing sigma must be positive".to_owned(),
        ));
    }
    if reports.windows(2).any(|p| p[0].freq_hz != p[1].freq_hz) {
        return Err(CoreError::Format(
            "log contains several frequencies; choose one".to_owned(),
        ));
    }
    // Positions within about 10 m are one station location.
    let mut groups: BTreeMap<(&str, i64, i64), Vec<&KrakenBearing>> = BTreeMap::new();
    for r in reports {
        let cell = |deg: f64| (deg * 1e4).round() as i64;
        groups
            .entry((&r.station_id, cell(r.lat_deg), cell(r.lon_deg)))
            .or_default()
            .push(r);
    }
    if groups.len() < 2 {
        return Err(CoreError::Format(
            "triangulation needs bearings from at least 2 positions".to_owned(),
        ));
    }

    let n = reports.len() as f64;
    let lat0 = reports.iter().map(|r| r.lat_deg).sum::<f64>() / n;
    let lon0 = reports[0].lon_deg;
    let east_scale = EARTH_RADIUS_M * lat0.to_radians().cos();
    let wrap180 = |d: f64| (d + 180.0).rem_euclid(360.0) - 180.0;

    let mut lobs = Vec::with_capacity(groups.len());
    let mut observations = Vec::with_capacity(groups.len());
    for ((station, _, _), rows) in groups {
        let (mut east, mut north) = (0.0, 0.0);
        for r in &rows {
            let (s, c) = r.true_bearing_deg.to_radians().sin_cos();
            east += s;
            north += c;
        }
        let resultant = (east.hypot(north) / rows.len() as f64).clamp(1e-6, 1.0);
        let spread_deg = (-2.0 * resultant.ln()).max(0.0).sqrt().to_degrees();
        let sigma = sigma_deg.max(spread_deg);
        observations.push(DfBearingObservation {
            station_xy_m: [
                east_scale * wrap180(rows[0].lon_deg - lon0).to_radians(),
                EARTH_RADIUS_M * (rows[0].lat_deg - lat0).to_radians(),
            ],
            // The solver measures angles counter-clockwise from east.
            bearing_rad: north.atan2(east),
            sigma_rad: sigma.to_radians(),
        });
        lobs.push(KrakenLob {
            station_id: station.to_owned(),
            reports: rows.len(),
            bearing_deg: east.atan2(north).to_degrees().rem_euclid(360.0),
            sigma_deg: sigma,
            residual_deg: 0.0,
        });
    }

    let local = solve_bearing_triangulation_2d(&observations)?;
    for (lob, obs) in lobs.iter_mut().zip(&observations) {
        let dx = local.est_xy_m[0] - obs.station_xy_m[0];
        let dy = local.est_xy_m[1] - obs.station_xy_m[1];
        lob.residual_deg = wrap180(dx.atan2(dy).to_degrees() - lob.bearing_deg);
        // Lines that only cross behind a station have no physical intersection.
        if lob.residual_deg.abs() > 90.0 {
            return Err(CoreError::Format(format!(
                "the bearings do not converge: the crossing point is behind '{}'",
                lob.station_id
            )));
        }
    }
    Ok(KrakenFix {
        lat_deg: lat0 + (local.est_xy_m[1] / EARTH_RADIUS_M).to_degrees(),
        lon_deg: wrap180(lon0 + (local.est_xy_m[0] / east_scale).to_degrees()),
        local,
        lobs,
    })
}

/// Format a row the way `krakensdr_doa` does (offline verification only).
#[must_use]
pub fn format_kraken_row(r: &KrakenBearing, heading_deg: f64) -> String {
    let relative = (r.true_bearing_deg - heading_deg).rem_euclid(360.0);
    let mut row = format!(
        "{}, {relative}, 9.5, -40.0, {}, UCA, 400, {}, {}, {}, {heading_deg}, {heading_deg}, GPS, R, R, R, R",
        r.unix_ms, r.freq_hz, r.station_id, r.lat_deg, r.lon_deg
    );
    row.push_str(&", 0.00".repeat(360));
    row
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    const TX: (f64, f64) = (40.005, -105.0);

    fn report(station: &str, lat: f64, lon: f64, jitter_deg: f64) -> KrakenBearing {
        let east = (TX.1 - lon) * lat.to_radians().cos();
        let north = TX.0 - lat;
        KrakenBearing {
            unix_ms: 1_800_000_000_000,
            true_bearing_deg: (east.atan2(north).to_degrees() + jitter_deg).rem_euclid(360.0),
            freq_hz: 162_550_000,
            station_id: station.to_owned(),
            lat_deg: lat,
            lon_deg: lon,
        }
    }

    #[test]
    fn rows_round_trip_with_heading_applied() {
        let r = report("van-1", 40.0, -105.01, 0.0);
        for heading in [0.0, 90.0, 350.0] {
            let back = parse_kraken_row(&format_kraken_row(&r, heading)).unwrap();
            assert!((back.true_bearing_deg - r.true_bearing_deg).abs() < 1e-9);
            assert_eq!(back.station_id, "van-1");
        }
        let row = format_kraken_row(&r, 0.0);
        assert!(parse_kraken_row(&row.replace("UCA", "ULA")).is_err());
        assert!(parse_kraken_row(&row.replace("40, -105.01", "0, 0")).is_err());
        assert!(parse_kraken_row("1, 2, 3").is_err());
    }

    #[test]
    fn two_stations_locate_the_transmitter_across_north_wraparound() {
        // Station B is due south, so its reports straddle 0/360 degrees.
        let mut reports = vec![report("a", 40.005, -105.01, 0.0)];
        for jitter in [-2.0, 2.0] {
            reports.push(report("b", 39.995, -105.0, jitter));
        }
        let fix = triangulate_kraken(&reports, 1.0).unwrap();
        let err_m = ((fix.lat_deg - TX.0).to_radians() * EARTH_RADIUS_M)
            .hypot((fix.lon_deg - TX.1).to_radians() * EARTH_RADIUS_M * TX.0.to_radians().cos());
        assert!(err_m < 1.0, "{err_m} m");
        assert_eq!(fix.lobs[1].reports, 2);
        assert!((fix.lobs[1].sigma_deg - 2.0).abs() < 0.01);
    }

    #[test]
    fn one_position_mixed_frequencies_and_diverging_bearings_are_refused() {
        let a = report("a", 40.005, -105.01, 0.0);
        assert!(triangulate_kraken(&[a.clone(), a.clone()], 2.0).is_err());
        let mut other = report("b", 39.995, -105.0, 0.0);
        other.freq_hz += 1;
        assert!(triangulate_kraken(&[a.clone(), other], 2.0).is_err());
        let away = [
            report("a", 40.005, -105.01, 180.0),
            report("b", 39.995, -105.0, 180.0),
        ];
        assert!(triangulate_kraken(&away, 2.0).is_err());
    }
}
