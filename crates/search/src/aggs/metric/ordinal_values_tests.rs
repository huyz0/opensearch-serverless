//! A `value_count` of a keyword field over a real index of four segments.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use oss_testkit::index::Spec;

use crate::aggs::metric::Value;
use crate::aggs::metric::collect::tests::{DOCS, shard_of, values};

#[test]
fn a_value_count_of_a_keyword_field_counts_its_values_across_segments() {
    let shard = shard_of(Spec::new("aggs-keyword-count", DOCS).segments_of(50));
    // Every document has one tag; ten of them match the range.
    let got = values(
        &shard,
        r#"{"size":0,"query":{"range":{"n":{"lt":10}}},"aggs":{"a":{"value_count":{"field":"tag"}}}}"#,
    );
    assert_eq!(got, [Value::ValueCount(10)]);
    let all = values(
        &shard,
        r#"{"size":0,"aggs":{"a":{"value_count":{"field":"tag"}}}}"#,
    );
    assert_eq!(all, [Value::ValueCount(200)]);
}

#[test]
fn a_segment_reads_one_ordinal_a_document_and_none_for_an_absent_field() {
    use lucene_aggs::bucket_aggs::ScriptValuesSource;

    use super::OrdinalValues;

    let shard = shard_of(Spec::new("aggs-keyword-ords", DOCS).segments_of(50));
    let readers = shard.reader.segment_readers();
    let reader = &readers[0];
    let mut out = vec![-1];
    let mut tag = OrdinalValues::new("tag").open(reader).expect("opens");
    tag.values(0, &mut out).expect("reads");
    // Appended after what the buffer held, as the engine's contract asks.
    assert_eq!(out.len(), 2);
    assert_eq!(out[0], -1);
    let mut mapped = Vec::new();
    tag.mapped(0, &[], &mut mapped).expect("reads");
    assert_eq!(mapped, out[1..]);
    let mut none = OrdinalValues::new("absent").open(reader).expect("opens");
    out.clear();
    none.values(0, &mut out).expect("reads");
    assert!(out.is_empty());
}
