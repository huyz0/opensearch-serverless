//! `GeoUtils`' wrapping of coordinates into range: `centeredModulus`,
//! `normalizeLon`, `normalizeLat` and `normalizePoint`.
//!
//! The range checks are written as Java writes them: a NaN is out of no
//! range, where `!contains` would call it out of range.
#![allow(clippy::manual_range_contains)]

/// `centeredModulus`: `dividend` into `]-divisor / 2, divisor / 2]`.
pub(super) fn centered_modulus(dividend: f64, divisor: f64) -> f64 {
    let mut rtn = dividend % divisor;
    if rtn <= 0.0 {
        rtn += divisor;
    }
    if rtn > divisor / 2.0 {
        rtn -= divisor;
    }
    rtn
}

/// `normalizeLon`: into `]-180, 180]`, never `-0.0`.
pub(super) fn normalize_lon(lon: f64) -> f64 {
    let lon = if lon > 180.0 || lon <= -180.0 {
        centered_modulus(lon, 360.0)
    } else {
        lon
    };
    lon + 0.0
}

/// `normalizeLat`: into `[-90, 90]`, folded over the pole, never `-0.0`.
pub(super) fn normalize_lat(lat: f64) -> f64 {
    let mut lat = lat;
    if lat > 90.0 || lat < -90.0 {
        lat = centered_modulus(lat, 360.0);
        if lat < -90.0 {
            lat = -180.0 - lat;
        } else if lat > 90.0 {
            lat = 180.0 - lat;
        }
    }
    lat + 0.0
}

/// `normalizePoint(lonLat, normLon, normLat)`: `(lon, lat)` wrapped; a
/// latitude folded over a pole moves the longitude half a turn.
pub(super) fn normalize_point(lon: f64, lat: f64, norm_lon: bool, norm_lat: bool) -> (f64, f64) {
    let (mut lon, mut lat) = (lon, lat);
    let norm_lat = norm_lat && (lat > 90.0 || lat < -90.0);
    let norm_lon = norm_lon && (lon > 180.0 || lon < -180.0 || norm_lat);
    if norm_lat {
        lat = centered_modulus(lat, 360.0);
        let mut shift = true;
        if lat < -90.0 {
            lat = -180.0 - lat;
        } else if lat > 90.0 {
            lat = 180.0 - lat;
        } else {
            shift = false;
        }
        if shift {
            if norm_lon {
                lon += 180.0;
            } else {
                lon += if normalize_lon(lon) > 0.0 {
                    -180.0
                } else {
                    180.0
                };
            }
        }
    }
    if norm_lon {
        lon = centered_modulus(lon, 360.0);
    }
    (lon, lat)
}
