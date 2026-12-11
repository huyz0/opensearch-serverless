//! docs/specs/query-insights-cluster: asked of one node, the slowest searches
//! of every node answer, each with its own node id; `local=true` answers one.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

#[path = "suite_rig/mod.rs"]
mod suite_rig;

use suite_rig::{Cluster, wait_for};

fn search_as(c: &Cluster, slot: usize, opaque: &str) {
    let r = suite_rig::request_with(
        c.node(slot).addr(),
        "POST",
        "/main/_search",
        Some(br#"{"query":{"match_all":{}},"size":1}"#),
        None,
        &[("X-Opaque-Id", opaque)],
    );
    assert_eq!(r.status, 200, "{}", r.text());
}

fn top(c: &Cluster, slot: usize, query: &str) -> serde_json::Value {
    let r = c.call(slot, "GET", &format!("/_insights/top_queries{query}"), None);
    assert_eq!(r.status, 200, "{}", r.text());
    serde_json::from_str(&r.text()).expect("json")
}

fn nodes_of(v: &serde_json::Value) -> Vec<String> {
    let mut ids: Vec<String> = v["top_queries"]
        .as_array()
        .expect("a list")
        .iter()
        .map(|r| r["node_id"].as_str().expect("a node").to_owned())
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

// docs/specs/query-insights-cluster AC-2, AC-3, AC-5, AC-6, AC-7
#[test]
fn one_node_answers_for_every_node_and_filters_apply_on_each() {
    let mut c = Cluster::new(30_000, 100, false).expect("a store");
    c.set("OSS_ROLES", "ingest");
    let _ = c.add("w");
    assert_eq!(
        c.call(
            0,
            "PUT",
            "/main",
            Some(r#"{"mappings":{"properties":{"body":{"type":"text"}}}}"#)
        )
        .status,
        200
    );
    let bulk = "{\"index\":{\"_id\":\"1\"}}\n{\"body\":\"one two\"}\n";
    assert_eq!(c.call(0, "POST", "/main/_bulk", Some(bulk)).status, 200);
    c.set("OSS_ROLES", "search");
    let a = c.add("s1");
    let b = c.add("s2");
    wait_for("every node sees three", 30, || {
        [0, a, b].iter().all(|s| c.nodes_seen(*s) == 3)
    });
    for _ in 0..2 {
        search_as(&c, a, "job-a");
        search_as(&c, b, "job-b");
    }

    let both = top(&c, a, "?size=10");
    let seen = nodes_of(&both);
    assert_eq!(seen.len(), 2, "{both}");
    assert_eq!(both["_nodes"]["total"], 3, "{both}");
    assert_eq!(both["_nodes"]["successful"], 3, "{both}");
    assert_eq!(both["_nodes"]["failed"], 0, "{both}");
    let latencies: Vec<u64> = both["top_queries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["x_serverless"]["took_in_nanos"].as_u64().unwrap())
        .collect();
    assert!(latencies.windows(2).all(|w| w[0] >= w[1]), "{latencies:?}");
    assert_eq!(
        nodes_of(&top(&c, b, "?size=10")),
        seen,
        "the same from the other"
    );

    let local = top(&c, a, "?local=true&size=10");
    assert_eq!(nodes_of(&local).len(), 1, "{local}");
    assert!(local.get("_nodes").is_none(), "{local}");

    let only_b = top(&c, a, "?opaque_id=job-b&size=10");
    let records = only_b["top_queries"].as_array().unwrap();
    assert!(!records.is_empty(), "{only_b}");
    assert!(
        records
            .iter()
            .all(|r| r["labels"]["X-Opaque-Id"] == "job-b"),
        "{only_b}"
    );
    assert_eq!(nodes_of(&only_b).len(), 1, "{only_b}");

    // The filter is applied on each node before its cut: with one record asked
    // for, the other node's records are still found.
    let one_of_b = top(&c, a, "?opaque_id=job-b&size=1");
    assert_eq!(
        one_of_b["top_queries"].as_array().unwrap().len(),
        1,
        "{one_of_b}"
    );
    assert_eq!(
        one_of_b["top_queries"][0]["labels"]["X-Opaque-Id"], "job-b",
        "{one_of_b}"
    );

    let grouped = top(&c, a, "?group_by=opaque_id&size=10");
    let keys: Vec<&str> = grouped["groups"]
        .as_array()
        .expect("groups")
        .iter()
        .map(|g| g["key"].as_str().unwrap())
        .collect();
    assert!(
        keys.contains(&"job-a") && keys.contains(&"job-b"),
        "{grouped}"
    );
    assert!(grouped.get("top_queries").is_none(), "{grouped}");

    let bad = c.call(a, "GET", "/_insights/top_queries?group_by=shape", None);
    assert_eq!(bad.status, 400, "{}", bad.text());
}

// docs/specs/query-insights-cluster AC-5: the setting off answers this node alone.
#[test]
fn the_cluster_setting_off_answers_this_node_alone() {
    let mut c = Cluster::new(30_000, 100, false).expect("a store");
    c.set("OSS_ROLES", "ingest");
    let _ = c.add("w");
    assert_eq!(
        c.call(
            0,
            "PUT",
            "/main",
            Some(r#"{"mappings":{"properties":{"body":{"type":"text"}}}}"#)
        )
        .status,
        200
    );
    let bulk = "{\"index\":{\"_id\":\"1\"}}\n{\"body\":\"one\"}\n";
    assert_eq!(c.call(0, "POST", "/main/_bulk", Some(bulk)).status, 200);
    c.put_setting("serverless.insights.cluster.enabled", "false");
    c.set("OSS_ROLES", "search");
    let a = c.add("s1");
    let b = c.add("s2");
    wait_for("every node sees three", 30, || {
        [0, a, b].iter().all(|s| c.nodes_seen(*s) == 3)
    });
    search_as(&c, a, "job-a");
    search_as(&c, b, "job-b");
    let v = top(&c, a, "?size=10");
    assert!(v.get("_nodes").is_none(), "{v}");
    assert_eq!(nodes_of(&v).len(), 1, "{v}");
}
