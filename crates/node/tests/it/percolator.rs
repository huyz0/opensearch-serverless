//! docs/specs/query-percolate AC-2, end to end: a stored query is checked by
//! the writer as `PercolatorFieldMapper.parse` checks it, so a bad one fails
//! the index request; and docs/specs/query-percolate-extract AC-7: a field
//! the mapping lacks is refused unless the index maps it as text, and a
//! stored script by id is refused.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::suite_rig;

use suite_rig::{Cluster, wait_for};

const MAPPING: &str = r#"{"settings":{"index":{"number_of_shards":1}},"mappings":{"properties":{"query":{"type":"percolator"},"k":{"type":"keyword"},"n":{"type":"long"}}}}"#;

fn cluster() -> Cluster {
    cluster_with(MAPPING)
}

fn cluster_with(body: &str) -> Cluster {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    let made = cluster.call(0, "PUT", "/queries", Some(body));
    assert_eq!(made.status, 200, "{}", made.text());
    cluster
}

/// The error of a refused index request.
fn refused(cluster: &Cluster, id: &str, body: &str) -> serde_json::Value {
    let r = cluster.call(0, "PUT", &format!("/queries/_doc/{id}"), Some(body));
    assert_eq!(r.status, 400, "{body}: {}", r.text());
    let v: serde_json::Value = serde_json::from_str(&r.text()).expect("json");
    v["error"].clone()
}

fn put(cluster: &Cluster, id: &str, body: &str) {
    let r = cluster.call(
        0,
        "PUT",
        &format!("/queries/_doc/{id}?refresh=true"),
        Some(body),
    );
    assert_eq!(r.status, 201, "{body}: {}", r.text());
}

