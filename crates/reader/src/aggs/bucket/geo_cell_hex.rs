//! The H3 cell of a point for `geohex_grid`: the cell at a resolution, its
//! 64-bit index as the bucket's number and the index's lower-case hex digits
//! (`Long.toHexString`, no padding) as its key.

use h3o::{LatLng, Resolution};

/// The finest resolution `geohex_grid` accepts.
pub const MAX_PRECISION: u32 = 15;

/// The precision a `geohex_grid` without one uses.
pub const DEFAULT_PRECISION: u32 = 5;

/// The H3 index of the cell holding a point at `precision` (at most
/// [`MAX_PRECISION`]; a larger one reads as the finest). A point that is not
/// finite has no cell and reads as zero, which no valid index is.
pub fn encode(lat: f64, lon: f64, precision: u32) -> i64 {
    let resolution = u8::try_from(precision.min(MAX_PRECISION))
        .ok()
        .and_then(|r| Resolution::try_from(r).ok());
    match (LatLng::new(lat, lon), resolution) {
        (Ok(point), Some(resolution)) => u64::from(point.to_cell(resolution)) as i64,
        _ => 0,
    }
}

/// `H3.h3ToString`: the index in lower-case hex.
pub fn key_text(index: i64) -> String {
    // ALLOC: one key of 15 bytes per bucket kept.
    format!("{:x}", index as u64)
}
