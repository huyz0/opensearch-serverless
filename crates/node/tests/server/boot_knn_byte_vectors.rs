//! docs/specs/knn-byte-vectors: a booted node indexes and searches `data_type: byte`
//! vectors and refuses a component that is not a byte.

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

// AC-1, AC-2, AC-3
#[test]
fn byte_vectors_are_written_searched_and_refused_when_not_bytes() {
    let dir = TempDir::new("boot-knn-byte");
    let node = boot(dir.path());
    for (index, space, order) in [
        ("l2", "l2", ["a", "c", "b"]),
        ("ip", "innerproduct", ["b", "c", "a"]),
        ("cos", "cosinesimil", ["a", "c", "b"]),
    ] {
        let mapping = format!(
            r#"{{"mappings":{{"properties":{{"v":{{"type":"knn_vector","dimension":2,"data_type":"byte","space_type":"{space}"}}}}}}}}"#
        );
        let made = call(&node, "PUT", &format!("/{index}"), Some(&mapping));
        assert_eq!(made.status, 200, "{}", made.text());
        let bulk = concat!(
            "{\"index\":{\"_id\":\"a\"}}\n{\"v\":[1,1]}\n",
            "{\"index\":{\"_id\":\"b\"}}\n{\"v\":[100,2]}\n",
            "{\"index\":{\"_id\":\"c\"}}\n{\"v\":[3,4]}\n",
        );
        let wrote = call(
            &node,
            "POST",
            &format!("/{index}/_bulk?refresh=true"),
            Some(bulk),
        );
        assert!(
            wrote.text().contains("\"errors\":false"),
            "{}",
            wrote.text()
        );
        let query = r#"{"size":3,"_source":false,"query":{"knn":{"v":{"vector":[1,1],"k":3}}}}"#;
        let found = call(&node, "POST", &format!("/{index}/_search"), Some(query));
        assert_eq!(found.status, 200, "{}", found.text());
        let body: serde_json::Value = serde_json::from_str(&found.text()).expect("json");
        let ids: Vec<&str> = body["hits"]["hits"]
            .as_array()
            .expect("hits")
            .iter()
            .filter_map(|h| h["_id"].as_str())
            .collect();
        assert_eq!(ids.len(), 3, "{index}: {body}");
        if index != "cos" {
            assert_eq!(ids, order, "{index}: {body}");
        }
    }
    let echoed = call(&node, "GET", "/l2/_mapping", None).text();
    assert!(echoed.contains("\"data_type\":\"BYTE\""), "{echoed}");
    // AC-2: a component that is not a byte is refused when written.
    for doc in ["[1.5,0]", "[200,0]", "[-129,0]"] {
        let bulk = format!("{{\"index\":{{\"_id\":\"x\"}}}}\n{{\"v\":{doc}}}\n");
        let wrote = call(&node, "POST", "/l2/_bulk", Some(&bulk));
        assert!(
            wrote.text().contains("\"errors\":true"),
            "{doc}: {}",
            wrote.text()
        );
        assert!(
            wrote.text().contains("KNN vector values"),
            "{doc}: {}",
            wrote.text()
        );
    }
    // AC-3: and in a query.
    for vector in ["[1.5,0]", "[128,0]"] {
        let query = format!(r#"{{"query":{{"knn":{{"v":{{"vector":{vector},"k":1}}}}}}}}"#);
        let found = call(&node, "POST", "/l2/_search", Some(&query));
        assert_eq!(found.status, 400, "{vector}: {}", found.text());
        assert!(
            found.text().contains("KNN vector values"),
            "{}",
            found.text()
        );
    }
}
