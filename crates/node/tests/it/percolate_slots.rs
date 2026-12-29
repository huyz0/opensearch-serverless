//! docs/specs/query-percolate-slots AC-1 to AC-3, end to end: each hit a
//! `percolate` query matches carries `_percolator_document_slot`, the given
//! documents its stored query matches, as
//! `PercolatorMatchedSlotSubFetchPhase` writes it.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::suite_rig;

use serde_json::{Value, json};
use suite_rig::{Cluster, wait_for};

const MAPPING: &str = r#"{"settings":{"index":{"number_of_shards":1}},"mappings":{"properties":{"query":{"type":"percolator"},"msg":{"type":"text"},"tag":{"type":"keyword"},"c":{"type":"nested","properties":{"w":{"type":"keyword"}}}}}}"#;

const STORED: &[(&str, &str)] = &[
    ("red_tag", r#"{"query":{"term":{"tag":"red"}}}"#),
    ("plain", r#"{"tag":"red"}"#),
    ("brown", r#"{"query":{"match":{"msg":"brown"}}}"#),
    (
        "child_x",
        r#"{"query":{"nested":{"path":"c","query":{"term":{"c.w":"x"}}}}}"#,
    ),
];

fn search(cluster: &Cluster, body: &str) -> Value {
    let r = cluster.call(0, "POST", "/queries/_search", Some(body));
    assert_eq!(r.status, 200, "{}", r.text());
    serde_json::from_str(&r.text()).expect("json")
}

/// Each hit's id with its `fields`, by id.
fn fields(v: &Value) -> Vec<(String, Value)> {
    let mut out: Vec<(String, Value)> = v["hits"]["hits"]
        .as_array()
        .expect("hits")
        .iter()
        .map(|h| {
            (
                h["_id"].as_str().unwrap_or_default().to_owned(),
                h.get("fields").cloned().unwrap_or(Value::Null),
            )
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn slots(entries: &[(&str, Value)]) -> Vec<(String, Value)> {
    entries
        .iter()
        .map(|(id, v)| ((*id).to_owned(), v.clone()))
        .collect()
}

#[test]
fn each_matched_hit_carries_the_slots_of_the_documents_it_matches() {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    let made = cluster.call(0, "PUT", "/queries", Some(MAPPING));
    assert_eq!(made.status, 200, "{}", made.text());
    // Two refreshes, two segments: the later one's documents are numbered
    // after the earlier one's.
    for part in STORED.chunks(2) {
        let mut body = String::new();
        for (id, doc) in part {
            body.push_str(&format!(
                "{{\"index\":{{\"_index\":\"queries\",\"_id\":\"{id}\"}}}}\n{doc}\n"
            ));
        }
        let r = cluster.call(0, "POST", "/_bulk?refresh=true", Some(&body));
        assert!(r.text().contains("\"errors\":false"), "{}", r.text());
    }
    wait_for("the stored queries are searchable", 40, || {
        let r = cluster.call(0, "POST", "/queries/_search", Some("{}"));
        r.status == 200 && r.text().contains(&format!("\"value\":{}", STORED.len()))
    });

    // One document: slot 0 on every hit it matches.
    let one = search(
        &cluster,
        r#"{"query":{"percolate":{"field":"query","document":{"msg":"brown fox","tag":"red"}}}}"#,
    );
    assert_eq!(
        fields(&one),
        slots(&[
            ("brown", json!({"_percolator_document_slot":[0]})),
            ("red_tag", json!({"_percolator_document_slot":[0]})),
        ])
    );

    // Several documents, one with nested objects ahead of the next root:
    // a slot is a root's place in the request, not its place in the segment.
    let docs = r#"[{"msg":"brown"},{"c":[{"w":"x"},{"w":"y"}]},{"tag":"red","c":[{"w":"x"}]},{"msg":"the brown dog"}]"#;
    let many = search(
        &cluster,
        &format!(r#"{{"query":{{"percolate":{{"field":"query","documents":{docs}}}}}}}"#),
    );
    assert_eq!(
        fields(&many),
        slots(&[
            ("brown", json!({"_percolator_document_slot":[0,3]})),
            ("child_x", json!({"_percolator_document_slot":[1,2]})),
            ("red_tag", json!({"_percolator_document_slot":[2]})),
        ])
    );

    // Several percolates: each field carries its `name`, the field's by
    // default, and a hit only the other matched carries none of it.
    let two = search(
        &cluster,
        &format!(
            r#"{{"query":{{"bool":{{"should":[
                {{"percolate":{{"field":"query","name":"a","document":{{"msg":"brown"}}}}}},
                {{"percolate":{{"field":"query","documents":{docs}}}}},
                {{"ids":{{"values":["plain"]}}}}
            ]}}}}}}"#
        ),
    );
    assert_eq!(
        fields(&two),
        slots(&[
            (
                "brown",
                json!({"_percolator_document_slot_a":[0],"_percolator_document_slot_query":[0,3]})
            ),
            ("child_x", json!({"_percolator_document_slot_query":[1,2]})),
            ("plain", Value::Null),
            ("red_tag", json!({"_percolator_document_slot_query":[2]})),
        ])
    );

    // A percolate under `must_not` is not counted, as Lucene's visitor does
    // not enter it: the field stays bare.
    let negated = search(
        &cluster,
        &format!(
            r#"{{"query":{{"bool":{{
                "must":[{{"percolate":{{"field":"query","documents":{docs}}}}}],
                "must_not":[{{"percolate":{{"field":"query","name":"b","document":{{"tag":"red"}}}}}}]
            }}}}}}"#
        ),
    );
    assert_eq!(
        fields(&negated),
        slots(&[
            ("brown", json!({"_percolator_document_slot":[0,3]})),
            ("child_x", json!({"_percolator_document_slot":[1,2]})),
        ])
    );

    // Two percolates of one name write one field: the later one visited,
    // a `should` after a `must`, takes the hits it matches.
    let same_body = format!(
        r#"{{"query":{{"bool":{{
                "should":[{{"percolate":{{"field":"query","documents":{docs}}}}}],
                "must":[{{"percolate":{{"field":"query","document":{{"msg":"brown","c":[{{"w":"x"}}]}}}}}}]
            }}}}}}"#
    );
    let raw = cluster
        .call(0, "POST", "/queries/_search", Some(&same_body))
        .text();
    assert_eq!(
        raw.matches("_percolator_document_slot_query").count(),
        2,
        "one field a hit: {raw}"
    );
    let same = search(&cluster, &same_body);
    assert_eq!(
        fields(&same),
        slots(&[
            ("brown", json!({"_percolator_document_slot_query":[0,3]})),
            ("child_x", json!({"_percolator_document_slot_query":[1,2]})),
        ])
    );

    // A page after the first, in index order (red_tag, brown, child_x):
    // the slots follow the hits.
    let paged = search(
        &cluster,
        &format!(
            r#"{{"from":1,"size":1,"sort":["_doc"],"query":{{"percolate":{{"field":"query","documents":{docs}}}}}}}"#
        ),
    );
    assert_eq!(
        fields(&paged),
        slots(&[("brown", json!({"_percolator_document_slot":[0,3]}))])
    );

    // An index without nested objects: a slot is the document's place.
    let made = cluster.call(
        0,
        "PUT",
        "/flat",
        Some(r#"{"settings":{"index":{"number_of_shards":1}},"mappings":{"properties":{"query":{"type":"percolator"},"msg":{"type":"text"}}}}"#),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    let r = cluster.call(
        0,
        "POST",
        "/_bulk?refresh=true",
        Some("{\"index\":{\"_index\":\"flat\",\"_id\":\"fox\"}}\n{\"query\":{\"match\":{\"msg\":\"fox\"}}}\n"),
    );
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
    let flat = cluster.call(
        0,
        "POST",
        "/flat/_search",
        Some(r#"{"query":{"percolate":{"field":"query","documents":[{"msg":"a"},{"msg":"fox"},{"msg":"b fox"}]}}}"#),
    );
    assert_eq!(flat.status, 200, "{}", flat.text());
    assert_eq!(
        fields(&serde_json::from_str(&flat.text()).expect("json")),
        slots(&[("fox", json!({"_percolator_document_slot":[1,2]}))])
    );
}
