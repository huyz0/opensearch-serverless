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

// docs/specs/query-insights-live AC-1, AC-4: a search running on another node
// is listed by this one while it runs, and gone when it ends.
#[test]
fn a_search_running_on_another_node_is_listed_while_it_runs() {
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
    let seen = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        // The first search of an index on a node opens its shards from the
        // store, which takes tens of milliseconds at the rig's latency.
        // Searches run back to back so one is always in flight when asked.
        let running = scope.spawn(|| {
            let began = std::time::Instant::now();
            while !seen.load(std::sync::atomic::Ordering::Relaxed) && began.elapsed().as_secs() < 20
            {
                search_as(&c, b, "job-live");
            }
        });
        let began = std::time::Instant::now();
        while !seen.load(std::sync::atomic::Ordering::Relaxed) {
            let v = top_path(&c, a, "/_insights/live_queries?opaque_id=job-live");
            let lb = top_path(&c, b, "/_insights/live_queries?local=true");
            assert!(
                began.elapsed().as_secs() < 5,
                "never listed: {v} local b: {lb}"
            );
            if let Some(row) = v["live_queries"].as_array().and_then(|l| l.first()) {
                assert_eq!(v["_nodes"]["total"], 3, "{v}");
                assert_eq!(row["indices"], serde_json::json!(["main"]), "{v}");
                assert_eq!(row["labels"]["X-Opaque-Id"], "job-live", "{v}");
                assert!(row["id"].as_str().unwrap().contains(':'), "{v}");
                assert!(
                    row["x_serverless"]["running_time_in_nanos"]
                        .as_u64()
                        .unwrap()
                        > 0
                );
                assert!(
                    ["coordinating", "shards_or_merge"]
                        .contains(&row["x_serverless"]["phase"].as_str().unwrap()),
                    "{v}"
                );
                seen.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
        running.join().expect("the search answered");
    });
    assert!(
        seen.load(std::sync::atomic::Ordering::Relaxed),
        "no search was seen running"
    );
    let after = top_path(&c, a, "/_insights/live_queries?opaque_id=job-live");
    assert_eq!(after["live_queries"], serde_json::json!([]), "{after}");
    let local = top_path(&c, a, "/_insights/live_queries?local=true");
    assert!(local.get("_nodes").is_none(), "{local}");
}

fn top_path(c: &Cluster, slot: usize, path: &str) -> serde_json::Value {
    let r = c.call(slot, "GET", path, None);
    assert_eq!(r.status, 200, "{}", r.text());
    serde_json::from_str(&r.text()).expect("json")
}

// docs/specs/search-profile-peers AC-3 (shape): a reader that asks the writer for its
// tail names the writer in the profile; a search that asked none lists none.
#[test]
fn a_profiled_search_that_asked_a_writer_names_it() {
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
    let s = c.add("s1");
    wait_for("every node sees two", 30, || {
        [0, s].iter().all(|n| c.nodes_seen(*n) == 2)
    });
    let q = r#"{"profile":true,"query":{"match_all":{}}}"#;
    // A reader holding a grant from the writer asks it nothing, so a search
    // may list no node; one that did ask names the writer. The ask itself is
    // pinned deterministically in tail_fresh_observed_tests.
    for _ in 0..5 {
        let r = c.call(s, "POST", "/main/_search", Some(q));
        assert_eq!(r.status, 200, "{}", r.text());
        let v: serde_json::Value = serde_json::from_str(&r.text()).expect("json");
        let p = &v["profile"]["serverless"];
        let nodes = p["nodes"].as_array().expect("nodes is an array");
        match nodes.first() {
            Some(first) => {
                assert_eq!(first["node_id"], "w", "{p}");
                assert!(first["calls"].as_u64().unwrap() >= 1, "{p}");
                assert_eq!(p["slowest_node"], "w", "{p}");
            }
            None => assert!(p.get("slowest_node").is_none(), "{p}"),
        }
    }
}

// docs/specs/query-insights-trace AC-1, AC-3: a search sent with a trace
// header is found by its trace id through another node, and its records carry
// the id.
#[test]
fn a_search_is_found_across_the_cluster_by_its_trace_id() {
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
    let trace = "0af7651916cd43dd8448eb211c80319c";
    let r = suite_rig::request_with(
        c.node(b).addr(),
        "POST",
        "/main/_search",
        Some(br#"{"query":{"match_all":{}},"size":1}"#),
        None,
        &[("traceparent", &format!("00-{trace}-b7ad6b7169203331-01"))],
    );
    assert_eq!(r.status, 200, "{}", r.text());
    search_as(&c, b, "other");
    let v = top_path(
        &c,
        a,
        &format!("/_insights/top_queries?trace_id={trace}&size=10"),
    );
    let rows = v["top_queries"].as_array().expect("list");
    assert_eq!(rows.len(), 1, "{v}");
    assert_eq!(rows[0]["x_serverless"]["trace_id"], trace, "{v}");
    assert_eq!(rows[0]["node_id"], "s2", "{v}");
    assert_eq!(v["_nodes"]["failed"], 0, "{v}");
    // The upper-case form of the id finds it too; a malformed one is refused.
    let upper = top_path(
        &c,
        a,
        &format!("/_insights/top_queries?trace_id={}", trace.to_uppercase()),
    );
    assert_eq!(
        upper["top_queries"].as_array().map(Vec::len),
        Some(1),
        "{upper}"
    );
    let bad = c.call(a, "GET", "/_insights/top_queries?trace_id=nope", None);
    assert_eq!(bad.status, 400, "{}", bad.text());
    let live = top_path(&c, a, &format!("/_insights/live_queries?trace_id={trace}"));
    assert_eq!(live["live_queries"], serde_json::json!([]), "{live}");
    assert_eq!(live["_nodes"]["failed"], 0, "{live}");
}
