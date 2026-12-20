//! docs/specs/ebs-plugin-state AC-2: a booted node sends its plugin
//! registers through its counted state store, so an enabled monitor's
//! registration shows in node stats `serverless_cost.state_ops`.

#![cfg(all(feature = "reader", feature = "writer"))]

#[path = "support/mod.rs"]
mod support;

use std::path::Path;
use std::sync::Arc;

use oss_blob::FsStore;
use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;
use serde_json::{Value, json};

fn node(root: &Path) -> Node {
    // The host's own disk may be past stock's marks.
    let store: Arc<dyn oss_blob::BlobStore> = Arc::new(FsStore::new(root).unwrap());
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    oss_meta::ClusterConfig::new(store, "")
        .unwrap()
        .update(
            &[(
                "cluster.routing.allocation.disk.threshold_enabled",
                Some("false"),
            )],
            &mut buf,
        )
        .unwrap();
    let root = root.display().to_string();
    let lookup = |key: &str| match key {
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".to_owned()),
        _ => None,
    };
    start(&NodeConfig::from_lookup(lookup).expect("valid")).expect("starts")
}

/// The node's state operations that write: creates and swaps.
fn writes(node: &Node) -> u64 {
    let stats = support::request(
        node.addr(),
        "GET",
        "/_nodes/_local/stats/serverless_cost",
        None,
    )
    .text();
    let body: Value = serde_json::from_str(&stats).unwrap();
    let cost = &body["nodes"].as_object().unwrap().values().next().unwrap()["serverless_cost"];
    ["swap", "create"]
        .iter()
        .map(|k| cost["state_ops"][k].as_u64().unwrap())
        .fold(0, u64::saturating_add)
}

fn post_monitor(node: &Node, enabled: bool) {
    let monitor = json!({
        "type": "monitor", "name": "m", "monitor_type": "query_level_monitor",
        "enabled": enabled,
        "schedule": {"period": {"interval": 5, "unit": "MINUTES"}},
        "inputs": [{"search": {"indices": ["src"], "query": {"size": 0, "query": {"match_all": {}}}}}],
        "triggers": []
    })
    .to_string();
    let made = support::request(
        node.addr(),
        "POST",
        "/_plugins/_alerting/monitors",
        Some(monitor.as_bytes()),
    );
    assert_eq!(made.status, 201, "{}", made.text());
}

#[test]
fn an_enabled_monitors_registration_is_counted_as_state_operations() {
    let dir = TempDir::new("ebs-plugin-state");
    let node = node(&dir.path().join("store"));
    let index = support::request(node.addr(), "PUT", "/src", None);
    assert_eq!(index.status, 200, "{}", index.text());
    // A disabled monitor writes no registry register; an enabled one writes
    // the registry's in-use marker and the tenant's shard at least, so the
    // second put counts at least two state writes more than the first.
    let start = writes(&node);
    post_monitor(&node, false);
    let disabled = writes(&node).saturating_sub(start);
    let start = writes(&node);
    post_monitor(&node, true);
    let enabled = writes(&node).saturating_sub(start);
    assert!(
        enabled >= disabled.saturating_add(2),
        "{disabled} -> {enabled}"
    );
}
