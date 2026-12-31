//! docs/specs/binary-field: a booted node takes a `binary` field, keeps its
//! value in `_source`, finds the document by its other fields, and refuses a
//! search of the field by name.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::support;

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;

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

fn call(node: &Node, method: &str, target: &str, body: Option<&str>) -> support::Reply {
    support::request(node.addr(), method, target, body.map(str::as_bytes))
}

// AC-5
#[test]
fn a_binary_value_is_kept_in_source_and_the_field_is_not_searchable() {
    let dir = TempDir::new("binary-field");
    let node = boot(dir.path());
    let made = call(
        &node,
        "PUT",
        "/blobs",
        Some(r#"{"mappings":{"properties":{"blob":{"type":"binary"},"name":{"type":"keyword"}}}}"#),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    let put = call(
        &node,
        "PUT",
        "/blobs/_doc/1?refresh=true",
        Some(r#"{"name":"a","blob":"U29tZSBiaW5hcnkgYmxvYg=="}"#),
    );
    assert_eq!(put.status, 201, "{}", put.text());
    let bad = call(
        &node,
        "PUT",
        "/blobs/_doc/2",
        Some(r#"{"name":"b","blob":"not base64!"}"#),
    );
    assert_eq!(bad.status, 400, "{}", bad.text());
    let got = call(&node, "GET", "/blobs/_doc/1", None);
    assert_eq!(got.status, 200, "{}", got.text());
    assert!(
        got.text().contains("U29tZSBiaW5hcnkgYmxvYg=="),
        "{}",
        got.text()
    );
    let found = call(
        &node,
        "POST",
        "/blobs/_search",
        Some(r#"{"query":{"term":{"name":"a"}}}"#),
    );
    assert_eq!(found.status, 200, "{}", found.text());
    assert!(
        found.text().contains("U29tZSBiaW5hcnkgYmxvYg=="),
        "{}",
        found.text()
    );
    let refused = call(
        &node,
        "POST",
        "/blobs/_search",
        Some(r#"{"query":{"term":{"blob":"x"}}}"#),
    );
    assert_eq!(refused.status, 400, "{}", refused.text());
    assert!(refused.text().contains("binary"), "{}", refused.text());
}
