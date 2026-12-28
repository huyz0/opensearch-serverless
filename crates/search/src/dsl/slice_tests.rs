//! Tests of `slice`; compiled only under `#[cfg(test)]`.

use std::collections::BTreeSet;

use lucene_analysis::Analyzer;
use oss_testkit::index::Spec;

use crate::dsl::parse_chunks;
use crate::search::search;

const DOCS: usize = 600;

fn shard() -> crate::test_shard::TestShard {
    let spec = Spec::new("sl", DOCS).segments_of(200);
    crate::test_shard::open(&spec)
}

/// The documents slice `id` of `max` holds, with `extra` in the body.
fn slice(
    shard: &crate::test_shard::TestShard,
    id: u32,
    max: u32,
    field: &str,
    extra: &str,
) -> BTreeSet<i32> {
    let body = format!(
        r#"{{"size":10000,"track_total_hits":true,{extra}"slice":{{{field}"id":{id},"max":{max}}}}}"#
    );
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    let hits = search(shard, "idx", &source, &Analyzer::standard(None)).expect("searches");
    assert_eq!(hits.total as usize, hits.hits.len(), "{body}");
    hits.hits.iter().map(|h| h.doc).collect()
}

fn partitions(shard: &crate::test_shard::TestShard, field: &str) {
    for max in [2, 3, 7] {
        let mut seen = BTreeSet::new();
        for id in 0..max {
            let part = slice(shard, id, max, field, "");
            assert!(!part.is_empty(), "slice {id} of {max} is empty");
            assert!(part.is_disjoint(&seen), "slice {id} of {max} overlaps");
            seen.extend(part);
        }
        assert_eq!(seen.len(), DOCS, "{max} slices cover every document");
    }
}

#[test]
fn slices_of_the_id_partition_the_documents() {
    partitions(&shard(), "");
}

#[test]
fn slices_of_a_number_field_partition_the_documents() {
    partitions(&shard(), r#""field":"n","#);
}

#[test]
fn a_slice_narrows_the_query_it_is_given() {
    let shard = shard();
    let query = r#""query":{"range":{"n":{"lt":100}}},"#;
    let mut seen = BTreeSet::new();
    for id in 0..3 {
        seen.extend(slice(&shard, id, 3, "", query));
    }
    assert_eq!(seen.len(), 100);
}

fn refused(body: &str) -> String {
    match parse_chunks([body.as_bytes()]) {
        Err(e) => format!("{e:?}"),
        Ok(_) => panic!("{body} parses"),
    }
}

#[test]
fn a_bad_slice_fails_as_stock_does() {
    let msg = |slice: &str| refused(&format!(r#"{{"slice":{slice}}}"#));
    assert!(msg(r#"{"id":0,"max":1}"#).contains("max must be greater than 1"));
    assert!(msg(r#"{"id":-1,"max":2}"#).contains("id must be greater than or equal to 0"));
    assert!(msg(r#"{"id":2,"max":2}"#).contains("max must be greater than id"));
    assert!(msg(r#"{"max":2,"id":5}"#).contains("max must be greater than id"));
    assert!(msg(r#"{"max":3}"#).contains("id must be greater than or equal to 0"));
    assert!(msg(r#"{"id":1}"#).contains("max must be greater than 1"));
    assert!(msg(r#"{"id":0,"max":2,"x":1}"#).contains("[slice] unknown field [x]"));
    assert!(msg(r#"{"field":"","id":0,"max":2}"#).contains("field name is null or empty"));
}

#[test]
fn the_field_checks_are_stocks() {
    let shard = shard();
    let fails = |field: &str| {
        let body = format!(r#"{{"slice":{{"field":"{field}","id":0,"max":2}}}}"#);
        let source = parse_chunks([body.as_bytes()]).expect("parses");
        match search(&shard, "idx", &source, &Analyzer::standard(None)) {
            Err(e) => format!("{e:?}"),
            Ok(_) => panic!("{field} slices"),
        }
    };
    assert!(fails("nope").contains("field nope not found"));
    assert!(fails("tag").contains("cannot load numeric doc values on tag"));
    assert!(fails("_uid").contains("Computing slices on the [_uid] field is illegal"));
}
