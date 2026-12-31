//! A `composite` run on a real index of four segments.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

// ARITH: test sizes are small constants; an overflow panics the test, which
// fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use super::composite::{CompositeResult, KeyPart, reduce_results};
use super::composite_render::write_composite;
use super::keyword_collect_tests::{run, shard};
use crate::aggs::partial::Value;

/// `tag` is `t<i % 16>` and `n` is `i`, two hundred documents.
const DOCS: usize = 200;

fn composite(shard: &crate::test_shard::TestShard, aggs: &str) -> CompositeResult {
    let body = format!(r#"{{"size":0,"aggs":{{"c":{{"composite":{aggs}}}}}}}"#);
    let mut parts = run(shard, &body).expect("searches");
    match parts.remove(0).value {
        Value::Composite(c) => *c,
        other => panic!("not a composite: {other:?}"),
    }
}

fn refused(shard: &crate::test_shard::TestShard, aggs: &str) -> (u16, String) {
    let body = format!(r#"{{"size":0,"aggs":{{"c":{{"composite":{aggs}}}}}}}"#);
    let e = run(shard, &body).expect_err("refused");
    (e.status, e.failure.reason.clone())
}

fn terms(r: &CompositeResult) -> Vec<(String, u64)> {
    r.buckets
        .iter()
        .map(|(k, c)| match &k[0] {
            KeyPart::Term(t) => (String::from_utf8(t.clone()).expect("utf-8"), *c),
            other => panic!("not a term: {other:?}"),
        })
        .collect()
}

fn longs(r: &CompositeResult) -> Vec<(i64, u64)> {
    r.buckets
        .iter()
        .map(|(k, c)| match k[0] {
            KeyPart::Long(v) => (v, *c),
            ref other => panic!("not a long: {other:?}"),
        })
        .collect()
}

// AC-1
#[test]
fn a_keyword_source_lists_terms_in_order_and_pages_with_after() {
    let shard = shard("cp-kw", DOCS);
    let src = r#""sources":[{"t":{"terms":{"field":"tag"}}}]"#;
    let first = composite(&shard, &format!(r#"{{"size":3,{src}}}"#));
    assert_eq!(
        terms(&first),
        [
            ("t0".to_owned(), 13),
            ("t1".to_owned(), 13),
            ("t10".to_owned(), 12)
        ]
    );
    let next = composite(
        &shard,
        &format!(r#"{{"size":3,{src},"after":{{"t":"t10"}}}}"#),
    );
    assert_eq!(
        terms(&next),
        [
            ("t11".to_owned(), 12),
            ("t12".to_owned(), 12),
            ("t13".to_owned(), 12)
        ]
    );
    let desc = composite(
        &shard,
        r#"{"size":3,"sources":[{"t":{"terms":{"field":"tag","order":"desc"}}}]}"#,
    );
    assert_eq!(
        terms(&desc),
        [
            ("t9".to_owned(), 12),
            ("t8".to_owned(), 12),
            ("t7".to_owned(), 13)
        ]
    );
}

// AC-3
#[test]
fn paging_with_after_visits_every_bucket_once_in_the_unpaged_order() {
    let shard = shard("cp-page", DOCS);
    let all = terms(&composite(
        &shard,
        r#"{"size":100,"sources":[{"t":{"terms":{"field":"tag"}}}]}"#,
    ));
    assert_eq!(all.len(), 16);
    let mut seen = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let tail = after
            .as_ref()
            .map_or(String::new(), |a| format!(r#","after":{{"t":"{a}"}}"#));
        let page = composite(
            &shard,
            &format!(r#"{{"size":5,"sources":[{{"t":{{"terms":{{"field":"tag"}}}}}}]{tail}}}"#),
        );
        let got = terms(&page);
        let Some(last) = got.last() else { break };
        after = Some(last.0.clone());
        seen.extend(got);
    }
    assert_eq!(seen, all);
}

#[test]
fn a_long_source_keys_by_the_value_and_resumes_after_a_number_or_its_text() {
    let shard = shard("cp-long", DOCS);
    let got = composite(
        &shard,
        r#"{"size":3,"sources":[{"n":{"terms":{"field":"n"}}}],"after":{"n":2}}"#,
    );
    assert_eq!(longs(&got), [(3, 1), (4, 1), (5, 1)]);
    let got = composite(
        &shard,
        r#"{"size":2,"sources":[{"n":{"terms":{"field":"n","order":"desc"}}}],"after":{"n":"198"}}"#,
    );
    assert_eq!(longs(&got), [(197, 1), (196, 1)]);
}

// AC-2
#[test]
fn several_sources_key_by_every_value() {
    let shard = shard("cp-multi", DOCS);
    let got = composite(
        &shard,
        r#"{"size":3,"sources":[{"t":{"terms":{"field":"tag"}}},{"h":{"histogram":{"field":"n","interval":100}}}]}"#,
    );
    let keys: Vec<(String, f64, u64)> = got
        .buckets
        .iter()
        .map(|(k, c)| match (&k[0], &k[1]) {
            (KeyPart::Term(t), KeyPart::Double(h)) => {
                (String::from_utf8(t.clone()).expect("utf-8"), *h, *c)
            }
            other => panic!("unexpected key {other:?}"),
        })
        .collect();
    assert_eq!(
        keys,
        [
            ("t0".to_owned(), 0.0, 7),
            ("t0".to_owned(), 100.0, 6),
            ("t1".to_owned(), 0.0, 7)
        ]
    );
    let after = composite(
        &shard,
        r#"{"size":1,"sources":[{"t":{"terms":{"field":"tag"}}},{"h":{"histogram":{"field":"n","interval":100}}}],"after":{"t":"t0","h":0.0}}"#,
    );
    assert_eq!(after.buckets[0].0[1], KeyPart::Double(100.0));
}

// AC-1
#[test]
fn the_buckets_are_those_of_the_querys_matches_and_a_search_writes_them() {
    let shard = shard("cp-query", DOCS);
    let body = r#"{"size":0,"query":{"range":{"n":{"gte":10,"lt":13}}},"aggs":{"c":{"composite":{"sources":[{"t":{"terms":{"field":"tag"}}}]}}}}"#;
    let mut parts = run(&shard, body).expect("searches");
    let Value::Composite(got) = parts.remove(0).value else {
        panic!("not a composite");
    };
    assert_eq!(
        terms(&got),
        [
            ("t10".to_owned(), 1),
            ("t11".to_owned(), 1),
            ("t12".to_owned(), 1)
        ]
    );
    let reduced = reduce_results(&[&got]).expect("reduces");
    let mut out = Vec::new();
    write_composite(&mut out, &reduced).expect("writes");
    assert_eq!(
        String::from_utf8(out).expect("utf-8"),
        r#""after_key":{"t":"t12"},"buckets":[{"key":{"t":"t10"},"doc_count":1},{"key":{"t":"t11"},"doc_count":1},{"key":{"t":"t12"},"doc_count":1}]"#
    );
}

// AC-10
#[test]
fn a_date_histogram_source_keys_by_the_rounded_millis_and_pages_with_after() {
    let shard = shard("cp-date", DOCS);
    let src = r#""sources":[{"d":{"date_histogram":{"field":"n","fixed_interval":"50ms"}}}]"#;
    let all = composite(&shard, &format!(r#"{{{src}}}"#));
    assert_eq!(longs(&all), [(0, 50), (50, 50), (100, 50), (150, 50)]);
    let next = composite(&shard, &format!(r#"{{"size":1,{src},"after":{{"d":50}}}}"#));
    assert_eq!(longs(&next), [(100, 50)]);
    let desc = composite(
        &shard,
        r#"{"size":2,"sources":[{"d":{"date_histogram":{"field":"n","fixed_interval":"50ms","order":"desc"}}}]}"#,
    );
    assert_eq!(longs(&desc), [(150, 50), (100, 50)]);
    let one = composite(
        &shard,
        r#"{"sources":[{"d":{"date_histogram":{"field":"n","calendar_interval":"minute"}}}]}"#,
    );
    assert_eq!(longs(&one), [(0, 200)]);
    let (status, reason) = refused(
        &shard,
        r#"{"sources":[{"d":{"date_histogram":{"field":"tag","fixed_interval":"1d"}}}]}"#,
    );
    assert_eq!(status, 400);
    assert!(
        reason.contains("not supported for aggregation [date_histogram]"),
        "{reason}"
    );
}

// AC-10
#[test]
fn a_date_histogram_source_in_a_region_zone_keys_by_its_local_days() {
    let shard = shard("cp-region", DOCS);
    // Values 0 to 199 ms are 09:00 on 1970-01-01 in Tokyo (+09:00).
    let r = composite(
        &shard,
        r#"{"sources":[{"d":{"date_histogram":{"field":"n","calendar_interval":"day","time_zone":"Asia/Tokyo"}}}]}"#,
    );
    assert_eq!(longs(&r), [(-32_400_000, 200)]);
}

// AC-4
#[test]
fn missing_bucket_on_a_field_every_document_has_adds_no_bucket() {
    let shard = shard("cp-missing", DOCS);
    let got = composite(
        &shard,
        r#"{"size":100,"sources":[{"t":{"terms":{"field":"tag","missing_bucket":true,"missing_order":"first"}}}]}"#,
    );
    assert_eq!(got.buckets.len(), 16);
    assert!(got.buckets.iter().all(|(k, _)| k[0] != KeyPart::Missing));
}

#[test]
fn an_unmapped_source_has_no_buckets_unless_it_asks_for_the_missing_one() {
    let shard = shard("cp-unmapped", DOCS);
    let got = composite(
        &shard,
        r#"{"sources":[{"t":{"terms":{"field":"tag"}}},{"u":{"terms":{"field":"nope"}}}]}"#,
    );
    assert!(got.buckets.is_empty());
    let (status, reason) = refused(
        &shard,
        r#"{"sources":[{"u":{"terms":{"field":"nope","missing_bucket":true}}}]}"#,
    );
    assert_eq!(status, 400);
    assert!(
        reason.contains("is not supported by this node yet"),
        "{reason}"
    );
}

// AC-3
#[test]
fn an_after_opensearch_refuses_is_refused() {
    let shard = shard("cp-after", DOCS);
    let two = r#""sources":[{"a":{"terms":{"field":"tag"}}},{"b":{"terms":{"field":"n"}}}]"#;
    let cases = [
        (
            format!(r#"{{{two},"after":{{"a":"t1"}}}}"#),
            "[after] has 1 value(s) but [sources] has 2",
        ),
        (
            format!(r#"{{{two},"after":{{"a":"t1","c":1}}}}"#),
            "Missing value for [after.b]",
        ),
        (
            format!(r#"{{{two},"after":{{"a":"t1","b":null}}}}"#),
            "Invalid value for [after.b], expected comparable, got [null]",
        ),
        (
            format!(r#"{{{two},"after":{{"a":"t1","b":"x"}}}}"#),
            "For input string: \"x\"",
        ),
    ];
    for (body, want) in cases {
        let (status, reason) = refused(&shard, &body);
        assert_eq!(status, 400, "{body}");
        assert!(reason.contains(want), "{body}: {reason}");
    }
}

// AC-5
#[test]
fn a_source_the_shard_cannot_read_fails_it() {
    let shard = shard("cp-bad", DOCS);
    let (status, reason) = refused(
        &shard,
        r#"{"sources":[{"a":{"histogram":{"field":"tag","interval":2}}}]}"#,
    );
    assert_eq!(status, 400);
    assert!(
        reason.contains("not supported for aggregation [histogram]"),
        "{reason}"
    );
    let (status, reason) = refused(&shard, r#"{"sources":[{"a":{"terms":{"field":"x0"}}}]}"#);
    assert_eq!(status, 400);
    assert!(reason.contains("Text fields are not optimised"), "{reason}");
}

// AC-6
#[test]
fn a_size_over_the_bucket_limit_fails_as_too_many_buckets() {
    let shard = shard("cp-limit", 20);
    let (status, reason) = refused(
        &shard,
        r#"{"size":70000,"sources":[{"a":{"terms":{"field":"tag"}}}]}"#,
    );
    assert_eq!(status, 503);
    assert!(
        reason.contains("Trying to create too many buckets"),
        "{reason}"
    );
}

// AC-8
#[test]
fn a_composite_reserves_its_keys_and_ordinals_with_the_hits() {
    let shard = shard("cp-reserve", DOCS);
    let bytes = |sources: &str, size: usize| {
        let body = format!(
            r#"{{"size":0,"aggs":{{"c":{{"composite":{{"size":{size},"sources":[{sources}]}}}}}}}}"#
        );
        let source = crate::dsl::parse_chunks([body.as_bytes()]).expect("parses");
        crate::search::hits_bytes(&source, &shard)
    };
    let keyword = r#"{"a":{"terms":{"field":"tag"}}}"#;
    let long = r#"{"a":{"terms":{"field":"n"}}}"#;
    let agg = |sources: &str, size: usize| {
        let body = format!(
            r#"{{"aggs":{{"c":{{"composite":{{"size":{size},"sources":[{sources}]}}}}}}}}"#
        );
        let source = crate::dsl::parse_chunks([body.as_bytes()]).expect("parses");
        source.aggs.into_iter().next().expect("one")
    };
    // The keys: exactly `state_bytes`, beside a long source of the same size.
    let spec = |sources: &str, size: usize| agg(sources, size).composite.expect("spec");
    let keys = super::composite_collect::state_bytes(&spec(long, 10), 0);
    assert_eq!(keys, 10 * (48 + 96) * 3);
    assert_eq!(
        super::composite_collect::reserved(&shard, &agg(long, 10)),
        0
    );
    // The ordinals of a keyword source: the dictionary's terms and the
    // kept keys' terms, on top of the keys.
    let ordinals = super::composite_collect::reserved(&shard, &agg(keyword, 10));
    assert!(ordinals >= 16 * 16 + 10 * 3 * 2, "{ordinals}");
    assert_eq!(
        bytes(keyword, 10) - bytes(long, 10),
        ordinals,
        "the search reserves the ordinals"
    );
    // The most a request may keep.
    let most = bytes(long, crate::aggs::bucket::BUCKET_LIMIT);
    assert!(most > bytes(long, 10) + 65_000 * 144 * 3 - 10 * 144 * 3 - 1);
}

// AC-11
#[test]
fn scalar_sub_aggregations_run_per_bucket_and_render_after_the_count() {
    let shard = shard("cp-subs", DOCS);
    let body = r#"{"size":0,"aggs":{"c":{"composite":{"size":3,"sources":[{"t":{"terms":{"field":"tag"}}}]},"aggs":{"hi":{"max":{"field":"n"}},"total":{"sum":{"field":"n"}}}}}}"#;
    let Value::Composite(got) = run(&shard, body).expect("searches").remove(0).value else {
        panic!("not a composite");
    };
    let got = *got;
    assert_eq!(
        terms(&got),
        [
            ("t0".to_owned(), 13),
            ("t1".to_owned(), 13),
            ("t10".to_owned(), 12)
        ]
    );
    let reduced = reduce_results(&[&got, &got]).expect("reduces");
    let mut out = Vec::new();
    write_composite(&mut out, &reduced).expect("writes");
    assert_eq!(
        String::from_utf8(out).expect("utf-8"),
        concat!(
            r#""after_key":{"t":"t10"},"buckets":["#,
            r#"{"key":{"t":"t0"},"doc_count":26,"hi":{"value":192.0},"total":{"value":2496.0}},"#,
            r#"{"key":{"t":"t1"},"doc_count":26,"hi":{"value":193.0},"total":{"value":2522.0}},"#,
            r#"{"key":{"t":"t10"},"doc_count":24,"hi":{"value":186.0},"total":{"value":2352.0}}]"#
        )
    );
}

// AC-11
#[test]
fn a_sub_aggregation_is_reserved_with_the_keys() {
    let state = |subs: &str| {
        let body = format!(
            r#"{{"aggs":{{"c":{{"composite":{{"size":10,"sources":[{{"a":{{"terms":{{"field":"n"}}}}}}]}},"aggs":{{{subs}}}}}}}}}"#
        );
        let source = crate::dsl::parse_chunks([body.as_bytes()]).expect("parses");
        crate::aggs::metric::state_bytes(&source.aggs)
    };
    let one = state(r#""m":{"max":{"field":"n"}}"#);
    let two = state(r#""m":{"max":{"field":"n"}},"s":{"sum":{"field":"n"}}"#);
    assert!(two > one, "{two} > {one}");
}

/// The shard of [`shard`] with `tag` stored without doc values, `k0` mapped
/// `wildcard` and a keyword `e` no document holds.
fn odd_shard(name: &str) -> crate::test_shard::TestShard {
    let spec = oss_testkit::index::Spec::new(name, 40)
        .segments_of(20)
        .with_keywords(1)
        .with_empty_keyword();
    let mapping = oss_testkit::index::mapping(&spec)
        .replace(
            r#""tag":{"type":"keyword"}"#,
            r#""tag":{"type":"keyword","doc_values":false}"#,
        )
        .replace(r#""k0":{"type":"keyword"}"#, r#""k0":{"type":"wildcard"}"#);
    crate::test_shard::open_with(&spec, &mapping, &[])
}

// AC-5
#[test]
fn a_source_with_no_doc_values_or_a_wildcard_terms_is_refused() {
    let shard = odd_shard("cp-odd");
    // An unmapped field is no failure: the shard has no bucket for it.
    let none = composite(
        &shard,
        r#"{"sources":[{"a":{"terms":{"field":"nowhere"}}}]}"#,
    );
    assert!(none.buckets.is_empty());
    let cases = [
        (
            r#"{"sources":[{"a":{"terms":{"field":"tag"}}}]}"#,
            "Can't load fielddata on [tag]",
        ),
        (
            r#"{"sources":[{"a":{"terms":{"field":"k0"}}}]}"#,
            "Field [k0] of type [wildcard] is not supported for aggregation [terms]",
        ),
        (
            r#"{"sources":[{"a":{"histogram":{"field":"n","interval":5}}}],"after":{"a":"x"}}"#,
            "For input string: \"x\"",
        ),
    ];
    for (body, want) in cases {
        let (status, reason) = refused(&shard, body);
        assert_eq!(status, 400, "{body}");
        assert!(reason.contains(want), "{body}: {reason}");
    }
}

// AC-4
#[test]
fn a_missing_bucket_keys_the_documents_without_a_value_and_resumes_after_null() {
    let shard = odd_shard("cp-missing");
    for order in ["first", "last"] {
        let src = format!(
            r#""sources":[{{"e":{{"terms":{{"field":"e","missing_bucket":true,"missing_order":"{order}"}}}}}}]"#
        );
        let got = composite(&shard, &format!("{{{src}}}"));
        assert_eq!(got.buckets.len(), 1, "{order}");
        assert!(matches!(got.buckets[0].0[0], KeyPart::Missing), "{order}");
        assert_eq!(got.buckets[0].1, 40, "{order}");
        let after = composite(&shard, &format!(r#"{{{src},"after":{{"e":null}}}}"#));
        assert!(
            after.buckets.is_empty(),
            "{order}: nothing past the missing bucket"
        );
    }
}
