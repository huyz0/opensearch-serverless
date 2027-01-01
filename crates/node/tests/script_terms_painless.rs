//! docs/specs/painless-script-score: a `terms` over a Painless script,
//! compiled by the node, end to end over the compat blobs. A process of its
//! own, because the node's switch is process-wide.

// ARITH: test sizes and counts are small constants; an overflow panics
// the test, which fails it as it should.
#![allow(clippy::arithmetic_side_effects, clippy::disallowed_methods)]

#[path = "support/mod.rs"]
mod support;

use support::{Node, counts, request, start};

fn on() {
    oss_reader::painless_switch::set_native_compile(true);
}

fn aggregate(node: &Node, aggs: &str) -> (u16, String) {
    let body = format!(r#"{{"size":0,"query":{{"match_all":{{}}}},"aggs":{aggs}}}"#);
    let r = request(
        node.addr(),
        "POST",
        "/compat-term/_search",
        Some(body.as_bytes()),
    );
    (r.status, r.text())
}

// AC-11
#[test]
fn a_terms_over_a_number_script_buckets_its_values_as_doubles() {
    on();
    let node = start();
    // Years 2010, 2002, 2002, 2001, 1999, doubled.
    let script = r#""script":{"source":"doc['year'].value * 2","lang":"painless"}"#;
    let (status, text) = aggregate(
        &node,
        &format!(
            r#"{{"t":{{"terms":{{{script},"value_type":"float","size":2}},"aggs":{{"m":{{"max":{{"field":"year"}}}}}}}}}}"#
        ),
    );
    assert_eq!(status, 200, "{text}");
    assert!(
        text.contains(
            r#""sum_other_doc_count":2,"buckets":[{"key":4004.0,"doc_count":2,"m":{"value":2002.0}},{"key":3998.0,"doc_count":1,"m":{"value":1999.0}}]"#
        ),
        "{text}"
    );
    for (body, why) in [
        (
            format!(r#"{{"terms":{{{script},"value_type":"date"}}}}"#),
            "[value_type] of [date]",
        ),
        (
            format!(r#"{{"terms":{{{script},"field":"tag","value_type":"float"}}}}"#),
            "[script] with a [field]",
        ),
        (
            r#"{"terms":{"field":"tag","value_type":"float"}}"#.to_owned(),
            "[value_type]",
        ),
    ] {
        let (status, text) = aggregate(&node, &format!(r#"{{"t":{body}}}"#));
        assert_eq!(status, 400, "{body}: {text}");
        assert!(text.contains(why), "{body}: {text}");
    }
}

// AC-12
#[test]
fn a_terms_over_a_script_without_a_number_type_buckets_its_values_as_strings() {
    on();
    let node = start();
    // Years 2010, 2002, 2002, 2001, 1999.
    for (terms, want) in [
        (
            r#""script":"doc['year'].value % 2 == 0 ? 'even' : 'odd'""#,
            r#""sum_other_doc_count":0,"buckets":[{"key":"even","doc_count":3,"m":{"value":2010.0}},{"key":"odd","doc_count":2,"m":{"value":2001.0}}]"#,
        ),
        // A number as `String.valueOf` writes it, ties by key; `string` asks for the same.
        (
            r#""script":"doc['year'].value","value_type":"string","size":2"#,
            r#""sum_other_doc_count":2,"buckets":[{"key":"2002","doc_count":2,"m":{"value":2002.0}},{"key":"1999","doc_count":1,"m":{"value":1999.0}}]"#,
        ),
        (
            r#""script":"doc['year'].value","order":{"_key":"desc"},"size":1"#,
            r#""sum_other_doc_count":4,"buckets":[{"key":"2010","doc_count":1,"m":{"value":2010.0}}]"#,
        ),
        (
            r#""script":"doc['year'].value","order":{"m":"asc"},"size":1"#,
            r#""sum_other_doc_count":4,"buckets":[{"key":"1999","doc_count":1,"m":{"value":1999.0}}]"#,
        ),
        // A value repeated in one document counts the document once.
        (
            r#""script":"['a', 'a', doc['year'].value > 2001 ? 'new' : 'old']""#,
            r#""sum_other_doc_count":0,"buckets":[{"key":"a","doc_count":5,"m":{"value":2010.0}},{"key":"new","doc_count":3,"m":{"value":2010.0}},{"key":"old","doc_count":2,"m":{"value":2001.0}}]"#,
        ),
    ] {
        let (status, text) = aggregate(
            &node,
            &format!(
                r#"{{"t":{{"terms":{{{terms}}},"aggs":{{"m":{{"max":{{"field":"year"}}}}}}}}}}"#
            ),
        );
        assert_eq!(status, 200, "{terms}: {text}");
        assert!(text.contains(want), "{terms}: {text}");
    }
    // Under a bucket too.
    let (status, text) = aggregate(
        &node,
        r#"{"f":{"filter":{"range":{"year":{"gte":2002}}},"aggs":{"t":{"terms":{"script":"doc['year'].value % 2 == 0 ? 'even' : 'odd'"}}}}}"#,
    );
    assert_eq!(status, 200, "{text}");
    assert!(
        text.contains(r#""buckets":[{"key":"even","doc_count":3}]"#),
        "{text}"
    );
    // Under a keyword `terms` and a `histogram`, every bucket's keys are the script's.
    for parent in [
        r#""terms":{"field":"tag","size":1}"#,
        r#""histogram":{"field":"year","interval":100}"#,
    ] {
        let (status, text) = aggregate(
            &node,
            &format!(
                r#"{{"p":{{{parent},"aggs":{{"t":{{"terms":{{"script":"'y' + doc['year'].value"}}}}}}}}}}"#
            ),
        );
        assert_eq!(status, 200, "{parent}: {text}");
        let keys = text.matches(r#"{"key":"y"#).count();
        assert!(keys > 0, "{parent}: {text}");
        assert!(!text.contains(r#""t":{"doc_count_error_upper_bound":0,"sum_other_doc_count":0,"buckets":[{"key":0"#), "{parent}: {text}");
    }
    // Tied by a sub-aggregation at the shard's cut, the smallest key is kept.
    let (status, text) = aggregate(
        &node,
        r#"{"t":{"terms":{"script":"doc['year'].value","order":{"c":"asc"},"size":1,"shard_size":1},"aggs":{"c":{"value_count":{"field":"year"}}}}}"#,
    );
    assert_eq!(status, 200, "{text}");
    assert!(
        text.contains(r#""buckets":[{"key":"1999","doc_count":1,"c":{"value":1}}]"#),
        "{text}"
    );
    // A null element is the empty key.
    let (status, text) = aggregate(&node, r#"{"t":{"terms":{"script":"['a', null]"}}}"#);
    assert_eq!(status, 200, "{text}");
    assert!(
        text.contains(r#""buckets":[{"key":"","doc_count":5},{"key":"a","doc_count":5}]"#),
        "{text}"
    );
    // An array, a set and a field's values give each of their elements.
    for (script, want) in [
        (
            "new String[] {'x', 'y'}",
            r#""buckets":[{"key":"x","doc_count":5},{"key":"y","doc_count":5}]"#,
        ),
        (
            "new HashSet(['s', 's'])",
            r#""buckets":[{"key":"s","doc_count":5}]"#,
        ),
        (
            "doc['year']",
            r#""buckets":[{"key":"2002","doc_count":2},{"key":"1999","doc_count":1},"#,
        ),
    ] {
        let (status, text) = aggregate(
            &node,
            &format!(r#"{{"t":{{"terms":{{"script":"{script}"}}}}}}"#),
        );
        assert_eq!(status, 200, "{script}: {text}");
        assert!(text.contains(want), "{script}: {text}");
    }
    // A script that gives no value counts nothing; `min_doc_count` 0 is refused.
    let (status, text) = aggregate(&node, r#"{"t":{"terms":{"script":"null"}}}"#);
    assert_eq!(status, 200, "{text}");
    assert!(text.contains(r#""buckets":[]"#), "{text}");
    let (status, text) = aggregate(
        &node,
        r#"{"t":{"terms":{"script":"'a'","min_doc_count":0}}}"#,
    );
    assert_eq!(status, 400, "{text}");
    assert!(
        text.contains("[min_doc_count] of 0 with a [script]"),
        "{text}"
    );
}

// AC-12: the keys cost no request.
#[test]
fn a_terms_over_a_string_script_adds_no_store_request() {
    on();
    let node = start();
    let numbers = r#"{"t":{"terms":{"script":"doc['year'].value","value_type":"double"}}}"#;
    let strings = r#"{"t":{"terms":{"script":"doc['year'].value"}}}"#;
    aggregate(&node, numbers);
    let delta = |aggs: &str| {
        let before = counts(&node.store);
        let (status, text) = aggregate(&node, aggs);
        assert_eq!(status, 200, "{text}");
        counts(&node.store)
            .iter()
            .zip(before.iter())
            .map(|(a, b)| a - b)
            .collect::<Vec<u64>>()
    };
    assert_eq!(delta(strings), delta(numbers));
}
