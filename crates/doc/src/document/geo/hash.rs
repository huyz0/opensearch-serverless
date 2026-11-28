//! `GeoPoint.resetFromGeoHash`: a geohash's lower-left corner.

use super::{MappingError, parse_error};

/// `Geohash.mortonEncode`'s `IllegalArgumentException`, which `GeoPoint`
/// wraps in an `OpenSearchParseException` of the same reason.
fn geohash_error(reason: &str) -> MappingError {
    parse_error(reason).caused_by(MappingError::illegal_argument(reason))
}

/// The geohash alphabet, in value order.
const BASE_32: &[u8; 32] = b"0123456789bcdefghjkmnpqrstuvwxyz";

/// `GeoPoint.resetFromGeoHash`: `(lat, lon)` of the cell's lower-left corner, at
/// the 30 bits a dimension holds.
///
/// # Errors
///
/// The Java's parse exception, as [`MappingError`] data.
pub fn geohash(text: &str) -> Result<(f64, f64), MappingError> {
    if text.is_empty() {
        return Err(geohash_error("empty geohash"));
    }
    let (mut lon_bits, mut lat_bits) = (0u64, 0u64);
    let mut count = 0u32;
    // Characters past the twelfth are ignored; missing ones read as zeros.
    for c in text
        .chars()
        .take(12)
        .map(Some)
        .chain(std::iter::repeat(None))
    {
        if count >= 60 {
            break;
        }
        let v = match c {
            Some(c) => BASE_32
                .iter()
                .position(|b| char::from(*b) == c)
                .ok_or_else(|| {
                    // ALLOC: error path; one message.
                    geohash_error(&format!("unsupported symbol [{c}] in geohash [{text}]"))
                })?,
            None => 0,
        };
        let v = u64::try_from(v).unwrap_or(0);
        for bit in (0..5).rev() {
            let b = (v >> bit) & 1;
            // Even bits (from the first) are longitude, odd are latitude.
            if count.is_multiple_of(2) {
                lon_bits = (lon_bits << 1).saturating_add(b);
            } else {
                lat_bits = (lat_bits << 1).saturating_add(b);
            }
            count = count.saturating_add(1);
        }
    }
    // Each dimension keeps all 30 bits of the 12 characters, as the recorded
    // answers of OpenSearch 3.10.0 show.
    let scale = f64::from(1u32 << 30);
    #[allow(clippy::cast_precision_loss)]
    let lon = lon_bits as f64 / (scale / 360.0) - 180.0;
    #[allow(clippy::cast_precision_loss)]
    let lat = lat_bits as f64 / (scale / 180.0) - 90.0;
    Ok((lat, lon))
}