/// The ids of the stored queries `document` matches.
fn percolate(cluster: &Cluster, document: &str) -> Vec<String> {
    let body = format!(r#"{{"query":{{"percolate":{{"field":"query","document":{document}}}}}}}"#);
    let r = cluster.call(0, "POST", "/queries/_search", Some(&body));
    assert_eq!(r.status, 200, "{}", r.text());
    let v: serde_json::Value = serde_json::from_str(&r.text()).expect("json");
    let mut ids: Vec<String> = v["hits"]["hits"]
        .as_array()
        .expect("hits")
        .iter()
        .map(|h| h["_id"].as_str().unwrap_or_default().to_owned())
        .collect();
    ids.sort();
    ids
}

#[test]
fn a_field_the_mapping_lacks_and_a_stored_script_are_refused() {
    let cluster = cluster();
    let e = refused(&cluster, "1", r#"{"query":{"term":{"missing":"x"}}}"#);
    assert_eq!(e["type"], "mapper_parsing_exception", "{e}");
    assert_eq!(e["caused_by"]["type"], "query_shard_exception", "{e}");
    assert_eq!(
        e["caused_by"]["reason"], "No field mapping can be found for the field with name [missing]",
        "{e}"
    );
    let e = refused(
        &cluster,
        "2",
        r#"{"query":{"script":{"script":{"id":"s"}}}}"#,
    );
    assert_eq!(e["caused_by"]["type"], "illegal_argument_exception", "{e}");
    assert!(e.to_string().contains("stored script [s]"), "{e}");
    // `exists` on a missing field is refused too; a pattern is Java's
    // lenient lookup.
    let e = refused(&cluster, "5", r#"{"query":{"exists":{"field":"missing"}}}"#);
    assert_eq!(e["caused_by"]["type"], "query_shard_exception", "{e}");
    put(&cluster, "3", r#"{"query":{"exists":{"field":"mi*"}}}"#);
    put(&cluster, "4", r#"{"query":{"term":{"k":"x"}}}"#);
    assert_eq!(percolate(&cluster, r#"{"k":"x"}"#), ["4"]);
}

#[test]
fn a_missing_field_is_read_as_text_under_the_setting() {
    let cluster = cluster_with(
        r#"{"settings":{"index":{"number_of_shards":1,"percolator":{"map_unmapped_fields_as_text":true}}},"mappings":{"properties":{"query":{"type":"percolator"},"k":{"type":"keyword"}}}}"#,
    );
    put(
        &cluster,
        "words",
        r#"{"query":{"match":{"msg":"Brown Fox"}}}"#,
    );
    put(&cluster, "late", r#"{"query":{"match":{"late":"x"}}}"#);
    assert_eq!(percolate(&cluster, r#"{"msg":"the brown dog"}"#), ["words"]);
    assert!(percolate(&cluster, r#"{"msg":"a red dog"}"#).is_empty());
    // A later mapping makes the field a keyword; the stored query still
    // matches the value.
    let mapped = cluster.call(
        0,
        "PUT",
        "/queries/_mapping",
        Some(r#"{"properties":{"late":{"type":"keyword"}}}"#),
    );
    assert_eq!(mapped.status, 200, "{}", mapped.text());
    assert_eq!(percolate(&cluster, r#"{"late":"x"}"#), ["late"]);
}

#[test]
fn a_stored_query_is_checked_when_it_is_indexed() {
    let cluster = cluster();
    let ok = cluster.call(
        0,
        "PUT",
        "/queries/_doc/1?refresh=true",
        Some(
            r#"{"query":{"bool":{"must":{"match":{"k":"x"}},"filter":{"range":{"n":{"gte":3}}}}}}"#,
        ),
    );
    assert_eq!(ok.status, 201, "{}", ok.text());
    let bad = cluster.call(0, "PUT", "/queries/_doc/2", Some(r#"{"query":{"bad":{}}}"#));
    assert_eq!(bad.status, 400, "{}", bad.text());
    let body: serde_json::Value = serde_json::from_str(&bad.text()).expect("json");
    assert_eq!(body["error"]["type"], "mapper_parsing_exception", "{body}");
    assert_eq!(body["error"]["reason"], "failed to parse", "{body}");
    assert_eq!(
        body["error"]["caused_by"]["type"], "parsing_exception",
        "{body}"
    );
    let two = cluster.call(
        0,
        "PUT",
        "/queries/_doc/3",
        Some(r#"{"query":[{"match_all":{}},{"match_all":{}}]}"#),
    );
    assert_eq!(two.status, 400, "{}", two.text());
    assert!(
        two.text()
            .contains("a document can only contain one percolator query"),
        "{}",
        two.text()
    );
    let got = cluster.call(0, "GET", "/queries/_doc/1", None);
    assert_eq!(got.status, 200, "{}", got.text());
    assert!(
        got.text().contains(r#""range":{"n":{"gte":3}}"#),
        "{}",
        got.text()
    );
    // Plain documents number their fields for the fast path; a document
    // with a query still takes the checked parse.
    for id in ["4", "5"] {
        let plain = cluster.call(
            0,
            "PUT",
            &format!("/queries/_doc/{id}"),
            Some(r#"{"k":"y","n":1}"#),
        );
        assert_eq!(plain.status, 201, "{}", plain.text());
    }
    let after = cluster.call(
        0,
        "PUT",
        "/queries/_doc/6",
        Some(r#"{"k":"z","n":2,"query":{"bad":{}}}"#),
    );
    assert_eq!(after.status, 400, "{}", after.text());
    let missing = cluster.call(0, "GET", "/queries/_doc/2", None);
    assert_eq!(missing.status, 404, "{}", missing.text());
}

#[test]
fn exists_reads_typed_objects_and_source_is_not_searchable() {
    let cluster = cluster_with(
        r#"{"settings":{"index":{"number_of_shards":1}},"mappings":{"properties":{"query":{"type":"percolator"},"o":{"type":"object","properties":{"a":{"type":"keyword"}}},"e":{"type":"object"}}}}"#,
    );
    // An object, typed or not, names its sub-fields; one with none matches
    // nothing.
    put(&cluster, "has_o", r#"{"query":{"exists":{"field":"o"}}}"#);
    put(&cluster, "has_e", r#"{"query":{"exists":{"field":"e"}}}"#);
    assert_eq!(percolate(&cluster, r#"{"o":{"a":"x"}}"#), ["has_o"]);
    assert!(percolate(&cluster, r#"{"e":{}}"#).is_empty());
    // `_source` is stored, not indexed: refused when stored and when searched.
    let e = refused(&cluster, "src", r#"{"query":{"term":{"_source":"x"}}}"#);
    assert_eq!(e["caused_by"]["type"], "query_shard_exception", "{e}");
    assert_eq!(
        e["caused_by"]["reason"], "The _source field is not searchable",
        "{e}"
    );
    let r = cluster.call(
        0,
        "POST",
        "/queries/_search",
        Some(r#"{"query":{"exists":{"field":"_source"}}}"#),
    );
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(
        r.text().contains("The _source field is not searchable"),
        "{}",
        r.text()
    );
    // A search on the typed object reads its sub-field too.
    let r = cluster.call(
        0,
        "POST",
        "/queries/_search",
        Some(r#"{"query":{"exists":{"field":"o"}}}"#),
    );
    assert_eq!(r.status, 200, "{}", r.text());
}
