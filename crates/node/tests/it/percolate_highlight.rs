//! docs/specs/query-percolate-highlight AC-1 to AC-4, end to end: a search
//! with a `percolate` query and `highlight` highlights each matched slot's
//! given document with the hit's stored query, as
//! `PercolatorHighlightSubFetchPhase` does, on one shard and through the
//! coordinator over two.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::suite_rig;

use serde_json::{Value, json};
use suite_rig::{Cluster, wait_for};

const MAPPINGS: &str =
    r#""mappings":{"properties":{"query":{"type":"percolator"},"msg":{"type":"text"}}}"#;

const STORED: &[(&str, &str)] = &[
    (
        "brown",
        r#"{"query":{"match":{"msg":"brown"}},"msg":"brown note"}"#,
    ),
    ("fox", r#"{"query":{"match":{"msg":"fox"}}}"#),
];

const DOCS: &str = r#"[{"msg":"a brown"},{"msg":"c"},{"msg":"brown fox"}]"#;

/// Each hit's id with its `highlight`, by id.
fn highlights(cluster: &Cluster, index: &str, body: &str) -> Vec<(String, Value)> {
    let r = cluster.call(0, "POST", &format!("/{index}/_search"), Some(body));
    assert_eq!(r.status, 200, "{}", r.text());
    let v: Value = serde_json::from_str(&r.text()).expect("json");
    let mut out: Vec<(String, Value)> = v["hits"]["hits"]
        .as_array()
        .expect("hits")
        .iter()
        .map(|h| {
            (
                h["_id"].as_str().unwrap_or_default().to_owned(),
                h.get("highlight").cloned().unwrap_or(Value::Null),
            )
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn expect(entries: &[(&str, Value)]) -> Vec<(String, Value)> {
    entries
        .iter()
        .map(|(id, v)| ((*id).to_owned(), v.clone()))
        .collect()
}

fn index(cluster: &Cluster, name: &str, shards: u32) {
    let body = format!(r#"{{"settings":{{"index":{{"number_of_shards":{shards}}}}},{MAPPINGS}}}"#);
    let made = cluster.call(0, "PUT", &format!("/{name}"), Some(&body));
    assert_eq!(made.status, 200, "{}", made.text());
    let mut bulk = String::new();
    for (id, doc) in STORED {
        bulk.push_str(&format!(
            "{{\"index\":{{\"_index\":\"{name}\",\"_id\":\"{id}\"}}}}\n{doc}\n"
        ));
    }
    let r = cluster.call(0, "POST", "/_bulk?refresh=true", Some(&bulk));
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
    wait_for("the stored queries are searchable", 40, || {
        let r = cluster.call(0, "POST", &format!("/{name}/_search"), Some("{}"));
        r.status == 200 && r.text().contains(&format!("\"value\":{}", STORED.len()))
    });
}

#[test]
fn each_matched_slot_is_highlighted_with_the_hits_stored_query() {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    index(&cluster, "one", 1);
    index(&cluster, "two", 2);
    let hl = r#""highlight":{"fields":{"msg":{}}}"#;

    for name in ["one", "two"] {
        // One document: its fields under their own names.
        let one = highlights(
            &cluster,
            name,
            &format!(
                r#"{{"query":{{"percolate":{{"field":"query","document":{{"msg":"brown fox"}}}}}},{hl}}}"#
            ),
        );
        assert_eq!(
            one,
            expect(&[
                ("brown", json!({"msg":["<em>brown</em> fox"]})),
                ("fox", json!({"msg":["brown <em>fox</em>"]})),
            ]),
            "{name}"
        );

        // Several documents: each matched slot's fields, by slot.
        let many = highlights(
            &cluster,
            name,
            &format!(r#"{{"query":{{"percolate":{{"field":"query","documents":{DOCS}}}}},{hl}}}"#),
        );
        assert_eq!(
            many,
            expect(&[
                (
                    "brown",
                    json!({"0_msg":["a <em>brown</em>"],"2_msg":["<em>brown</em> fox"]})
                ),
                ("fox", json!({"2_msg":["brown <em>fox</em>"]})),
            ]),
            "{name}"
        );

        // Several percolates: each prefixed by its name, the field's by
        // default.
        let two = highlights(
            &cluster,
            name,
            &format!(
                r#"{{"query":{{"bool":{{"should":[
                    {{"percolate":{{"field":"query","name":"a","document":{{"msg":"brown"}}}}}},
                    {{"percolate":{{"field":"query","documents":{DOCS}}}}}
                ]}}}},{hl}}}"#
            ),
        );
        assert_eq!(
            two,
            expect(&[
                (
                    "brown",
                    json!({
                        "a_msg":["<em>brown</em>"],
                        "query_0_msg":["a <em>brown</em>"],
                        "query_2_msg":["<em>brown</em> fox"]
                    })
                ),
                ("fox", json!({"query_2_msg":["brown <em>fox</em>"]})),
            ]),
            "{name}"
        );

        // The hit's own field of the same name is replaced by the
        // document's, as `HashMap.put` replaces it; a hit with nothing of
        // its own still gets the document's.
        let merged = highlights(
            &cluster,
            name,
            &format!(
                r#"{{"query":{{"bool":{{
                    "must":[{{"percolate":{{"field":"query","document":{{"msg":"brown fox"}}}}}}],
                    "should":[{{"match":{{"msg":"note"}}}}]
                }}}},{hl}}}"#
            ),
        );
        assert_eq!(
            merged,
            expect(&[
                ("brown", json!({"msg":["<em>brown</em> fox"]})),
                ("fox", json!({"msg":["brown <em>fox</em>"]})),
            ]),
            "{name}"
        );

        // A hit's own highlight under a name no document shows is kept.
        let kept = highlights(
            &cluster,
            name,
            &format!(
                r#"{{"query":{{"bool":{{
                    "must":[{{"percolate":{{"field":"query","documents":{DOCS}}}}}],
                    "should":[{{"match":{{"msg":"note"}}}}]
                }}}},{hl}}}"#
            ),
        );
        assert_eq!(
            kept,
            expect(&[
                (
                    "brown",
                    json!({
                        "msg":["brown <em>note</em>"],
                        "0_msg":["a <em>brown</em>"],
                        "2_msg":["<em>brown</em> fox"]
                    })
                ),
                ("fox", json!({"2_msg":["brown <em>fox</em>"]})),
            ]),
            "{name}"
        );

        // A percolate under `must_not` is not counted: the names stay bare.
        let negated = highlights(
            &cluster,
            name,
            &format!(
                r#"{{"query":{{"bool":{{
                    "must":[{{"percolate":{{"field":"query","document":{{"msg":"brown fox"}}}}}}],
                    "must_not":[{{"percolate":{{"field":"query","name":"b","document":{{"msg":"zzz"}}}}}}]
                }}}},{hl}}}"#
            ),
        );
        assert_eq!(
            negated,
            expect(&[
                ("brown", json!({"msg":["<em>brown</em> fox"]})),
                ("fox", json!({"msg":["brown <em>fox</em>"]})),
            ]),
            "{name}"
        );

        // The names come out as Java's HashMap writes them, not as they were
        // put: msg and 5_msg share bucket 0 in put order, 2_msg is bucket 9.
        let six = r#"[{"msg":"c"},{"msg":"c"},{"msg":"a brown"},{"msg":"c"},{"msg":"c"},{"msg":"brown d"}]"#;
        let body = format!(
            r#"{{"query":{{"bool":{{
                "must":[{{"percolate":{{"field":"query","documents":{six}}}}}],
                "should":[{{"match":{{"msg":"note"}}}}]
            }}}},{hl}}}"#
        );
        let r = cluster.call(0, "POST", &format!("/{name}/_search"), Some(&body));
        assert_eq!(r.status, 200, "{}", r.text());
        let raw = r.text();
        let hit = raw.find("\"_id\":\"brown\"").expect("the brown hit");
        let from = hit + raw[hit..].find("\"highlight\":{").expect("its highlight");
        let to = from + raw[from..].find('}').expect("its end");
        assert_eq!(
            &raw[from..=to],
            r#""highlight":{"msg":["brown <em>note</em>"],"5_msg":["<em>brown</em> d"],"2_msg":["a <em>brown</em>"]}"#,
            "{name}"
        );
    }

    // The slots and the fields API share one `fields` object a hit.
    let body = r#"{"query":{"percolate":{"field":"query","document":{"msg":"brown fox"}}},"fields":["msg"]}"#;
    let r = cluster.call(0, "POST", "/one/_search", Some(body));
    assert_eq!(r.status, 200, "{}", r.text());
    let raw = r.text();
    // serde keeps the last of two keys, so each hit's raw text is counted.
    let hits: Vec<&str> = raw.split("\"_id\":").skip(1).collect();
    assert_eq!(hits.len(), 2, "{raw}");
    for hit in &hits {
        assert_eq!(hit.matches("\"fields\":{").count(), 1, "{raw}");
    }
    let v: Value = serde_json::from_str(&raw).expect("json");
    let fields_of = |id: &str| {
        v["hits"]["hits"]
            .as_array()
            .expect("hits")
            .iter()
            .find(|h| h["_id"] == id)
            .map(|h| h["fields"].clone())
            .expect("the hit")
    };
    assert_eq!(
        fields_of("brown"),
        json!({"_percolator_document_slot":[0],"msg":["brown note"]}),
        "{raw}"
    );
    assert_eq!(
        fields_of("fox"),
        json!({"_percolator_document_slot":[0]}),
        "{raw}"
    );

    // A matched stored query the highlighter cannot read is refused before
    // the response starts; without highlighting the search is served.
    let made = cluster.call(
        0,
        "PUT",
        "/odd",
        Some(&format!(
            r#"{{"settings":{{"index":{{"number_of_shards":1}}}},{MAPPINGS}}}"#
        )),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    let r = cluster.call(
        0,
        "POST",
        "/_bulk?refresh=true",
        Some("{\"index\":{\"_index\":\"odd\",\"_id\":\"iv\"}}\n{\"query\":{\"intervals\":{\"msg\":{\"match\":{\"query\":\"brown\"}}}}}\n"),
    );
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
    let plain = r#"{"query":{"percolate":{"field":"query","document":{"msg":"brown fox"}}}}"#;
    wait_for("the stored query is searchable", 40, || {
        let r = cluster.call(0, "POST", "/odd/_search", Some(plain));
        r.status == 200 && r.text().contains("\"value\":1")
    });
    let refused = cluster.call(
        0,
        "POST",
        "/odd/_search",
        Some(&format!(
            r#"{{"query":{{"percolate":{{"field":"query","document":{{"msg":"brown fox"}}}}}},{hl}}}"#
        )),
    );
    assert_eq!(refused.status, 400, "{}", refused.text());
    assert!(
        refused
            .text()
            .contains("highlighting an [intervals] query is not supported"),
        "{}",
        refused.text()
    );
}
