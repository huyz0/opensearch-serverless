//! docs/specs/plugin-system slice 8: a booted node lists the stock plugins it
//! serves natively, learning to rank among them, as built-in plugins in the
//! plugin status route, and drops learning to rank once
//! `serverless.ltr.enabled` is off.

#![cfg(all(
    feature = "edge",
    feature = "reader",
    feature = "writer",
    feature = "coordinator"
))]

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;

use super::boot_grpc::rest;

fn boot(root: &std::path::Path, ltr: Option<&str>) -> Node {
    let root = root.display().to_string();
    let ltr = ltr.map(str::to_owned);
    let config = NodeConfig::from_lookup(|key| match key {
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_MEMORY_BYTES" => Some("8589934592".to_owned()),
        "OSS_LTR" => ltr.clone(),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" | "OSS_EDGE_GRPC_ADDR" => {
            Some(crate::spare_addr().to_owned())
        }
        _ => None,
    })
    .expect("valid");
    start(&config).expect("starts")
}

/// The ids of the built-in plugins the status route lists.
fn builtins(node: &Node) -> Vec<String> {
    let (status, body) = rest(node, "GET", "/_plugins/_serverless/plugins", None);
    assert_eq!(status, 200, "{body}");
    body["plugins"]
        .as_array()
        .expect("array")
        .iter()
        .filter(|p| p["tier"] == "builtin")
        .inspect(|p| assert_eq!(p["state"], "ready", "{p}"))
        .map(|p| p["id"].as_str().expect("id").to_owned())
        .collect()
}

#[test]
fn the_stock_plugins_are_built_in_plugins_and_learning_to_rank_leaves_when_off() {
    let dir = TempDir::new("ltr-builtin-on");
    let node = boot(dir.path(), None);
    let on = builtins(&node);
    // Security is listed once it is configured; the rest serve by default.
    let stock = [
        "alerting",
        "anomaly_detection",
        "asynchronous_search",
        "geospatial",
        "ism",
        "knn",
        "ltr",
        "ml",
        "notifications",
        "observability",
        "reports",
        "sql",
    ];
    assert_eq!(on, stock, "the stock plugins a default node serves");
    drop(node);
    let dir = TempDir::new("ltr-builtin-off");
    let node = boot(dir.path(), Some("false"));
    let off = builtins(&node);
    let expected: Vec<String> = on.into_iter().filter(|id| id != "ltr").collect();
    assert_eq!(
        off, expected,
        "turning learning to rank off lists every other built-in"
    );
    drop(node);
}
