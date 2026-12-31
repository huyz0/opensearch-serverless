//! docs/specs/node-index-cache AC-7: a node that deletes an index forgets its
//! kept descriptor at once, so a re-create of the name on the same node is
//! written to at once, not refused until the confirmation window passes.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;

use crate::support;

fn boot(root: &std::path::Path) -> Node {
    let root = root.display().to_string();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    start(&config).expect("starts")
}

fn call(node: &Node, method: &str, target: &str, body: Option<&str>) -> (u16, String) {
    let r = support::request(node.addr(), method, target, body.map(str::as_bytes));
    (r.status, r.text())
}

#[test]
fn a_name_deleted_and_created_again_on_one_node_takes_writes_at_once() {
    let dir = TempDir::new("delete-recreate");
    let node = boot(dir.path());
    let created = call(&node, "PUT", "/logs", None);
    assert_eq!(created.0, 200, "{created:?}");
    let wrote = call(&node, "PUT", "/logs/_doc/1", Some(r#"{"a":1}"#));
    assert_eq!(wrote.0, 201, "{wrote:?}");
    let gone = call(&node, "DELETE", "/logs", None);
    assert_eq!(gone.0, 200, "{gone:?}");
    let again = call(&node, "PUT", "/logs", None);
    assert_eq!(again.0, 200, "{again:?}");
    let wrote = call(&node, "PUT", "/logs/_doc/2", Some(r#"{"a":2}"#));
    assert_eq!(wrote.0, 201, "the new index takes the write: {wrote:?}");
    let old = call(&node, "GET", "/logs/_doc/1", None);
    assert_eq!(old.0, 404, "nothing of the old index: {old:?}");
}
