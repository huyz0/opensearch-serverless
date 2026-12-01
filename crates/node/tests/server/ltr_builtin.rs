//! docs/specs/plugin-system slice 8: a booted node lists learning to rank as a
//! built-in plugin in the plugin status route while `serverless.ltr.enabled`
//! is on, and lists nothing once it is off.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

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
            Some("127.0.0.1:0".to_owned())
        }
        _ => None,
    })
    .expect("valid");
    start(&config).expect("starts")
}

#[test]
fn learning_to_rank_is_a_built_in_plugin_while_it_is_on() {
    let dir = TempDir::new("ltr-builtin-on");
    let node = boot(dir.path(), None);
    let (status, body) = rest(&node, "GET", "/_plugins/_serverless/plugins", None);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["plugins"][0]["id"], "ltr", "{body}");
    assert_eq!(body["plugins"][0]["tier"], "builtin", "{body}");
    assert_eq!(body["plugins"][0]["state"], "ready", "{body}");
    assert!(
        body["plugins"][0]["routes"]
            .as_u64()
            .is_some_and(|n| n >= 40),
        "the store routes under both roots: {body}"
    );
    drop(node);
    let dir = TempDir::new("ltr-builtin-off");
    let node = boot(dir.path(), Some("false"));
    let (status, body) = rest(&node, "GET", "/_plugins/_serverless/plugins", None);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, serde_json::json!({"plugins": []}));
    drop(node);
}
