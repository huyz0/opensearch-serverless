//! docs/specs/search-preference-shards: a `preference` of `_shards:<ids>`
//! narrows `_search`, `_count` and an `_msearch` item to the shards it
//! names, so reading each shard alone reads every document once.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

mod suite_rig;

use std::collections::BTreeSet;

use serde_json::Value;
use suite_rig::{Cluster, wait_for};

const DOCS: usize = 24;

fn json_of(text: &str) -> Value {
    serde_json::from_str(text).expect("json")
}

fn cluster() -> Cluster {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    for (index, shards) in [("three", 3), ("one", 1)] {
        let made = cluster.call(
            0,
            "PUT",
            &format!("/{index}"),
            Some(&format!(
                r#"{{"settings":{{"index":{{"number_of_shards":{shards}}}}},"mappings":{{"properties":{{"n":{{"type":"long"}}}}}}}}"#
            )),
        );
        assert_eq!(made.status, 200, "{}", made.text());
    }
    let mut bulk = String::new();
    for n in 0..DOCS {
        for index in ["three", "one"] {
            bulk.push_str(&format!(
                "{{\"index\":{{\"_index\":\"{index}\",\"_id\":\"d{n}\"}}}}\n{{\"n\":{n}}}\n"
            ));
        }
    }
    let r = cluster.call(0, "POST", "/_bulk?refresh=true", Some(&bulk));
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
    wait_for("the documents are searchable", 40, || {
        ["three", "one"].iter().all(|index| {
            cluster
                .call(0, "GET", &format!("/{index}/_count"), None)
                .text()
                .starts_with(&format!(r#"{{"count":{DOCS},"#))
        })
    });
    cluster
}

fn ids(v: &Value) -> BTreeSet<String> {
    v["hits"]["hits"]
        .as_array()
        .expect("hits")
        .iter()
        .map(|h| h["_id"].as_str().expect("id").to_owned())
        .collect()
}

#[test]
fn each_shard_alone_reads_every_document_once() {
    let cluster = cluster();
    let call =
        |method: &str, target: &str, body: Option<&str>| cluster.call(0, method, target, body);
    let mut seen = BTreeSet::new();
    let mut counted = 0;
    for shard in 0..3 {
        let got = call(
            "GET",
            &format!("/three/_search?size=100&preference=_shards:{shard}|_local"),
            None,
        );
        assert_eq!(got.status, 200, "{}", got.text());
        let v = json_of(&got.text());
        assert_eq!(v["_shards"]["total"], 1, "{v}");
        let mine = ids(&v);
        assert!(
            mine.is_disjoint(&seen),
            "shard {shard} repeats a document: {v}"
        );
        seen.extend(mine);
        let count = json_of(
            &call(
                "GET",
                &format!("/three/_count?preference=_shards:{shard}"),
                None,
            )
            .text(),
        );
        counted += count["count"].as_u64().expect("count");
    }
    assert_eq!(seen.len(), DOCS);
    assert_eq!(counted, DOCS as u64);
    // Two shards at once read their union; an id the index lacks reads none.
    let two = json_of(
        &call(
            "GET",
            "/three/_search?size=100&preference=_shards:0,2,9",
            None,
        )
        .text(),
    );
    assert_eq!(two["_shards"]["total"], 2, "{two}");
    // Any other preference reads every shard, as before.
    let local = json_of(&call("GET", "/three/_search?size=100&preference=_local", None).text());
    assert_eq!(ids(&local).len(), DOCS, "{local}");
}

#[test]
fn a_one_shard_index_and_an_msearch_item_are_narrowed_too() {
    let cluster = cluster();
    let call =
        |method: &str, target: &str, body: Option<&str>| cluster.call(0, method, target, body);
    let zero = json_of(&call("GET", "/one/_search?size=100&preference=_shards:0", None).text());
    assert_eq!(ids(&zero).len(), DOCS, "{zero}");
    let none = json_of(&call("GET", "/one/_search?preference=_shards:1", None).text());
    assert_eq!(none["hits"]["total"]["value"], 0, "{none}");
    assert_eq!(none["_shards"]["total"], 0, "{none}");
    let body = "{\"index\":\"three\",\"preference\":\"_shards:1\"}\n{\"size\":100}\n\
                {\"index\":\"three\"}\n{\"size\":100}\n";
    let m = json_of(&call("POST", "/_msearch", Some(body)).text());
    let one = m["responses"][0]["hits"]["total"]["value"]
        .as_u64()
        .expect("one");
    let all = m["responses"][1]["hits"]["total"]["value"]
        .as_u64()
        .expect("all");
    assert!(one > 0 && one < DOCS as u64, "{m}");
    assert_eq!(all, DOCS as u64, "{m}");
    // An id that is not a number is refused, as stock's parse refuses it.
    let bad = call("GET", "/three/_search?preference=_shards:x", None);
    assert_eq!(bad.status, 400, "{}", bad.text());
    assert!(
        bad.text().contains("number_format_exception"),
        "{}",
        bad.text()
    );
    let bad_item = "{\"index\":\"three\",\"preference\":\"_shards:x\"}\n{}\n";
    let m = call("POST", "/_msearch", Some(bad_item));
    assert!(m.text().contains("number_format_exception"), "{}", m.text());
}

#[test]
fn preference_combines_with_routing_and_spans_several_indexes() {
    let cluster = cluster();
    let call =
        |method: &str, target: &str, body: Option<&str>| cluster.call(0, method, target, body);
    // The shard a routing value routes to, found from a search routed by it.
    let routed = json_of(&call("GET", "/three/_search?size=0&routing=r", None).text());
    assert_eq!(routed["_shards"]["total"], 1, "{routed}");
    let mut kept = None;
    for shard in 0..3 {
        let both = json_of(
            &call(
                "GET",
                &format!("/three/_search?size=0&routing=r&preference=_shards:{shard}"),
                None,
            )
            .text(),
        );
        match both["_shards"]["total"].as_u64() {
            Some(1) => kept = Some(shard),
            Some(0) => {}
            other => panic!("shard {shard}: {other:?} {both}"),
        }
    }
    assert!(
        kept.is_some(),
        "routing and preference share the routed shard"
    );
    // Over two indexes each is narrowed: shard 0 of each.
    let many = json_of(
        &call(
            "GET",
            "/three,one/_search?size=0&preference=_shards:0",
            None,
        )
        .text(),
    );
    assert_eq!(many["_shards"]["total"], 2, "{many}");
    let count = json_of(&call("GET", "/three,one/_count?preference=_shards:0", None).text());
    let one = json_of(&call("GET", "/three/_count?preference=_shards:0", None).text());
    assert_eq!(
        count["count"].as_u64().expect("count"),
        one["count"].as_u64().expect("one") + DOCS as u64,
        "{count}"
    );
    // Narrowed to no shard, a count and an msearch item answer nothing.
    let none = json_of(&call("GET", "/one/_count?preference=_shards:5", None).text());
    assert_eq!(none["count"], 0, "{none}");
    let body = "{\"index\":\"one\",\"preference\":\"_shards:5\"}\n{}\n";
    let m = json_of(&call("POST", "/_msearch", Some(body)).text());
    assert_eq!(m["responses"][0]["hits"]["total"]["value"], 0, "{m}");
    // A view or an asynchronous search would read every shard: refused.
    let pit = call(
        "POST",
        "/three/_search/point_in_time?keep_alive=1m&preference=_shards:0",
        None,
    );
    assert_eq!(pit.status, 501, "{}", pit.text());
    let asynch = call(
        "POST",
        "/three/_plugins/_asynchronous_search?preference=_shards:0",
        Some("{}"),
    );
    assert_eq!(asynch.status, 400, "{}", asynch.text());
}
