//! docs/specs/query-terms-lookup AC-5: a `terms` lookup through REST, over
//! an index of three shards, reading a document its index has not
//! refreshed yet.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::suite_rig;

use suite_rig::{Cluster, wait_for};

const TWEETS: &str = r#"{"settings":{"index":{"number_of_shards":3}},"mappings":{"properties":{"user":{"type":"keyword"}}}}"#;

fn ids(text: &str) -> Vec<String> {
    let v: serde_json::Value = serde_json::from_str(text).expect("json");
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
fn a_terms_lookup_matches_the_values_of_the_document_it_reads() {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    let made = cluster.call(0, "PUT", "/tweets", Some(TWEETS));
    assert_eq!(made.status, 200, "{}", made.text());
    let mut body = String::new();
    for (id, user) in [("a", "1"), ("b", "2"), ("c", "3"), ("d", "3")] {
        body.push_str(&format!(
            "{{\"index\":{{\"_index\":\"tweets\",\"_id\":\"{id}\"}}}}\n{{\"user\":\"{user}\"}}\n"
        ));
    }
    let r = cluster.call(0, "POST", "/_bulk?refresh=true", Some(&body));
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
    let made = cluster.call(0, "PUT", "/users", Some("{}"));
    assert_eq!(made.status, 200, "{}", made.text());
    // Not refreshed: the lookup's get is realtime.
    let r = cluster.call(
        0,
        "PUT",
        "/users/_doc/2",
        Some(r#"{"followers":["1","3"]}"#),
    );
    assert!(r.status == 200 || r.status == 201, "{}", r.text());

    let lookup = r#"{"query":{"terms":{"user":{"index":"users","id":"2","path":"followers"}}}}"#;
    let mut found = Vec::new();
    wait_for("the lookup answers", 40, || {
        let r = cluster.call(0, "POST", "/tweets/_search", Some(lookup));
        assert_eq!(r.status, 200, "{}", r.text());
        found = ids(&r.text());
        found.len() == 3
    });
    assert_eq!(found, ["a", "c", "d"]);

    let r = cluster.call(
        0,
        "POST",
        "/tweets/_search",
        Some(r#"{"query":{"terms":{"user":{"index":"users","id":"404","path":"followers"}}}}"#),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(ids(&r.text()).is_empty(), "{}", r.text());

    let r = cluster.call(
        0,
        "POST",
        "/tweets/_search",
        Some(r#"{"query":{"terms":{"user":{"index":"nope","id":"2","path":"followers"}}}}"#),
    );
    assert_eq!(r.status, 404, "{}", r.text());
    assert!(
        r.text().contains("index_not_found_exception"),
        "{}",
        r.text()
    );
}
