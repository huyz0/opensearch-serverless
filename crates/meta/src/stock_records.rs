//! The `index.serverless.*` settings records a stock cluster's members keep
//! beside its catalog (ADR 0218, "Other index settings"): one small JSON
//! object of flat keys to text values a record, never rewritten, under an
//! id the index's stock settings name. Read here by a stock member, and by
//! a release from the stock cluster, which reads the members' base.

use oss_blob::{BlobError, BlobStore, ByteRange};

/// Where the records are, under the stock cluster's base path.
pub(crate) const STOCK_RECORDS_PREFIX: &str = "stock-index-settings/";
/// The largest record read or written.
pub const MAX_STOCK_RECORD_BYTES: usize = 64 * 1024;
/// The longest record id.
const MAX_ID_BYTES: usize = 64;
/// The read buffer.
const IO_BUF: usize = 16 * 1024;

/// The key of the record `id` under `base` (empty or ending in `/`).
///
/// # Errors
///
/// An id that is empty, longer than 64 bytes, or holds a byte other than
/// an ASCII letter, digit, `-` or `_`.
pub fn stock_record_key(base: &str, id: &str) -> Result<String, String> {
    if id.is_empty()
        || id.len() > MAX_ID_BYTES
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        // ALLOC: error path; one message.
        return Err(format!("[{id}] cannot name a record"));
    }
    // ALLOC: one key, once a read or write.
    Ok(format!("{base}{STOCK_RECORDS_PREFIX}{id}"))
}

/// The bytes of the record `id` under `base`, `None` when there is none:
/// one GET.
///
/// # Errors
///
/// An id [`stock_record_key`] refuses, the store failing, or a record
/// larger than [`MAX_STOCK_RECORD_BYTES`].
pub fn read_stock_record(
    store: &dyn BlobStore,
    base: &str,
    id: &str,
) -> Result<Option<Vec<u8>>, String> {
    let key = stock_record_key(base, id)?;
    let mut buf = [0_u8; IO_BUF];
    // ALLOC: one record, at most MAX_STOCK_RECORD_BYTES.
    let mut body = Vec::new();
    let mut sink = |chunk: &[u8]| {
        if body.len().saturating_add(chunk.len()) > MAX_STOCK_RECORD_BYTES {
            return Err(BlobError::Corrupt("index settings record too large"));
        }
        body.extend_from_slice(chunk);
        Ok(())
    };
    match store.get(&key, ByteRange::Full, &mut buf, &mut sink) {
        Ok(_) => Ok(Some(body)),
        Err(BlobError::NotFound) => Ok(None),
        // ALLOC: error path; one message.
        Err(e) => Err(format!("{key}: {e}")),
    }
}

/// The settings a record's bytes hold, as the stock member reads them: one
/// JSON object whose every value is text, sorted by key. A number, a
/// boolean, a null or a nested object is refused, not converted.
///
/// # Errors
///
/// Bytes that are not such an object.
pub fn parse_stock_record(bytes: &[u8]) -> Result<Vec<(String, String)>, String> {
    // ALLOC: one record's map, bounded by MAX_STOCK_RECORD_BYTES.
    let map: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(bytes).map_err(|e| format!("not a settings record: {e}"))?;
    // ALLOC: one record's keys, bounded by MAX_STOCK_RECORD_BYTES.
    let mut pairs = Vec::with_capacity(map.len());
    for (key, value) in map {
        let serde_json::Value::String(value) = value else {
            // ALLOC: error path; one message.
            return Err(format!("[{key}] is not a string"));
        };
        pairs.push((key, value));
    }
    Ok(pairs)
}

#[cfg(test)]
#[path = "stock_records_tests.rs"]
mod tests;
