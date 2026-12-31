//! docs/specs/knn-half-float: a booted node indexes and searches `data_type: half_float`
//! vectors stored as half floats and refuses a component half precision cannot hold.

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

/// The score of the one document of `index` for the query that equals what was written.
fn score(node: &Node, index: &str, data_type: &str) -> f64 {
    let mapping = format!(
        r#"{{"mappings":{{"properties":{{"v":{{"type":"knn_vector","dimension":2,"data_type":"{data_type}","space_type":"l2"}}}}}}}}"#
    );
    let made = call(node, "PUT", &format!("/{index}"), Some(&mapping));
    assert_eq!(made.status, 200, "{index}: {}", made.text());
    let bulk = "{\"index\":{\"_id\":\"a\"}}\n{\"v\":[1000.3,0]}\n";
    let wrote = call(
        node,
        "POST",
        &format!("/{index}/_bulk?refresh=true"),
        Some(bulk),
    );
    assert!(
        wrote.text().contains("\"errors\":false"),
        "{}",
        wrote.text()
    );
    let query = r#"{"size":1,"_source":false,"query":{"knn":{"v":{"vector":[1000.3,0],"k":1}}}}"#;
    let found = call(node, "POST", &format!("/{index}/_search"), Some(query));
    assert_eq!(found.status, 200, "{}", found.text());
    let body: serde_json::Value = serde_json::from_str(&found.text()).expect("json");
    body["hits"]["hits"][0]["_score"].as_f64().expect("a score")
}

// AC-1, AC-2: stored as half floats, so 1000.3 reads back as 1000.5 and the score shows it.
#[test]
fn half_float_vectors_are_stored_as_half_floats_and_a_float_control_is_not() {
    let dir = TempDir::new("boot-knn-half-float");
    let node = boot(dir.path());
    let float = score(&node, "f", "float");
    assert!((float - 1.0).abs() < 1e-6, "float control {float}");
    // 1000.3 rounds to 1000.5 in half precision: l2 distance squared 0.04, score 1 / 1.04.
    let half = score(&node, "h", "half_float");
    assert!((half - 1.0 / 1.04).abs() < 1e-3, "half_float {half}");
    let echoed = call(&node, "GET", "/h/_mapping", None).text();
    assert!(echoed.contains("\"data_type\":\"HALF_FLOAT\""), "{echoed}");
    // AC-3: a component past the half-float range (65504) is refused when written and in a query.
    let bulk = "{\"index\":{\"_id\":\"x\"}}\n{\"v\":[70000,0]}\n";
    let wrote = call(&node, "POST", "/h/_bulk", Some(bulk));
    assert!(wrote.text().contains("\"errors\":true"), "{}", wrote.text());
    assert!(wrote.text().contains("half_float"), "{}", wrote.text());
    let query = r#"{"query":{"knn":{"v":{"vector":[70000,0],"k":1}}}}"#;
    let found = call(&node, "POST", "/h/_search", Some(query));
    assert_eq!(found.status, 400, "{}", found.text());
}
