//! docs/specs/stock-discovery: the nodes info and cat nodes routes over REST.

#[path = "cluster_support/mod.rs"]
mod cluster_support;

use std::sync::atomic::Ordering;

use cluster_support::{Rig, call, get, rig, sent};
use oss_format::NodeLease;

fn lease(id: &str, address: &str, roles: &[&str], zone: Option<&str>) -> NodeLease {
    let mut lease = NodeLease::new(id, &format!("{id}-e"), address, i64::MAX);
    lease.set_roles(roles.iter().map(|r| (*r).to_owned()));
    lease.set_zone(zone.map(str::to_owned));
    lease.version = Some("oss-rust/0.1.0".to_owned());
    lease
}

fn two_nodes() -> Rig {
    let r = rig();
    *r.fake.members.lock().expect("lock") = vec![
        lease("n1", "10.0.0.1:9300", &["ingest", "search"], Some("az1")),
        lease("n2", "10.0.0.2:9300", &["search"], None),
    ];
    r
}

fn json(r: &Rig, target: &str) -> serde_json::Value {
    let (reply, requests) = sent(r, || get(r, target));
    assert_eq!(reply.status, 200, "{target}: {}", reply.text());
    assert!(requests.is_empty(), "{target}: {requests:?}");
    serde_json::from_str(&reply.text()).expect("JSON")
}

#[test]
fn nodes_info_answers_each_live_node_with_no_store_request() {
    let r = two_nodes();
    let v = json(&r, "/_nodes");
    assert_eq!(v["_nodes"]["total"], 2);
    assert_eq!(v["_nodes"]["successful"], 2);
    assert_eq!(v["_nodes"]["failed"], 0);
    assert_eq!(v["cluster_name"], "test-cluster");
    let n1 = &v["nodes"]["n1"];
    assert_eq!(n1["name"], "n1");
    assert_eq!(n1["transport_address"], "10.0.0.1:9300");
    assert_eq!(n1["host"], "10.0.0.1");
    assert_eq!(n1["ip"], "10.0.0.1");
    assert_eq!(n1["version"], "3.10.0");
    assert_eq!(n1["roles"], serde_json::json!(["ingest", "search"]));
    assert_eq!(n1["attributes"]["zone"], "az1");
    assert_eq!(n1["transport"]["publish_address"], "10.0.0.1:9300");
    assert_eq!(n1["http"]["publish_address"], "10.0.0.1:9200");
    let n2 = &v["nodes"]["n2"];
    assert_eq!(n2["attributes"], serde_json::json!({}));
    assert!(n2.get("http").is_none(), "{n2}");
}

#[test]
fn nodes_info_filters_by_node_and_metric_as_stock_reads_the_path() {
    let r = two_nodes();
    let local = json(&r, "/_nodes/_local");
    assert_eq!(local["_nodes"]["total"], 1);
    assert!(local["nodes"]["n1"].is_object());
    let one = json(&r, "/_nodes/n2");
    assert_eq!(one["_nodes"]["total"], 1);
    assert!(one["nodes"]["n2"].is_object());
    let http = json(&r, "/_nodes/http");
    assert_eq!(http["_nodes"]["total"], 2);
    assert!(http["nodes"]["n1"]["http"].is_object());
    assert!(http["nodes"]["n1"].get("transport").is_none());
    let sniff = json(&r, "/_nodes/_all/http");
    assert_eq!(
        sniff["nodes"]["n1"]["http"]["publish_address"],
        "10.0.0.1:9200"
    );
    let none = json(&r, "/_nodes/nosuch");
    assert_eq!(none["_nodes"]["total"], 0);
    assert_eq!(none["nodes"], serde_json::json!({}));
    let bad = get(&r, "/_nodes/n1/nope");
    assert_eq!(bad.status, 400, "{}", bad.text());
    assert!(
        bad.text().contains("unrecognized metric: [nope]"),
        "{}",
        bad.text()
    );
}

#[test]
fn node_info_read_path_alias_selects_the_same_nodes_and_metrics() {
    let r = two_nodes();
    assert_eq!(
        json(&r, "/_nodes/_local/info/http"),
        json(&r, "/_nodes/_local/http"),
    );
    assert_eq!(
        json(&r, "/_nodes/n2/info/transport"),
        json(&r, "/_nodes/n2/transport"),
    );
}

