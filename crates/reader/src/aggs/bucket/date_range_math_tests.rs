//! `date_range` bounds in date math, resolved at the request's instant.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

// ARITH: test sizes are small constants; an overflow panics the test, which
// fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use lucene_analysis::Analyzer;

use crate::aggs::partial::Value;
use crate::dsl::parse_chunks;
use crate::search::search;

const DAY: i64 = 86_400_000;

fn bounds(source: &crate::dsl::SearchSource) -> Vec<(f64, f64)> {
    let r = source.aggs[0].range.as_ref().expect("a range");
    r.ranges.iter().map(|d| (d.from, d.to)).collect()
}

// docs/specs/date-range-math AC-1
#[test]
fn now_and_anchored_math_resolve_at_the_requests_instant_and_then_sort() {
    let mut source = parse_chunks([br#"{"aggs":{"d":{"date_range":{"field":"n","ranges":[
        {"from":"now-1d/d","to":"now"},
        {"to":"1970-01-02||+1d"}]}}}}"#
        .as_slice()])
    .expect("parses");
    let now = 3 * DAY + 5;
    source.set_now(now);
    assert_eq!(source.now_millis, Some(now));
    #[allow(clippy::cast_precision_loss)]
    let want = [
        (f64::NEG_INFINITY, (2 * DAY) as f64),
        ((2 * DAY) as f64, now as f64),
    ];
    assert_eq!(bounds(&source), want);
}

// docs/specs/date-range-math AC-1
#[test]
fn a_sub_aggregations_math_resolves_too() {
    let mut source = parse_chunks([br#"{"aggs":{"t":{"terms":{"field":"k"},"aggs":{
        "d":{"date_range":{"field":"n","ranges":[{"from":"now-1h"}]}}}}}}"#
        .as_slice()])
    .expect("parses");
    source.set_now(DAY);
    let sub = source.aggs[0].subs[0].range.as_ref().expect("a range");
    #[allow(clippy::cast_precision_loss)]
    let from = (DAY - 3_600_000) as f64;
    assert_eq!(
        (sub.ranges[0].from, sub.ranges[0].to),
        (from, f64::INFINITY)
    );
}

// docs/specs/date-range-math AC-2
#[test]
fn bad_math_is_refused_when_parsed() {
    for body in [
        r#"{"aggs":{"d":{"date_range":{"field":"n","ranges":[{"to":"now-1x"}]}}}}"#,
        r#"{"aggs":{"d":{"date_range":{"field":"n","ranges":[{"to":"2020-01-01||+"}]}}}}"#,
    ] {
        let got = parse_chunks([body.as_bytes()]);
        assert!(got.is_err(), "{body}");
    }
}

// docs/specs/date-range-math AC-3
#[test]
fn math_left_unresolved_is_read_at_the_shards_clock() {
    let shard = super::date_range_tests::shard("date-range-math");
    let source = parse_chunks([
        br#"{"size":0,"aggs":{"d":{"date_range":{"field":"n","ranges":[
        {"to":"now"},{"from":"now"}]}}}}"#
            .as_slice(),
    ])
    .expect("parses");
    let mut parts = search(&shard, "idx", &source, &Analyzer::standard(None))
        .expect("searches")
        .aggregations;
    let Value::Range(r) = parts.remove(0).value else {
        panic!("not a range");
    };
    // `n` is each document's own number 0 to 199, all long before now.
    let counts: Vec<u64> = r.buckets.iter().map(|b| b.doc_count).collect();
    assert_eq!(counts, [200, 0]);
}
