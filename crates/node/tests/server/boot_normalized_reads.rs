//! docs/specs/custom-analyzers AC-18: sort, `exists`, `docvalue_fields` and the
//! `terms`, `cardinality` and `value_count` aggregations read a normalised
//! keyword's doc values; every other read of it is a 400.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use super::boot_custom_analyzers::{boot, call};
use oss_testkit::TempDir;

// AC-18
#[test]
fn a_normalised_keyword_sorts_and_aggregates_on_its_normalised_values() {
    let dir = TempDir::new("boot-normalized-reads");
    let node = boot(dir.path());
    let create = r#"{
      "settings": {"analysis": {"normalizer": {"fold": {"type": "custom", "filter": ["lowercase", "asciifolding"]}}}},
      "mappings": {"properties": {
        "k": {"type": "keyword", "normalizer": "fold"},
        "l": {"type": "keyword", "normalizer": "lowercase"},
        "n": {"type": "integer"}}}
    }"#;
    assert_eq!(call(&node, "PUT", "/r", Some(create)).status, 200);
    for (id, k) in [("1", "Foo"), ("2", "FOO"), ("3", "Bär")] {
        let r = call(
            &node,
            "PUT",
            &format!("/r/_doc/{id}?refresh=true"),
            Some(&format!(r#"{{"k":"{k}","l":"{k}","n":{id}}}"#)),
        );
        assert_eq!(r.status, 201, "{}", r.text());
    }
    let ok = |body: &str| {
        let r = call(&node, "POST", "/r/_search", Some(body));
        assert_eq!(r.status, 200, "{body}: {}", r.text());
        r.text()
    };
    for field in ["k", "l"] {
        let lowered = if field == "k" { "bar" } else { "bär" };
        let sorted = ok(&format!(
            r#"{{"sort":[{{"{field}":"asc"}},{{"n":"asc"}}]}}"#
        ));
        let a = sorted
            .find(&format!(r#""sort":["{lowered}""#))
            .expect("bar first");
        let b = sorted.find(r#""sort":["foo""#).expect("foo");
        assert!(a < b, "{sorted}");
        let desc = ok(&format!(r#"{{"sort":[{{"{field}":"desc"}}],"size":1}}"#));
        assert!(desc.contains(r#""sort":["foo"]"#), "{desc}");
        let dv = ok(&format!(
            r#"{{"docvalue_fields":["{field}"],"query":{{"term":{{"n":1}}}}}}"#
        ));
        assert!(dv.contains(&format!(r#""{field}":["foo"]"#)), "{dv}");
        let exists = ok(&format!(
            r#"{{"query":{{"exists":{{"field":"{field}"}}}}}}"#
        ));
        assert!(exists.contains(r#""value":3"#), "{exists}");
        let terms = ok(&format!(
            r#"{{"size":0,"aggs":{{"a":{{"terms":{{"field":"{field}"}}}}}}}}"#
        ));
        assert!(terms.contains(r#""key":"foo","doc_count":2"#), "{terms}");
        let lowered_bucket = format!(r#""key":"{lowered}","doc_count":1"#);
        assert!(terms.contains(&lowered_bucket), "{terms}");
        // An include list matches the normalised values, unnormalised.
        let inc = ok(&format!(
            r#"{{"size":0,"aggs":{{"a":{{"terms":{{"field":"{field}","include":["FOO"]}}}}}}}}"#
        ));
        assert!(!inc.contains(r#""key":"foo""#), "{inc}");
        let card = ok(&format!(
            r#"{{"size":0,"aggs":{{"a":{{"cardinality":{{"field":"{field}"}}}}}}}}"#
        ));
        assert!(card.contains(r#""a":{"value":2}"#), "{card}");
        let count = ok(&format!(
            r#"{{"size":0,"aggs":{{"a":{{"value_count":{{"field":"{field}"}}}}}}}}"#
        ));
        assert!(count.contains(r#""a":{"value":3}"#), "{count}");
    }
    // The fields API writes the normalised value, as stock's fetcher does.
    let fields = ok(r#"{"fields":["k","l"],"query":{"term":{"n":3}}}"#);
    assert!(
        fields.contains(r#""fields":{"k":["bar"],"l":["bär"]}"#)
            || fields.contains(r#""fields":{"l":["bär"],"k":["bar"]}"#),
        "{fields}"
    );
    // Collapse groups by the normalised value: Foo and FOO are one group, and
    // its inner hits are both documents.
    let collapsed = ok(
        r#"{"collapse":{"field":"k","inner_hits":{"name":"same","size":5}},"sort":[{"n":"asc"}]}"#,
    );
    assert_eq!(collapsed.matches(r#""_id":"#).count(), 2 + 3, "{collapsed}");
    assert!(
        collapsed.contains(r#""fields":{"k":["foo"]}"#)
            && collapsed.contains(r#""fields":{"k":["bar"]}"#),
        "{collapsed}"
    );
    assert!(
        collapsed.contains(r#""total":{"value":2,"relation":"eq"}"#),
        "{collapsed}"
    );
    // A composite `terms` source reads the normalised values.
    let composite =
        ok(r#"{"size":0,"aggs":{"a":{"composite":{"sources":[{"s":{"terms":{"field":"k"}}}]}}}}"#);
    assert!(
        composite
            .contains(r#"{"key":{"s":"bar"},"doc_count":1},{"key":{"s":"foo"},"doc_count":2}"#),
        "{composite}"
    );
    // `rare_terms` counts the normalised terms held by few documents, and
    // `significant_terms` ranks them.
    let rare = ok(r#"{"size":0,"aggs":{"a":{"rare_terms":{"field":"k","max_doc_count":1}}}}"#);
    assert!(
        rare.contains(r#""buckets":[{"key":"bar","doc_count":1}]"#),
        "{rare}"
    );
    let significant = ok(
        r#"{"size":0,"query":{"term":{"n":3}},"aggs":{"a":{"significant_terms":{"field":"k","min_doc_count":1}}}}"#,
    );
    assert!(significant.contains(r#""key":"bar""#), "{significant}");
    // A format is refused as on any keyword.
    let r = call(
        &node,
        "POST",
        "/r/_search",
        Some(r#"{"fields":[{"field":"k","format":"x"}]}"#),
    );
    assert_eq!(r.status, 400, "{}", r.text());
    // Every other read stays refused.
    for body in [
        r#"{"size":0,"aggs":{"a":{"min":{"field":"k"}}}}"#,
        r#"{"highlight":{"fields":{"k":{}}},"query":{"match_phrase":{"k":"foo"}}}"#,
    ] {
        let r = call(&node, "POST", "/r/_search", Some(body));
        assert_eq!(r.status, 400, "{body}: {}", r.text());
    }
}
