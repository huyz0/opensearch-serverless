//! The geohash grid's cells (`Geohash.longEncode`, `Geohash.stringEncode` at
//! OpenSearch 3.10.0): a cell is its geohash's bits shifted left four, with
//! the precision in the low four.

use lucene_util::geo::GeoEncodingUtils;

/// The precision a `geohash_grid` has when none is asked for.
pub const DEFAULT_PRECISION: u8 = 5;

/// The most characters a geohash has.
pub const MAX_PRECISION: u8 = 12;

/// The geohash alphabet, in value order.
const BASE_32: &[u8; 32] = b"0123456789bcdefghjkmnpqrstuvwxyz";

/// `GeoUtils.checkPrecisionRange`'s refusal, or the precision.
///
/// # Errors
///
/// The message of the `IllegalArgumentException`.
pub fn validate_precision(precision: i64) -> Result<u8, String> {
    match u8::try_from(precision) {
        Ok(p) if (1..=MAX_PRECISION).contains(&p) => Ok(p),
        // ALLOC: error path; one message.
        _ => Err(format!(
            "Invalid geohash aggregation precision of {precision}. Must be between 1 and {MAX_PRECISION}."
        )),
    }
}

/// `Geohash.longEncode(lon, lat, precision)`: the cell of a point, from the
/// 32-bit encodings Lucene stores (the top 30 bits of each are the 12
/// characters' worth).
pub fn encode_packed(packed: i64, precision: u8) -> i64 {
    // ARITH: none; shifts and masks of 32-bit patterns.
    let lat = ((packed >> 32) as i32 as u32 ^ 0x8000_0000) >> 2;
    let lon = (packed as i32 as u32 ^ 0x8000_0000) >> 2;
    let (lat, lon) = (u64::from(lat), u64::from(lon));
    let mut bits = 0u64;
    for i in (0..30).rev() {
        bits = (bits << 2) | (((lon >> i) & 1) << 1) | ((lat >> i) & 1);
    }
    let level = u64::from(precision.min(MAX_PRECISION));
    // ARITH: none; the level is at most 12, so the difference is not negative and the shift at most 55.
    let shift = u64::from(MAX_PRECISION)
        .saturating_sub(level)
        .saturating_mul(5);
    // The level's characters, and the level in the low four bits.
    i64::from_ne_bytes((((bits >> shift) << 4) | level).to_ne_bytes())
}

/// `Geohash.longEncode(lon, lat, precision)` of a point as degrees.
pub fn encode(lat: f64, lon: f64, precision: u8) -> i64 {
    let lat = GeoEncodingUtils::encode_latitude(lat).unwrap_or(0);
    let lon = GeoEncodingUtils::encode_longitude(lon).unwrap_or(0);
    encode_packed(
        (i64::from(lat) << 32) | (i64::from(lon) & 0xFFFF_FFFF),
        precision,
    )
}

/// `Geohash.stringEncode(long)`: the geohash a cell names.
pub fn key_text(cell: i64) -> String {
    let cell = u64::from_ne_bytes(cell.to_ne_bytes());
    let level = usize::try_from(cell & 15).unwrap_or(0);
    let mut hash = cell >> 4;
    // ALLOC: one key a bucket; at most 12 characters.
    let mut chars = vec![b'0'; level];
    for c in chars.iter_mut().rev() {
        // ARITH: none; the low five bits index a 32-entry table.
        *c = BASE_32[usize::try_from(hash & 31).unwrap_or(0)];
        hash >>= 5;
    }
    String::from_utf8_lossy(&chars).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_point_is_named_by_the_geohash_of_its_cell() {
        // The recorded keys of the cities fixture.
        let seattle = encode(47.6062, -122.3321, 5);
        assert_eq!(key_text(seattle), "c23nb");
        assert_eq!(key_text(encode(47.6062, -122.3321, 3)), "c23");
        assert_eq!(key_text(encode(47.6062, -122.3321, 1)), "c");
        assert_eq!(key_text(encode(40.7128, -74.006, 12)).len(), 12);
        assert_eq!(seattle & 15, 5);
    }

    #[test]
    fn the_precision_is_checked_against_one_to_twelve() {
        assert_eq!(validate_precision(1), Ok(1));
        assert_eq!(validate_precision(12), Ok(12));
        assert_eq!(
            validate_precision(-1),
            Err("Invalid geohash aggregation precision of -1. Must be between 1 and 12.".into())
        );
        assert!(validate_precision(13).is_err());
        assert!(validate_precision(0).is_err());
    }
}
