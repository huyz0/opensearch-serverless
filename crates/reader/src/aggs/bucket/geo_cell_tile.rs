//! The tile of a point for `geotile_grid`, as `GeoTileUtils` computes it: the
//! slippy-map tile at a zoom, `zoom/x/y` as its key, and the three numbers
//! packed into one long (zoom in bits 58 to 63, x in 29 to 57, y in 0 to 28)
//! so shard partials sort and merge by one number.

use lucene_util::sloppy_math;

/// `GeoTileUtils.MAX_ZOOM`, the largest precision.
pub const MAX_ZOOM: u32 = 29;

/// Whether this node runs the grid.
pub const SERVED: bool = true;

/// The precision a `geotile_grid` without one uses.
pub const DEFAULT_PRECISION: u8 = 7;

/// The precision, or the message of `GeoTileUtils.checkPrecisionRange`'s refusal.
///
/// # Errors
///
/// The message of the `IllegalArgumentException`.
pub fn validate_precision(precision: i64) -> Result<u8, String> {
    u8::try_from(precision)
        .ok()
        .filter(|p| u32::from(*p) <= MAX_ZOOM)
        // ALLOC: error path; one message.
        .ok_or_else(|| {
            format!(
                "Invalid geotile_grid precision of {precision}. Must be between 0 and {MAX_ZOOM}."
            )
        })
}

const X_Y_MASK: i64 = (1 << MAX_ZOOM) - 1;

/// `GeoTileUtils.getXTile`: the column of a longitude among `tiles`, clipped
/// to the grid.
fn x_tile(lon: f64, tiles: i64) -> i64 {
    // `normalizeLon` reads -180 as 180, which would land on the last column.
    if lon == -180.0 {
        return 0;
    }
    let x = ((lon + 180.0) / 360.0 * tiles as f64).floor() as i64;
    x.clamp(0, tiles.saturating_sub(1))
}

/// `GeoTileUtils.getYTile`: the row of a latitude among `tiles`, clipped to
/// the grid (the poles' infinite logarithm lands on the first and last row).
fn y_tile(lat: f64, tiles: i64) -> i64 {
    let sin = sloppy_math::cos(std::f64::consts::FRAC_PI_2 - lat.to_radians());
    let y = ((0.5 - ((1.0 + sin) / (1.0 - sin)).ln() / (4.0 * std::f64::consts::PI)) * tiles as f64)
        .floor() as i64;
    y.clamp(0, tiles.saturating_sub(1))
}

/// `GeoTileUtils.longEncode(lon, lat, precision)` for a precision of at most
/// [`MAX_ZOOM`], over a point already inside the globe (a doc value is).
pub fn encode(lat: f64, lon: f64, precision: u8) -> i64 {
    let precision = u32::from(precision).min(MAX_ZOOM);
    let tiles = 1i64 << precision;
    let (x, y) = (x_tile(lon, tiles), y_tile(lat, tiles));
    (i64::from(precision) << (2 * MAX_ZOOM)) | (x << MAX_ZOOM) | y
}

/// `GeoTileUtils.stringEncode(long)`: `zoom/x/y`.
pub fn key_text(hash: i64) -> String {
    // ALLOC: one key, at most 3 + 3 * 9 bytes, per bucket kept.
    let zoom = (hash as u64 >> (2 * MAX_ZOOM)) as i64;
    format!(
        "{zoom}/{}/{}",
        (hash >> MAX_ZOOM) & X_Y_MASK,
        hash & X_Y_MASK
    )
}
