//! docs/specs/knn-default-method AC-2: a booted node takes the minimal
//! `knn_vector` mapping (a dimension and nothing else), writes it and finds
//! the nearest vector, and echoes the mapping as written.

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
                "OSS_KNN" => "true",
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

// AC-2
#[test]
fn a_dimension_only_knn_vector_is_written_searched_and_echoed_as_written() {
    let dir = TempDir::new("boot-knn-default-method");
    let node = boot(dir.path());
    let mapping = r#"{"mappings":{"properties":{"v":{"type":"knn_vector","dimension":2,"space_type":"innerproduct"}}}}"#;
    let made = call(&node, "PUT", "/vec", Some(mapping));
    assert_eq!(made.status, 200, "{}", made.text());
    let bulk = concat!(
        "{\"index\":{\"_id\":\"a\"}}\n{\"v\":[1,0]}\n",
        "{\"index\":{\"_id\":\"b\"}}\n{\"v\":[3,0]}\n",
        "{\"index\":{\"_id\":\"c\"}}\n{\"v\":[2,0]}\n",
    );
    let wrote = call(&node, "POST", "/vec/_bulk?refresh=true", Some(bulk));
    assert!(
        wrote.text().contains("\"errors\":false"),
        "{}",
        wrote.text()
    );
    let query = r#"{"size":3,"_source":false,"query":{"knn":{"v":{"vector":[1,0],"k":3}}}}"#;
    let found = call(&node, "POST", "/vec/_search", Some(query));
    assert_eq!(found.status, 200, "{}", found.text());
    let body: serde_json::Value = serde_json::from_str(&found.text()).expect("json");
    // Inner product ranks the largest dot product first.
    let ids: Vec<&str> = body["hits"]["hits"]
        .as_array()
        .expect("hits")
        .iter()
        .filter_map(|h| h["_id"].as_str())
        .collect();
    assert_eq!(ids, ["b", "c", "a"], "{body}");
    let echoed = call(&node, "GET", "/vec/_mapping", None).text();
    assert!(!echoed.contains("\"method\""), "{echoed}");
}