#[test]
fn the_explicit_info_path_keeps_node_selectors_and_metrics_separate() {
    let r = two_nodes();
    let info = json(&r, "/_nodes/n1/info/stats");
    assert_eq!(info["nodes"]["n1"]["version"], "3.10.0");
    assert!(info["nodes"]["n1"].get("timestamp").is_none());
    assert!(info["nodes"]["n1"].get("indices").is_none());
    let absent = json(&r, "/_nodes/stats/info/http");
    assert_eq!(absent["_nodes"]["total"], 0);
}

// docs/specs/stock-discovery AC-12
#[test]
fn the_nodes_apis_not_served_are_refused_not_read_as_a_node_name() {
    let r = two_nodes();
    for target in [
        "/_nodes/usage",
        "/_nodes/hot_threads",
        "/_nodes/n1/hot_threads",
        "/_nodes/_local/usage",
    ] {
        let reply = get(&r, target);
        assert_eq!(reply.status, 501, "{target}: {}", reply.text());
        assert!(
            reply.text().contains("/_prometheus/metrics"),
            "{target}: {}",
            reply.text()
        );
    }
}

#[test]
fn cat_nodes_draws_stock_columns_and_refuses_when_the_membership_is_unreadable() {
    let r = two_nodes();
    let (reply, requests) = sent(&r, || get(&r, "/_cat/nodes?format=json"));
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert!(requests.is_empty(), "{requests:?}");
    let rows: serde_json::Value = serde_json::from_str(&reply.text()).expect("JSON");
    assert_eq!(rows[0]["ip"], "10.0.0.1");
    assert_eq!(rows[0]["node.role"], "is");
    assert_eq!(rows[0]["node.roles"], "ingest,search");
    assert_eq!(rows[0]["cluster_manager"], "-");
    assert_eq!(rows[0]["name"], "n1");
    assert_eq!(rows[1]["node.role"], "s");
    let text = get(&r, "/_cat/nodes?v");
    assert!(text.text().starts_with("ip "), "{}", text.text());
    assert!(text.text().contains(" name\n"), "{}", text.text());
    // docs/specs/cat-columns AC-4
    let columns = get(&r, "/_cat/nodes?h=n,r,i&s=n:desc");
    assert_eq!(columns.status, 200, "{}", columns.text());
    assert_eq!(columns.text(), "n2 s  10.0.0.2\nn1 is 10.0.0.1\n");
    // No node is elected cluster manager: stock's row for a cluster with none.
    let (manager, requests) = sent(&r, || get(&r, "/_cat/cluster_manager?v"));
    assert!(requests.is_empty(), "{requests:?}");
    assert_eq!(manager.text(), "id host ip node\n-  -    -  -\n");
    assert_eq!(get(&r, "/_cat/master?h=n,h").text(), "- -\n");
    assert_eq!(
        get(&r, "/_cat/cluster_manager?format=json").text(),
        r#"[{"id":"-","host":"-","ip":"-","node":"-"}]"#
    );
    r.fake.unreadable.store(true, Ordering::SeqCst);
    assert_eq!(get(&r, "/_cat/nodes").status, 503);
    assert_eq!(get(&r, "/_nodes").status, 503);
}

