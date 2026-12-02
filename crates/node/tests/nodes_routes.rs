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

// docs/specs/stock-discovery AC-12
#[test]
fn the_nodes_apis_not_served_are_refused_not_read_as_a_node_name() {
    let r = two_nodes();
    for target in [
        "/_nodes/stats",
        "/_nodes/usage",
        "/_nodes/hot_threads",
        "/_nodes/n1/stats",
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
