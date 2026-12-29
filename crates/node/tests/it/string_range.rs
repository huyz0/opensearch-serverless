//! docs/specs/query-string-range AC-1 to AC-4, end to end: a range query on
//! a `text` or `keyword` field matches the documents with a term in its
//! bounds, as `StringFieldType.rangeQuery` builds it, through `range`,
//! `query_string` and `span_multi`.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::suite_rig;

use serde_json::Value;
use suite_rig::{Cluster, wait_for};

const MAPPING: &str = r#"{"settings":{"index":{"number_of_shards":1}},"mappings":{"properties":{"tag":{"type":"keyword"},"title":{"type":"text"}}}}"#;

const DOCS: &[(&str, &str)] = &[
    ("a", r#"{"tag":"apple","title":"Brown Fox"}"#),
    ("b", r#"{"tag":"banana","title":"quick dog"}"#),
    ("c", r#"{"tag":"cherry","title":"lazy cat"}"#),
    ("d", r#"{"tag":"10"}"#),
    ("e", r#"{"tag":"9"}"#),
];

/// The ids the query matches, sorted, and each hit's score.
fn matched(cluster: &Cluster, query: &str) -> (Vec<String>, Vec<f64>) {
    let body = format!(r#"{{"size":10,"query":{query}}}"#);
    let r = cluster.call(0, "POST", "/words/_search", Some(&body));
    assert_eq!(r.status, 200, "{query}: {}", r.text());
    let v: Value = serde_json::from_str(&r.text()).expect("json");
    let hits = v["hits"]["hits"].as_array().expect("hits");
    let mut ids: Vec<String> = hits
        .iter()
        .map(|h| h["_id"].as_str().unwrap_or_default().to_owned())
        .collect();
    ids.sort();
    let scores = hits.iter().filter_map(|h| h["_score"].as_f64()).collect();
    (ids, scores)
}

fn ids(cluster: &Cluster, query: &str) -> Vec<String> {
    matched(cluster, query).0
}

fn want(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn a_range_on_a_string_field_matches_the_terms_in_its_bounds() {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    let made = cluster.call(0, "PUT", "/words", Some(MAPPING));
    assert_eq!(made.status, 200, "{}", made.text());
    let mut bulk = String::new();
    for (id, doc) in DOCS {
        bulk.push_str(&format!(
            "{{\"index\":{{\"_index\":\"words\",\"_id\":\"{id}\"}}}}\n{doc}\n"
        ));
    }
    let r = cluster.call(0, "POST", "/_bulk?refresh=true", Some(&bulk));
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
    wait_for("the documents are searchable", 40, || {
        let r = cluster.call(0, "POST", "/words/_search", Some("{}"));
        r.status == 200 && r.text().contains(&format!("\"value\":{}", DOCS.len()))
    });

    // AC-1: a keyword's values by byte order, each hit scored the boost.
    let (got, scores) = matched(
        &cluster,
        r#"{"range":{"tag":{"gte":"b","lt":"c","boost":2}}}"#,
    );
    assert_eq!(got, want(&["b"]));
    assert_eq!(scores, vec![2.0]);
    assert_eq!(
        ids(&cluster, r#"{"range":{"tag":{"gt":"banana"}}}"#),
        want(&["c"])
    );
    assert_eq!(
        ids(&cluster, r#"{"range":{"tag":{"lte":"apple"}}}"#),
        want(&["a", "d", "e"])
    );
    let (got, scores) = matched(&cluster, r#"{"range":{"tag":{"lt":"banana"}}}"#);
    assert_eq!(got, want(&["a", "d", "e"]));
    assert!(scores.iter().all(|s| *s == 1.0), "{scores:?}");
    // A numeric bound compares as its text: "9" sorts after "2".
    assert_eq!(
        ids(&cluster, r#"{"range":{"tag":{"gte":10,"lt":2}}}"#),
        want(&["d"])
    );

    // docs/specs/query-range-relation AC-2: a relation off a range field changes nothing.
    assert_eq!(
        ids(
            &cluster,
            r#"{"range":{"tag":{"gte":"b","lt":"c","relation":"within"}}}"#
        ),
        want(&["b"])
    );
    let body = r#"{"query":{"range":{"tag":{"gte":"b","relation":"disjoint"}}}}"#;
    let r = cluster.call(0, "POST", "/words/_search", Some(body));
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(
        r.text()
            .contains("[range] query does not support relation [disjoint]"),
        "{}",
        r.text()
    );

    // AC-2: a text field's indexed terms, the bounds not analysed.
    assert_eq!(
        ids(&cluster, r#"{"range":{"title":{"gte":"c","lt":"e"}}}"#),
        want(&["b", "c"])
    );
    assert_eq!(
        ids(&cluster, r#"{"range":{"title":{"gte":"A","lt":"Z"}}}"#),
        want(&[])
    );

    // AC-3: query_string lowercases a text field's bounds, not a keyword's.
    let qs = |q: &str| format!(r#"{{"query_string":{{"query":"{q}"}}}}"#);
    assert_eq!(ids(&cluster, &qs("title:[C TO E}")), want(&["b", "c"]));
    assert_eq!(ids(&cluster, &qs("title:>=Q")), want(&["b"]));
    assert_eq!(ids(&cluster, &qs("tag:[Apple TO Banana]")), want(&[]));
    assert_eq!(
        ids(&cluster, &qs("tag:[apple TO banana]")),
        want(&["a", "b"])
    );
    // A named analyzer normalizes a keyword's bounds as well.
    let forced = r#"{"query_string":{"query":"tag:[Apple TO Banana]","analyzer":"standard"}}"#;
    assert_eq!(ids(&cluster, forced), want(&["a", "b"]));

    // AC-4: span_multi over a text range; over a keyword range, refused.
    let span = |inner: &str| format!(r#"{{"span_multi":{{"match":{inner}}}}}"#);
    assert_eq!(
        ids(
            &cluster,
            &span(r#"{"range":{"title":{"gte":"c","lt":"e"}}}"#)
        ),
        want(&["b", "c"])
    );
    let body = format!(
        r#"{{"query":{}}}"#,
        span(r#"{"range":{"tag":{"gte":"a"}}}"#)
    );
    let r = cluster.call(0, "POST", "/words/_search", Some(&body));
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(
        r.text()
            .contains("a [range] query inside [span_multi] is not supported by this node yet"),
        "{}",
        r.text()
    );
}
