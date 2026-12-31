//! Refreshed vector writes must be visible without an already open reader.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::support;
use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;
use serde_json::{Value, json};

fn boot(root: &std::path::Path, id: &str) -> Node {
    let root = root.display().to_string();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => id,
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                "OSS_KNN" | "OSS_NESTED" => "true",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .unwrap();
    start(&config).unwrap()
}

fn call(node: &Node, method: &str, path: &str, body: Option<Value>) -> Value {
    let text = body.map(|v| v.to_string());
    let reply = support::request(
        node.addr(),
        method,
        path,
        text.as_deref().map(str::as_bytes),
    );
    assert!(
        reply.status < 300,
        "{method} {path}: {} {}",
        reply.status,
        reply.text()
    );
    serde_json::from_str(&reply.text()).unwrap()
}

// docs/specs/vector-refresh-publication AC-1
#[test]
#[ignore = "slow"]
fn cold_reader_searches_refreshed_vectors_and_their_updates_and_deletes() {
    let dir = TempDir::new("vector-refresh-publication");
    let node = boot(dir.path(), "writer");
    call(
        &node,
        "PUT",
        "/vec",
        Some(
            json!({"settings":{"index.knn":true},"mappings":{"properties":{
                "v":{"type":"knn_vector","dimension":3,"method":{"name":"hnsw","engine":"lucene"}},
                "text":{"type":"text"}
            }}}),
        ),
    );
    // No search occurs until every refreshing write was acknowledged.
    for i in 0..5 {
        call(
            &node,
            "PUT",
            &format!("/vec/_doc/{i}?refresh=true"),
            Some(json!({"v":[i,0,0],"text":"quick brown fox"})),
        );
    }
    // The second coordinator has never opened this index or held its tail.
    let reader = boot(dir.path(), "reader");
    let lexical = call(
        &reader,
        "POST",
        "/vec/_search",
        Some(json!({"query":{"match_phrase":{"text":"brown fox"}}})),
    );
    assert_eq!(lexical["hits"]["total"]["value"], 5);
    let ann = || {
        call(
            &reader,
            "POST",
            "/vec/_search",
            Some(json!({"query":{"knn":{"v":{"vector":[0,0,0],"k":5}}}})),
        )
    };
    let first = ann();
    assert_eq!(first["hits"]["hits"].as_array().unwrap().len(), 5);
    assert_eq!(first["hits"]["hits"][0]["_id"], "0");
    assert_eq!(first["hits"]["hits"][0]["_score"], 1.0);
    call(
        &node,
        "POST",
        "/vec/_update/0?refresh=true",
        Some(json!({"doc":{"v":[9,0,0]}})),
    );
    call(&node, "DELETE", "/vec/_doc/1?refresh=true", None);
    let updated = ann();
    let hits = updated["hits"]["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 4);
    let mut ids = hits
        .iter()
        .map(|hit| hit["_id"].as_str().unwrap())
        .collect::<Vec<_>>();
    ids.sort_unstable();
    assert_eq!(ids, ["0", "2", "3", "4"]);
    let zero = hits.iter().find(|hit| hit["_id"] == "0").unwrap();
    assert_eq!(zero["_source"]["v"], json!([9.0, 0.0, 0.0]));
    assert!((zero["_score"].as_f64().unwrap() - 1.0 / 82.0).abs() < 0.000001);
}
