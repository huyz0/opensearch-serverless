//! docs/specs/explain-api: `_explain` explains one document on its routed
//! shard as a search with `explain` explains its hit, a document that does
//! not match too, and answers 404 for a missing one.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::suite_rig;

use suite_rig::{Cluster, wait_for};

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).expect("json")
}

#[test]
fn explain_answers_a_documents_explanation_on_its_shard() {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    let made = cluster.call(
        0,
        "PUT",
        "/docs",
        Some(r#"{"settings":{"index":{"number_of_shards":3}},"mappings":{"properties":{"t":{"type":"text"},"n":{"type":"long"}}}}"#),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    let mut bulk = String::new();
    for (id, text) in [
        ("a", "quick brown fox"),
        ("b", "lazy dog"),
        ("c", "quick dog"),
        ("d", "fox"),
    ] {
        bulk.push_str(&format!(
            "{{\"index\":{{\"_index\":\"docs\",\"_id\":\"{id}\"}}}}\n{{\"t\":\"{text}\",\"n\":1}}\n"
        ));
    }
    bulk.push_str(
        "{\"index\":{\"_index\":\"docs\",\"_id\":\"r\",\"routing\":\"k\"}}\n{\"t\":\"quick\"}\n",
    );
    let r = cluster.call(0, "POST", "/_bulk?refresh=true", Some(&bulk));
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
    let query = r#"{"query":{"match":{"t":"quick"}}}"#;
    wait_for("the documents are searchable", 40, || {
        cluster
            .call(0, "POST", "/docs/_count", Some(query))
            .text()
            .starts_with(r#"{"count":3,"#)
    });
    let call =
        |method: &str, target: &str, body: Option<&str>| cluster.call(0, method, target, body);
    let suppressed = call("POST", "/docs/_explain/a?_source=false", Some(query));
    assert_eq!(suppressed.status, 200, "{}", suppressed.text());
    assert!(json(&suppressed.text()).get("get").is_none());
    for opt in ["_source=true", "_source=t", "stored_fields="] {
        assert_eq!(
            call("POST", &format!("/docs/_explain/a?{opt}"), Some(query)).status,
            400
        );
    }
    // A matching document: the explanation a search with explain gives it.
    let explained = call("POST", "/docs/_explain/c", Some(query));
    assert_eq!(explained.status, 200, "{}", explained.text());
    let e = json(&explained.text());
    assert_eq!(
        (e["_index"].as_str(), e["_id"].as_str()),
        (Some("docs"), Some("c"))
    );
    assert_eq!(e["matched"], true, "{e}");
    let hits = json(
        &call(
            "POST",
            "/docs/_search",
            Some(r#"{"explain":true,"query":{"match":{"t":"quick"}}}"#),
        )
        .text(),
    );
    let hit = hits["hits"]["hits"]
        .as_array()
        .expect("hits")
        .iter()
        .find(|h| h["_id"] == "c")
        .map(|h| h["_explanation"].clone())
        .unwrap_or_default();
    assert!(hit.is_object(), "{hits}");
    assert_eq!(e["explanation"], hit, "{e} {hit}");
    // A document that does not match is explained too.
    let missed = json(&call("POST", "/docs/_explain/b", Some(query)).text());
    assert_eq!(missed["matched"], false, "{missed}");
    assert_eq!(
        missed["explanation"]["value"].as_f64(),
        Some(0.0),
        "{missed}"
    );
    assert!(missed["explanation"]["description"].is_string(), "{missed}");
    // `q` is a query too, and GET answers as POST does.
    let by_q = json(&call("GET", "/docs/_explain/a?q=t:fox", None).text());
    assert_eq!(by_q["matched"], true, "{by_q}");
    // A document routed elsewhere is found by its routing.
    let routed = json(&call("POST", "/docs/_explain/r?routing=k", Some(query)).text());
    assert_eq!(routed["matched"], true, "{routed}");
    // A missing document is 404, and says so.
    let gone = call("POST", "/docs/_explain/nope", Some(query));
    assert_eq!(gone.status, 404, "{}", gone.text());
    assert_eq!(
        gone.text(),
        r#"{"_index":"docs","_id":"nope","matched":false}"#
    );
    // What the node does not explain as stock does is refused by name.
    let range = call(
        "POST",
        "/docs/_explain/a",
        Some(r#"{"query":{"range":{"n":{"gte":1}}}}"#),
    );
    assert_eq!(range.status, 400, "{}", range.text());
    assert!(
        range.text().contains("explain of a range"),
        "{}",
        range.text()
    );
    let other = call(
        "POST",
        "/docs/_explain/a",
        Some(r#"{"query":{"match_all":{}},"size":1}"#),
    );
    assert_eq!(other.status, 400, "{}", other.text());
    assert_eq!(call("POST", "/missing/_explain/a", Some(query)).status, 404);
}

#[test]
fn explain_routes_each_document_to_its_own_shard_from_cold() {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    for (index, settings) in [
        ("cold", r#"{"number_of_shards":3}"#),
        (
            "parted",
            r#"{"number_of_shards":3,"routing_partition_size":2}"#,
        ),
    ] {
        let body = format!(r#"{{"settings":{{"index":{settings}}}}}"#);
        let made = cluster.call(0, "PUT", &format!("/{index}"), Some(&body));
        assert_eq!(made.status, 200, "{}", made.text());
    }
    // Twelve ids land on every shard of three, shard 0 among them; one
    // holds a comma, which routes as one value.
    let ids: Vec<String> = (0..12)
        .map(|i| format!("d{i}"))
        .chain(["a,b".to_owned()])
        .collect();
    let mut bulk = String::new();
    for id in &ids {
        bulk.push_str(&format!(
            "{{\"index\":{{\"_index\":\"cold\",\"_id\":\"{id}\"}}}}\n{{\"t\":\"x\"}}\n"
        ));
    }
    for (id, routing) in [("p1", "k1"), ("p2", "k2"), ("p3", "k1")] {
        bulk.push_str(&format!(
            "{{\"index\":{{\"_index\":\"parted\",\"_id\":\"{id}\",\"routing\":\"{routing}\"}}}}\n{{\"t\":\"x\"}}\n"
        ));
    }
    let r = cluster.call(0, "POST", "/_bulk?refresh=true", Some(&bulk));
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
    let query = Some(r#"{"query":{"match":{"t":"x"}}}"#);
    for id in &ids {
        let target = format!("/cold/_explain/{}", id.replace(',', "%2C"));
        let mut last = String::new();
        wait_for("each document is explained", 40, || {
            let r = cluster.call(0, "POST", &target, query);
            last = format!("{} {}", r.status, r.text());
            assert_ne!(r.status, 400, "{target}: {last}");
            r.status == 200
        });
        assert!(last.contains(r#""matched":true"#), "{target}: {last}");
    }
    for (id, routing) in [("p1", "k1"), ("p2", "k2"), ("p3", "k1")] {
        let r = cluster.call(
            0,
            "POST",
            &format!("/parted/_explain/{id}?routing={routing}"),
            query,
        );
        assert_eq!(r.status, 200, "{id}: {}", r.text());
    }
}
