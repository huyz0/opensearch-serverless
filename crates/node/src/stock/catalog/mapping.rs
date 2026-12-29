//! A stock index's mapping as the serverless engines read it: the
//! `CompressedXContent` of its `_doc` mapping, inflated and parsed by the
//! reader.
//!
//! Stock compresses with `DeflateCompressor`: the header `DFL\0`, then raw
//! deflate (`Deflater(level, nowrap = true)`), over JSON XContent.

use std::io::Read;
use std::sync::Arc;

use oss_reader::mapping::{MAX_MAPPING_BYTES, Mapping};
use oss_stock_cluster_state::metadata::index::IndexMetadata;

/// The header `DeflateCompressor` writes before its deflate stream.
const HEADER: &[u8; 4] = b"DFL\0";
/// The mapping type stock 3.10.0 writes.
const TYPE: &str = "_doc";
/// How much is inflated a read.
const CHUNK: usize = 16 * 1024;

/// A parsed mapping and its JSON source.
#[derive(Debug, Clone)]
pub(crate) struct IndexMapping {
    /// The JSON source, typed (`{"_doc":{...}}`), as the reader and writer
    /// read a descriptor's mapping; `{}` for an index with none.
    pub(crate) json: Arc<str>,
    /// The reader's mapping.
    pub(crate) mapping: Arc<Mapping>,
}

/// Reads `index`'s mapping.
///
/// # Errors
///
/// A mapping type other than `_doc`, a source not compressed by stock's
/// deflate, larger than the reader's bound once inflated, not UTF-8, or one
/// the reader refuses; each named.
pub(crate) fn read(index: &IndexMetadata) -> Result<IndexMapping, String> {
    let json = json_of(index)?;
    let mapping = Mapping::from_json(&json).map_err(|e| format!("mapping: {e}"))?;
    Ok(IndexMapping {
        json,
        mapping: Arc::new(mapping),
    })
}

/// `index`'s mapping as JSON, typed (`{"_doc":{...}}`); `{}` for none.
///
/// # Errors
///
/// As [`read`], but for a mapping the reader refuses, which is not parsed.
pub(crate) fn json_of(index: &IndexMetadata) -> Result<Arc<str>, String> {
    Ok(match index.mappings.iter().next() {
        None => Arc::from("{}"),
        Some((type_name, _)) if type_name != TYPE || index.mappings.len() > 1 => {
            return Err(format!("mapping type [{type_name}]: only [{TYPE}] is read"));
        }
        Some((_, metadata)) => Arc::from(inflate(&metadata.source.bytes)?),
    })
}

/// `index`'s mapping as its shards write by it: a vector field on an index
/// without graphs ([`index_knn`]) is the exact-only one the k-NN plugin
/// writes there.
///
/// # Errors
///
/// As [`json_of`], or a mapping the writer does not read.
pub(crate) fn stock_mapping(index: &IndexMetadata) -> Result<oss_doc::mapping::Mapping, String> {
    let json = json_of(index)?;
    oss_doc::mapping::Mapping::from_stock(Some(&json), index_knn(index))
        .map_err(|e| format!("mapping: {e}"))
}

/// Whether the k-NN plugin builds vector graphs for `index`: only at
/// `index.knn: true`; unset, it keeps vectors for exact search.
pub(crate) fn index_knn(index: &IndexMetadata) -> bool {
    index
        .settings
        .get("index.knn")
        .map(|v| AsRef::<str>::as_ref(v).trim())
        == Some("true")
}

/// Inflates a `CompressedXContent`, at most the reader's mapping bound.
///
/// # Errors
///
/// A missing header, a broken stream, too many bytes or not UTF-8.
pub(crate) fn inflate(compressed: &[u8]) -> Result<String, String> {
    let Some(stream) = compressed.strip_prefix(HEADER.as_slice()) else {
        return Err("mapping: not compressed by stock's deflate (no DFL header)".to_owned());
    };
    let mut inflater = flate2::read::DeflateDecoder::new(stream);
    // ALLOC: the inflated mapping, at most MAX_MAPPING_BYTES; once a mapping change.
    let mut out = Vec::with_capacity(stream.len().saturating_mul(4).min(MAX_MAPPING_BYTES));
    let mut chunk = [0_u8; CHUNK];
    loop {
        let n = inflater
            .read(&mut chunk)
            .map_err(|e| format!("mapping: inflate: {e}"))?;
        if n == 0 {
            break;
        }
        if out.len().saturating_add(n) > MAX_MAPPING_BYTES {
            return Err(format!(
                "mapping: larger than {MAX_MAPPING_BYTES} bytes once inflated"
            ));
        }
        out.extend_from_slice(&chunk[..n]);
    }
    String::from_utf8(out).map_err(|_| "mapping: not UTF-8".to_owned())
}
