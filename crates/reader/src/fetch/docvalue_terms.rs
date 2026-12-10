//! The term and binary doc values of a hit's `fields`: a keyword's sorted set
//! and a `wildcard` field's one binary value.

use std::io;

use lucene_search::directory_reader::SegmentReader;
use lucene_search::reader::doc_values::{get_binary, get_sorted_set};

use super::docvalue_fields::Value;

/// The one binary value of `field` in `doc`, none when the document has no value.
pub(crate) fn binary(segment: &SegmentReader, field: &str, doc: i32) -> io::Result<Vec<Value>> {
    let mut dv = get_binary(segment, field).map_err(io::Error::other)?;
    if !dv.advance_exact(doc).map_err(io::Error::other)? {
        // ALLOC: empty.
        return Ok(Vec::new());
    }
    // ALLOC: one value, at most a wildcard value's length.
    Ok(vec![Value::Term(dv.binary_value().to_vec())])
}

pub(crate) fn terms(segment: &SegmentReader, field: &str, doc: i32) -> io::Result<Vec<Value>> {
    let mut dv = get_sorted_set(segment, field).map_err(io::Error::other)?;
    if !dv.advance_exact(doc).map_err(io::Error::other)? {
        // ALLOC: empty.
        return Ok(Vec::new());
    }
    let count = usize::try_from(dv.doc_value_count()).unwrap_or(0);
    // ALLOC: one ordinal a value of the field in this document.
    let mut ords = Vec::with_capacity(count);
    for _ in 0..count {
        ords.push(dv.next_ord().map_err(io::Error::other)?);
    }
    // ALLOC: one term a value, at most a keyword's length.
    ords.into_iter()
        .map(|ord| {
            dv.lookup_ord(ord)
                .map(Value::Term)
                .map_err(io::Error::other)
        })
        // ALLOC: one term a value, as above.
        .collect()
}
