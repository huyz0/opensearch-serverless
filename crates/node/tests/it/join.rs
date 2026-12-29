//! docs/specs/field-join AC-2 to AC-4, end to end: parents and children
//! written through the writer with a join field and searched through the
//! reader. Expected scores come from Lucene's BM25 over the parent-id
//! field, written here.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: test arithmetic is on small numbers; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use crate::suite_rig;

use suite_rig::{Cluster, wait_for};

const MAPPING: &str = r#"{"settings":{"index":{"number_of_shards":1}},"mappings":{"properties":{"j":{"type":"join","relations":{"question":"answer"}},"k":{"type":"keyword"}}}}"#;

/// Questions q1 and q2; answers a1 and a2 to q1, a3 to q2.
const DOCS: [(&str, Option<&str>, &str); 5] = [
    ("q1", None, r#"{"j":"question","k":"x"}"#),
    ("q2", None, r#"{"j":{"name":"question"}}"#),
    ("a1", Some("q1"), r#"{"j":{"name":"answer","parent":"q1"}}"#),
    (
        "a2",
        Some("q1"),
        r#"{"j":{"name":"answer","parent":"q1"},"k":"x"}"#,
    ),
    ("a3", Some("q2"), r#"{"j":{"name":"answer","parent":"q2"}}"#),
];

fn search(cluster: &Cluster, body: &str) -> Result<serde_json::Value, String> {
    let r = cluster.call(0, "POST", "/qa/_search", Some(body));
    if r.status != 200 {
        return Err(r.text());
    }
    serde_json::from_str(&r.text()).map_err(|e| e.to_string())
}

fn hits(cluster: &Cluster, query: &str) -> Result<Vec<(String, f64)>, String> {
    let v = search(
        cluster,
        &format!(r#"{{"size":100,"_source":false,"query":{query}}}"#),
    )?;
    let mut out: Vec<(String, f64)> = v["hits"]["hits"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|h| {
            (
                h["_id"].as_str().expect("id").to_owned(),
                h["_score"].as_f64().unwrap_or(f64::NAN),
            )
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn ids(cluster: &Cluster, query: &str) -> Vec<String> {
    hits(cluster, query)
        .expect(query)
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

fn cluster() -> Cluster {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    let made = cluster.call(0, "PUT", "/qa", Some(MAPPING));
    assert_eq!(made.status, 200, "{}", made.text());
    let mut body = String::new();
    for (id, routing, doc) in DOCS {
        let routing = routing.map_or(String::new(), |r| format!(",\"routing\":\"{r}\""));
        body.push_str(&format!(
            "{{\"index\":{{\"_index\":\"qa\",\"_id\":\"{id}\"{routing}}}}}\n{doc}\n"
        ));
    }
    let r = cluster.call(0, "POST", "/_bulk?refresh=true", Some(&body));
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
    wait_for("the documents are searchable", 40, || {
        hits(&cluster, r#"{"match_all":{}}"#).is_ok_and(|h| h.len() == DOCS.len())
    });
    cluster
}

// docs/specs/field-join AC-2, AC-3, AC-4
#[test]
fn children_are_found_by_their_parent_s_id() {
    let cluster = cluster();
    let mapping = cluster.call(0, "GET", "/qa/_mapping", None).text();
    assert!(
        mapping.contains(
            r#""j":{"type":"join","eager_global_ordinals":true,"relations":{"question":"answer"}}"#
        ),
        "{mapping}"
    );
    // A child written without routing is refused.
    let r = cluster.call(
        0,
        "PUT",
        "/qa/_doc/a9",
        Some(r#"{"j":{"name":"answer","parent":"q1"}}"#),
    );
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(
        r.text().contains("[routing] is missing for join field [j]"),
        "{}",
        r.text()
    );
    // `j#question` holds q1, q2 (their own ids) and the answers' parents:
    // five documents, three of them with `q1`.
    let got = hits(
        &cluster,
        r#"{"parent_id":{"type":"answer","id":"q1","boost":3}}"#,
    )
    .expect("parent_id");
    let idf = (1.0 + (5.0 - 3.0 + 0.5) / (3.0 + 0.5f64)).ln();
    // Docs only, no norms: every document is of the average length 1.
    let want = 3.0 * idf / (1.0 + 1.2);
    assert_eq!(
        got.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
        ["a1", "a2"]
    );
    for (id, score) in &got {
        assert!(
            (score - want).abs() <= 1e-6 * want,
            "{id} scored {score}, want {want}"
        );
    }
    assert_eq!(
        ids(&cluster, r#"{"parent_id":{"type":"answer","id":"q2"}}"#),
        ["a3"]
    );
    let e =
        hits(&cluster, r#"{"parent_id":{"type":"question","id":"q1"}}"#).expect_err("not a child");
    assert!(
        e.contains("[parent_id] no relation found for child [question]"),
        "{e}"
    );
    assert!(
        hits(
            &cluster,
            r#"{"parent_id":{"type":"question","id":"q1","ignore_unmapped":true}}"#
        )
        .expect("ignored")
        .is_empty()
    );
    // AC-4: the join field is an untokenized string field.
    assert_eq!(
        ids(&cluster, r#"{"term":{"j":"answer"}}"#),
        ["a1", "a2", "a3"]
    );
    assert_eq!(ids(&cluster, r#"{"exists":{"field":"j"}}"#).len(), 5);
    assert_eq!(
        ids(&cluster, r#"{"term":{"j#question":"q1"}}"#),
        ["a1", "a2", "q1"]
    );
    let aggs = search(
        &cluster,
        r#"{"size":0,"aggs":{"r":{"terms":{"field":"j"}}}}"#,
    )
    .expect("terms on the join field");
    assert_eq!(
        aggs["aggregations"]["r"]["buckets"],
        serde_json::json!([{"key":"answer","doc_count":3},{"key":"question","doc_count":2}])
    );
}