#[test]
fn filter_path_keeps_the_named_keys_on_any_route_and_leaves_errors_whole() {
    let r = two_nodes();
    let sniff = json(
        &r,
        "/_nodes/_all/http?filter_path=nodes.*.http.publish_address",
    );
    assert_eq!(
        sniff,
        serde_json::json!({"nodes":{"n1":{"http":{"publish_address":"10.0.0.1:9200"}}}})
    );
    let health = json(&r, "/_cluster/health?filter_path=status,number_of_*nodes");
    let keys: Vec<&str> = health
        .as_object()
        .expect("object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys, ["number_of_data_nodes", "number_of_nodes", "status"]);
    assert_eq!(json(&r, "/?filter_path=nope"), serde_json::json!({}));
    let missing = get(&r, "/_cluster/health/nope?filter_path=status");
    assert_eq!(missing.status, 404);
    assert!(
        missing.text().contains("index_not_found_exception"),
        "{}",
        missing.text()
    );
    let text = get(&r, "/_cat/nodes?filter_path=nope");
    assert_eq!(text.status, 200);
    assert!(text.text().contains("10.0.0.1"), "{}", text.text());
    let excluded = json(&r, "/?filter_path=-version,-tagline,-cluster_uuid");
    assert_eq!(
        excluded,
        serde_json::json!({"name":"n1","cluster_name":"test-cluster"})
    );
}

#[test]
fn the_root_answers_the_stock_info_body_and_head_with_no_store_request() {
    let r = rig();
    let (reply, requests) = sent(&r, || get(&r, "/"));
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert!(requests.is_empty(), "{requests:?}");
    let v: serde_json::Value = serde_json::from_str(&reply.text()).expect("JSON");
    assert_eq!(v["name"], "n1");
    assert_eq!(v["cluster_name"], "test-cluster");
    assert_eq!(v["version"]["number"], "3.10.0");
    assert_eq!(v["version"]["distribution"], "opensearch");
    for key in ["cluster_uuid", "tagline"] {
        assert!(v[key].is_string(), "{key}: {v}");
    }
    for key in [
        "build_type",
        "build_hash",
        "build_date",
        "lucene_version",
        "minimum_wire_compatibility_version",
        "minimum_index_compatibility_version",
    ] {
        assert!(v["version"][key].is_string(), "{key}: {v}");
    }
    let (head, requests) = sent(&r, || call(&r, "HEAD", "/", None));
    assert_eq!(head.status, 200);
    assert!(head.text().is_empty(), "{}", head.text());
    assert!(requests.is_empty(), "{requests:?}");
}

#[test]
fn error_trace_is_taken_on_any_route_and_changes_nothing() {
    let r = rig();
    for target in ["/", "/_cluster/settings", "/_cluster/health"] {
        let plain = get(&r, target);
        let traced = get(&r, &format!("{target}?error_trace=true"));
        assert_eq!(traced.status, plain.status, "{target}: {}", traced.text());
        assert_eq!(traced.text(), plain.text(), "{target}");
    }
}

// docs/specs/node-stats AC-1, AC-2
#[test]
fn node_stats_answer_the_asking_node_alone_with_every_section_and_no_store_request() {
    let r = two_nodes();
    for target in [
        "/_nodes/stats",
        "/_nodes/_local/stats",
        "/_nodes/_all/stats",
        "/_nodes/_master/stats",
        "/_nodes/n1/stats",
    ] {
        let v = json(&r, target);
        assert_eq!(v["_nodes"]["total"], 1, "{target}: {v}");
        assert_eq!(v["_nodes"]["successful"], 1, "{target}");
        assert_eq!(v["cluster_name"], "test-cluster");
        let nodes = v["nodes"].as_object().expect("nodes");
        assert_eq!(nodes.len(), 1, "{target}: {v}");
        let n1 = &v["nodes"]["n1"];
        assert_eq!(n1["name"], "n1", "{target}");
        assert_eq!(n1["host"], "10.0.0.1");
        assert_eq!(n1["roles"], serde_json::json!(["ingest", "search"]));
        assert!(n1["timestamp"].as_i64().expect("timestamp") > 0);
        for section in [
            "indices",
            "os",
            "process",
            "jvm",
            "thread_pool",
            "fs",
            "transport",
            "http",
            "breakers",
        ] {
            assert!(n1[section].is_object(), "{target}: {section} in {n1}");
        }
    }
    let n1 = &json(&r, "/_nodes/_local/stats")["nodes"]["n1"];
    // The fields Metricbeat's node_stats schema requires.
    for path in [
        "/jvm/mem/heap_used_in_bytes",
        "/jvm/mem/heap_max_in_bytes",
        "/jvm/mem/pools/young/used_in_bytes",
        "/jvm/mem/pools/survivor/used_in_bytes",
        "/jvm/mem/pools/old/used_in_bytes",
        "/jvm/gc/collectors/young/collection_count",
        "/jvm/gc/collectors/old/collection_count",
        "/indices/docs/count",
        "/indices/store/size_in_bytes",
        "/indices/segments/count",
        "/indices/segments/memory_in_bytes",
        "/indices/search/query_total",
        "/thread_pool/search/queue",
        "/fs/total/total_in_bytes",
    ] {
        assert!(
            n1.pointer(path).is_some_and(serde_json::Value::is_u64),
            "{path} in {n1}"
        );
    }
    if cfg!(target_os = "linux") {
        for path in [
            "/process/open_file_descriptors",
            "/process/max_file_descriptors",
            "/process/mem/total_virtual_in_bytes",
            "/os/mem/total_in_bytes",
            "/jvm/mem/heap_used_in_bytes",
        ] {
            let n = n1.pointer(path).and_then(serde_json::Value::as_u64);
            assert!(n.is_some_and(|n| n > 0), "{path} in {n1}");
        }
        assert!(
            n1.pointer("/os/cpu/load_average/1m")
                .is_some_and(serde_json::Value::is_f64),
            "{n1}"
        );
    }
}

// docs/specs/node-stats AC-3, AC-4
#[test]
fn node_stats_filter_by_metric_and_refuse_a_peer() {
    let r = two_nodes();
    let two = json(&r, "/_nodes/stats/jvm,os");
    let n1 = two["nodes"]["n1"].as_object().expect("n1");
    assert!(n1.contains_key("jvm") && n1.contains_key("os"), "{two}");
    assert!(
        !n1.contains_key("indices") && !n1.contains_key("process"),
        "{two}"
    );
    let local = json(&r, "/_nodes/_local/stats/process");
    assert!(local["nodes"]["n1"]["process"].is_object(), "{local}");
    assert!(local["nodes"]["n1"].get("jvm").is_none(), "{local}");
    let bad = get(&r, "/_nodes/_local/stats/nope");
    assert_eq!(bad.status, 400, "{}", bad.text());
    assert!(bad.text().contains("unrecognized metric"), "{}", bad.text());
    let none = json(&r, "/_nodes/nosuch/stats");
    assert_eq!(none["_nodes"]["total"], 0);
    assert_eq!(none["nodes"], serde_json::json!({}));
    let peer = get(&r, "/_nodes/n2/stats");
    assert_eq!(peer.status, 501, "{}", peer.text());
    assert!(
        peer.text().contains("_nodes/_local/stats"),
        "{}",
        peer.text()
    );
}

// docs/specs/node-stats AC-5
#[test]
fn cluster_stats_count_the_live_nodes_from_their_leases() {
    let r = two_nodes();
    {
        let mut members = r.fake.members.lock().expect("lock");
        members[0].held = 3;
        members[1].held = 4;
    }
    let v = json(&r, "/_cluster/stats");
    assert_eq!(v["_nodes"]["total"], 2, "{v}");
    assert_eq!(v["cluster_name"], "test-cluster");
    assert_eq!(v["status"], "green");
    assert_eq!(v["nodes"]["count"]["total"], 2, "{v}");
    assert_eq!(v["nodes"]["count"]["search"], 2, "{v}");
    assert_eq!(v["nodes"]["count"]["ingest"], 1, "{v}");
    assert_eq!(v["nodes"]["count"]["data"], 0, "{v}");
    assert_eq!(v["nodes"]["versions"], serde_json::json!(["3.10.0"]));
    assert_eq!(v["indices"]["shards"]["total"], 7, "{v}");
    assert_eq!(v["indices"]["count"], 0, "{v}");
    assert!(v["indices"]["docs"]["count"].is_u64(), "{v}");
    assert!(v["indices"]["store"]["size_in_bytes"].is_u64(), "{v}");
    r.fake.unreadable.store(true, Ordering::SeqCst);
    let down = get(&r, "/_cluster/stats");
    assert_eq!(down.status, 503, "{}", down.text());
}

fn text(r: &Rig, target: &str) -> String {
    let (reply, requests) = sent(r, || get(r, target));
    assert_eq!(reply.status, 200, "{target}: {}", reply.text());
    assert!(requests.is_empty(), "{target}: {requests:?}");
    reply.text()
}

// docs/specs/cat-thread-pool-recovery AC-1, AC-2
#[test]
fn cat_thread_pool_draws_the_asking_nodes_pools_with_stock_columns() {
    let r = two_nodes();
    let plain = text(&r, "/_cat/thread_pool?v");
    let mut lines = plain.lines();
    let header: Vec<&str> = lines.next().expect("header").split_whitespace().collect();
    assert_eq!(header, ["node_name", "name", "active", "queue", "rejected"]);
    let rows: Vec<Vec<&str>> = lines.map(|l| l.split_whitespace().collect()).collect();
    assert!(
        rows.iter().all(|row| row[0] == "n1"),
        "the asking node alone: {plain}"
    );
    for pool in ["generic", "get", "management", "search", "write"] {
        assert!(rows.iter().any(|row| row[1] == pool), "{pool} in {plain}");
    }
    let search = text(
        &r,
        "/_cat/thread_pool/search,wri*?h=name,type,size,queue_size&format=json",
    );
    let v: serde_json::Value = serde_json::from_str(&search).expect("json");
    let names: Vec<&str> = v
        .as_array()
        .expect("rows")
        .iter()
        .map(|row| row["name"].as_str().expect("name"))
        .collect();
    assert_eq!(names, ["search", "write"], "{search}");
    assert_eq!(v[0]["type"], "resizable", "{search}");
    assert_eq!(v[1]["type"], "fixed", "{search}");
    let waits = text(&r, "/_cat/thread_pool/write?h=name,twt,pl&format=json");
    let w: serde_json::Value = serde_json::from_str(&waits).expect("json");
    assert_eq!(w[0]["name"], "write", "{waits}");
    assert_eq!(w[0]["twt"], "-1", "{waits}");
    let none = text(&r, "/_cat/thread_pool/nosuch");
    assert!(none.trim().is_empty(), "{none}");
}

// docs/specs/cat-thread-pool-recovery AC-3
#[test]
fn cat_recovery_answers_no_recoveries_with_stock_columns() {
    let r = two_nodes();
    let plain = text(&r, "/_cat/recovery?v");
    let header: Vec<&str> = plain
        .lines()
        .next()
        .expect("header")
        .split_whitespace()
        .collect();
    assert_eq!(
        header,
        [
            "index",
            "shard",
            "time",
            "type",
            "stage",
            "source_host",
            "source_node",
            "target_host",
            "target_node",
            "repository",
            "snapshot",
            "files",
            "files_recovered",
            "files_percent",
            "files_total",
            "bytes",
            "bytes_recovered",
            "bytes_percent",
            "bytes_total",
            "translog_ops",
            "translog_ops_recovered",
            "translog_ops_percent",
        ],
        "{plain}"
    );
    let aliased = text(&r, "/_cat/recovery?v&h=i,s,to,tor,top");
    let aliased: Vec<&str> = aliased.split_whitespace().collect();
    assert_eq!(
        aliased,
        ["i", "s", "to", "tor", "top"],
        "stock heads a column as asked"
    );
    assert_eq!(plain.lines().count(), 1, "no rows: {plain}");
    let one = text(&r, "/_cat/recovery/logs?format=json");
    assert_eq!(one.trim(), "[]");
}

#[test]
fn the_role_that_says_a_node_answers_heartbeats_is_shown_on_no_route() {
    let r = rig();
    *r.fake.members.lock().expect("lock") = vec![lease(
        "n1",
        "10.0.0.1:9300",
        &["heartbeat", "ingest", "search"],
        None,
    )];
    let info = json(&r, "/_nodes");
    assert_eq!(
        info["nodes"]["n1"]["roles"],
        serde_json::json!(["ingest", "search"])
    );
    let stats = json(&r, "/_nodes/stats");
    assert_eq!(
        stats["nodes"]["n1"]["roles"],
        serde_json::json!(["ingest", "search"])
    );
    let (reply, _) = sent(&r, || get(&r, "/_cat/nodes?format=json"));
    let rows: serde_json::Value = serde_json::from_str(&reply.text()).expect("JSON");
    assert_eq!(rows[0]["node.roles"], "ingest,search");
    assert_eq!(rows[0]["node.role"], "is");
}

#[path = "nodes_routes/dangling.rs"]
mod dangling;
