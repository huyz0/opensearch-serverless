//! docs/specs/query-percolate-indexed AC-1 and AC-2 through REST: a
//! `percolate` of an indexed document reads it with a realtime get and
//! finds what the same document given inline finds; a missing document, a
//! version conflict are refused as Java refuses them. (A document without
//! source cannot be indexed here: `_source` cannot be disabled.)

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::suite_rig;

use serde_json::Value;
use suite_rig::{Cluster, wait_for};

const QUERIES: &str = r#"{"settings":{"index":{"number_of_shards":1}},"mappings":{"properties":{"query":{"type":"percolator"},"tag":{"type":"keyword"}}}}"#;

fn search(cluster: &Cluster, query: &str) -> (u16, Value) {
    let r = cluster.call(
        0,
        "POST",
        "/queries/_search",
        Some(&format!(r#"{{"size":20,"query":{query}}}"#)),
    );
    (r.status, serde_json::from_str(&r.text()).expect("json"))
}

fn ids(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = v["hits"]["hits"]
        .as_array()
        .expect("hits")
        .iter()
        .map(|h| h["_id"].as_str().unwrap_or_default().to_owned())
        .collect();
    out.sort();
    out
}

#[test]
fn an_indexed_document_is_percolated_as_its_source() {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    let made = cluster.call(0, "PUT", "/queries", Some(QUERIES));
    assert_eq!(made.status, 200, "{}", made.text());
    let mut body = String::new();
    for (id, query) in [
        ("a", r#"{"term":{"tag":"a"}}"#),
        ("b", r#"{"term":{"tag":"b"}}"#),
        ("all", r#"{"match_all":{}}"#),
    ] {
        body.push_str(&format!(
            "{{\"index\":{{\"_index\":\"queries\",\"_id\":\"{id}\"}}}}\n{{\"query\":{query}}}\n"
        ));
    }
    let r = cluster.call(0, "POST", "/_bulk?refresh=true", Some(&body));
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
    let made = cluster.call(
        0,
        "PUT",
        "/docs",
        Some(r#"{"settings":{"index":{"number_of_shards":3}}}"#),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    // Not refreshed: the get is realtime.
    for (target, doc) in [
        ("/docs/_doc/1", r#"{"tag":"a"}"#),
        ("/docs/_doc/2?routing=r", r#"{"tag":"b"}"#),
    ] {
        let r = cluster.call(0, "PUT", target, Some(doc));
        assert!(r.status == 200 || r.status == 201, "{}", r.text());
    }

    let inline = r#"{"percolate":{"field":"query","document":{"tag":"a"}}}"#;
    let mut want = Vec::new();
    wait_for("the stored queries are searchable", 40, || {
        let (status, v) = search(&cluster, inline);
        want = if status == 200 { ids(&v) } else { Vec::new() };
        want.len() == 2
    });
    assert_eq!(want, ["a", "all"]);
    let (status, v) = search(
        &cluster,
        r#"{"percolate":{"field":"query","index":"docs","id":"1","version":1,"preference":"_local"}}"#,
    );
    assert_eq!(status, 200, "{v}");
    assert_eq!(ids(&v), want);
    let (status, v) = search(
        &cluster,
        r#"{"percolate":{"field":"query","index":"docs","id":"2","routing":"r"}}"#,
    );
    assert_eq!(status, 200, "{v}");
    assert_eq!(ids(&v), ["all", "b"]);

    for (query, status, kind, reason) in [
        (
            r#"{"percolate":{"field":"query","index":"docs","id":"9"}}"#,
            404,
            "resource_not_found_exception",
            "indexed document [docs/9] couldn't be found",
        ),
        (
            r#"{"percolate":{"field":"query","index":"docs","id":"1","version":2}}"#,
            409,
            "version_conflict_engine_exception",
            "[1]: version conflict, current version [1] is different than the one provided [2]",
        ),
    ] {
        let (got, v) = search(&cluster, query);
        assert_eq!(got, status, "{v}");
        assert_eq!(v["error"]["root_cause"][0]["type"], kind, "{v}");
        assert_eq!(v["error"]["root_cause"][0]["reason"], reason, "{v}");
        assert_eq!(v["status"], status, "{v}");
    }
}
