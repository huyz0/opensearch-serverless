//! `meta` parsed and written.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::*;
use crate::aggs::metric::render::write_aggregations;
use crate::aggs::partial::{Format, Partial, Value};
use crate::dsl::{SearchSource, parse_chunks};

fn source(body: &str) -> Result<SearchSource, crate::dsl::DslError> {
    parse_chunks([body.as_bytes()])
}

fn written(body: &str, value: Value) -> String {
    let s = source(body).expect("parses");
    let parts = [Partial {
        name: "a".to_owned(),
        format: Format::Raw,
        value,
    }];
    let mut out = Vec::new();
    scoped(&s.metas, || write_aggregations(&mut out, &parts)).expect("writes");
    String::from_utf8(out).expect("utf8")
}

#[test]
fn a_meta_is_written_first_in_the_body() {
    let out = written(
        r#"{"aggs":{"a":{"sum":{"field":"n"},"meta":{"unit":"deg"}}}}"#,
        Value::Sum(2.0),
    );
    assert_eq!(
        out,
        r#","aggregations":{"a":{"meta":{"unit":"deg"},"value":2.0}}"#
    );
}

#[test]
fn an_aggregation_without_meta_writes_what_it_always_wrote() {
    let out = written(r#"{"aggs":{"a":{"sum":{"field":"n"}}}}"#, Value::Sum(2.0));
    assert_eq!(out, r#","aggregations":{"a":{"value":2.0}}"#);
}

#[test]
fn an_empty_meta_is_an_empty_object() {
    let s = source(r#"{"aggs":{"a":{"sum":{"field":"n"},"meta":{}}}}"#).expect("parses");
    assert_eq!(s.metas, [("a".to_owned(), "{}".to_owned())]);
}

#[test]
fn values_are_written_as_java_reads_and_prints_them() {
    let s = source(
        r#"{"aggs":{"a":{"sum":{"field":"n"},"meta":{"k":[1,2.5,"x\"y",null,true,{"z":1e3}]}}}}"#,
    )
    .expect("parses");
    assert_eq!(
        s.metas[0].1,
        r#"{"k":[1,2.5,"x\"y",null,true,{"z":1000.0}]}"#
    );
}

#[test]
fn keys_are_listed_in_hash_map_order_and_a_repeated_key_keeps_its_last_value() {
    let s = source(r#"{"aggs":{"a":{"sum":{"field":"n"},"meta":{"b":1,"a":2,"b":3}}}}"#)
        .expect("parses");
    // `"a"` hashes to 97 (bucket 1), `"b"` to 98 (bucket 2).
    assert_eq!(s.metas[0].1, r#"{"a":2,"b":3}"#);
}

#[test]
fn a_meta_on_a_sub_aggregation_is_kept_and_written_in_each_bucket() {
    let s = source(
        r#"{"aggs":{"a":{"terms":{"field":"k"},"aggs":{"s":{"sum":{"field":"n"},"meta":{"u":1}}}}}}"#,
    )
    .expect("parses");
    assert_eq!(s.metas, [("s".to_owned(), r#"{"u":1}"#.to_owned())]);
    let names = [("s".to_owned(), Format::Raw)];
    let values = vec![Value::Sum(2.0)];
    let mut out = Vec::new();
    scoped(&s.metas, || {
        crate::aggs::bucket::sub_values::write_subs(&mut out, &names, Some(&values))
    })
    .expect("writes");
    assert_eq!(
        String::from_utf8(out).expect("utf8"),
        r#","s":{"meta":{"u":1},"value":2.0}"#
    );
}

#[test]
fn a_meta_on_a_sibling_pipeline_is_kept() {
    let s = source(
        r#"{"aggs":{"a":{"terms":{"field":"k"},"aggs":{"s":{"sum":{"field":"n"}}}},"p":{"max_bucket":{"buckets_path":"a>s"},"meta":{"m":true}}}}"#,
    )
    .expect("parses");
    assert_eq!(s.metas, [("p".to_owned(), r#"{"m":true}"#.to_owned())]);
}

#[test]
fn a_meta_on_a_parent_pipeline_is_refused() {
    let body = r#"{"aggs":{"h":{"histogram":{"field":"n","interval":1},"aggs":{"s":{"sum":{"field":"n"}},"d":{"derivative":{"buckets_path":"s"},"meta":{}}}}}}"#;
    let reason = source(body).expect_err("refused").into_failure().reason;
    assert!(reason.contains("[meta]"), "{reason}");
}

#[test]
fn a_name_whose_meta_differs_between_aggregations_is_refused() {
    for body in [
        r#"{"aggs":{"s":{"sum":{"field":"n"},"meta":{"a":1}},"t":{"terms":{"field":"k"},"aggs":{"s":{"sum":{"field":"n"}}}}}}"#,
        r#"{"aggs":{"t":{"terms":{"field":"k"},"aggs":{"s":{"sum":{"field":"n"},"meta":{"a":1}}}},"u":{"terms":{"field":"k"},"aggs":{"s":{"sum":{"field":"n"},"meta":{"a":2}}}}}}"#,
    ] {
        let reason = source(body).expect_err("refused").into_failure().reason;
        assert!(reason.contains("[meta]"), "{reason}");
    }
}

#[test]
fn a_meta_that_is_not_an_object_fails_to_parse() {
    assert!(source(r#"{"aggs":{"a":{"sum":{"field":"n"},"meta":[1]}}}"#).is_err());
}
