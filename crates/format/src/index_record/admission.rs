//! Estimates descriptor decode memory without allocating or decoding strings.

use super::{NameRecord, TOMBSTONE_PREFIX, WHAT};
use crate::error::FormatError;
use crate::json::Reader;

impl NameRecord<'_> {
    /// An upper bound for heap scratch when decoding this stored record.
    ///
    /// # Errors
    ///
    /// Invalid JSON can fail during the non-allocating scan.
    pub fn decode_scratch(value: &[u8]) -> Result<usize, FormatError> {
        if value.starts_with(TOMBSTONE_PREFIX) {
            return Ok(value.len().saturating_mul(24));
        }

        let mut reader = Reader::new(value, WHAT);
        reader.start_object("a descriptor or alias must be an object")?;
        let mut scratch = 0usize;
        while let Some(field) = reader.next_raw_field()? {
            if field.as_bytes().contains(&b'\\') {
                // An escaped key can name any field, and decoding the key
                // itself may allocate. The canonical writer uses plain keys.
                return Ok(value.len().saturating_mul(24));
            }
            let raw = reader.raw_value()?;
            let encoded = raw.len();
            let charge = match field.as_ref() {
                // At least three encoded bytes per array string. Charge
                // growth of the Cow vector and decoded string contents.
                "aliased_by" | "indices" | "mutation" => encoded.saturating_mul(24),
                // Covers the initial string buffer and both buffers during growth.
                "mapping" | "name" | "uuid" | "bucket" | "alias" | "timestamp_field"
                | "write_index" => encoded.saturating_mul(3).saturating_add(32),
                // The decoder reads a token before checking the field type.
                // Charge escaped strings even in a malformed scalar field.
                _ if raw.starts_with(b"\"") => encoded.saturating_mul(3).saturating_add(32),
                _ => 0,
            };
            scratch = scratch.saturating_add(charge);
        }
        reader.finish()?;
        Ok(scratch)
    }
}

#[cfg(test)]
mod tests {
    use super::NameRecord;

    #[test]
    fn a_wrong_string_type_is_charged_before_decode() {
        for malformed in [
            br#"{"number_of_shards":"\u0031\u0032\u0033"}"#.as_slice(),
            br#"{"data_stream":"\u0074\u0072\u0075\u0065"}"#.as_slice(),
        ] {
            let bytes = NameRecord::decode_scratch(malformed).expect("valid JSON");
            assert!(bytes >= malformed.len());
        }
        let scalar = br#"{"number_of_shards":1,"data_stream":false}"#;
        assert_eq!(NameRecord::decode_scratch(scalar).expect("valid JSON"), 0);
    }
}
