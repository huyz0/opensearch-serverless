//! The H3 cell of a point for `geohex_grid`: the cell at a resolution, its
//! 64-bit index as the bucket's number and the index's lower-case hex digits
//! (`Long.toHexString`, no padding) as its key.

use h3o::{LatLng, Resolution};

/// The finest resolution `geohex_grid` accepts.
pub const MAX_PRECISION: u8 = 15;

/// Whether this node runs the grid.
pub const SERVED: bool = true;

/// The precision a `geohex_grid` without one uses.
pub const DEFAULT_PRECISION: u8 = 5;

/// The precision, or the message of the refusal of one out of range.
///
/// # Errors
///
/// The message of the `IllegalArgumentException`.
pub fn validate_precision(precision: i64) -> Result<u8, String> {
    u8::try_from(precision)
        .ok()
        .filter(|p| *p <= MAX_PRECISION)
        // ALLOC: error path; one message.
        .ok_or_else(|| {
            format!("Invalid precision of {precision} . Must be between 0 and {MAX_PRECISION}.")
        })
}

/// The H3 index of the cell holding a point at `precision` (at most
/// [`MAX_PRECISION`]; a larger one reads as the finest). A point that is not
/// finite has no cell and reads as zero, which no valid index is.
pub fn encode(lat: f64, lon: f64, precision: u8) -> i64 {
    let resolution = Resolution::try_from(precision.min(MAX_PRECISION)).ok();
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

/// Whether a `geohex_grid` is among the top-level aggregations (a grid under
/// another bucket aggregation is refused as not served, so none is deeper). Stock does not
/// answer a size 0 search from the shard's document count, nor say it
/// `terminated_early`, when one is.
pub fn in_tree(aggs: &[crate::aggs::metric::MetricAgg]) -> bool {
    aggs.iter().any(|agg| {
        agg.geo_grid
            .as_deref()
            .is_some_and(|g| g.kind == super::geo_cell::GridKind::Hex)
    })
}
