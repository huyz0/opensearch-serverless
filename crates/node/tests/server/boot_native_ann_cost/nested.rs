//! Native ANN over a nested field, checked against a Lucene HNSW field.

use std::sync::Arc;

use oss_blob::Emulator;
use oss_blob::emulator::http::S3Server;
use oss_blob::s3::sigv4::Credentials;
use oss_node::boot::Node;
use serde_json::{Value, json};

use super::{DIM, boot_with_staging, call, publish_directly, vector};
use crate::support;

fn create_nested(node: &Node, name: &str, engine: &str, method: &str) {
    let mapping = json!({
        "settings": {"index.knn": true, "number_of_replicas": 0, "refresh_interval": "-1"},
        "mappings": {"properties": {"items": {"type": "nested", "properties": {
            "v": {"type": "knn_vector", "dimension": DIM,
                  "method": {"engine": engine, "name": method, "space_type": "l2"}}
        }}}}
    });
    call(node, "PUT", &format!("/{name}"), Some(&mapping.to_string()));
    let mut body = String::new();
    for id in 0..120 {
        body.push_str(&json!({"index": {"_index": name, "_id": id.to_string()}}).to_string());
        body.push('\n');
        let items: Vec<Value> = (0..2).map(|c| json!({"v": vector(id * 2 + c)})).collect();
        body.push_str(&json!({"items": items}).to_string());
        body.push('\n');
    }
    let reply = support::request(
        node.addr(),
        "POST",
        "/_bulk?refresh=true",
        Some(body.as_bytes()),
    );
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert!(
        reply.text().contains("\"errors\":false"),
        "{}",
        reply.text()
    );
}

fn nested_top(node: &Node, name: &str) -> Vec<(String, f64)> {
    let query = json!({"size": 5, "query": {"nested": {"path": "items", "query": {
        "knn": {"items.v": {"vector": vector(7), "k": 5}}
    }}}});
    let reply = call(
        node,
        "POST",
        &format!("/{name}/_search"),
        Some(&query.to_string()),
    );
    reply["hits"]["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| {
            (
                h["_id"].as_str().unwrap().to_owned(),
                h["_score"].as_f64().unwrap(),
            )
        })
        .collect()
}

#[test]
fn native_ivf_over_a_nested_field_ranks_parents_like_lucene_hnsw() {
    let server = S3Server::start(
        Arc::new(Emulator::new(1 << 25, 19)),
        "ann",
        "us-east-1",
        Credentials::new("access", "secret"),
    )
    .unwrap();
    let node = boot_with_staging(&server, None);
    publish_directly(&node);
    create_nested(&node, "plain", "lucene", "hnsw");
    create_nested(&node, "ivf", "extended", "ivf");
    let want = nested_top(&node, "plain");
    assert_eq!(want.len(), 5);
    let got = nested_top(&node, "ivf");
    let ids = |hits: &[(String, f64)]| hits.iter().map(|h| h.0.clone()).collect::<Vec<_>>();
    assert_eq!(ids(&got), ids(&want));
    for (a, b) in got.iter().zip(&want) {
        assert!((a.1 - b.1).abs() < 1e-4, "{a:?} vs {b:?}");
    }
}

#[test]
fn native_nested_refuses_disk_hnsw_and_radial() {
    let server = S3Server::start(
        Arc::new(Emulator::new(1 << 25, 19)),
        "ann",
        "us-east-1",
        Credentials::new("access", "secret"),
    )
    .unwrap();
    let tier = oss_testkit::TempDir::new("boot-native-ann-nested-refusal");
    let node = boot_with_staging(&server, Some(&tier.path().display().to_string()));
    publish_directly(&node);
    for (name, method, knn) in [
        ("disk", "disk_hnsw", json!({"vector": vector(7), "k": 5})),
        ("ivf", "ivf", json!({"vector": vector(7), "min_score": 0.1})),
    ] {
        if method == "disk_hnsw" && !cfg!(unix) {
            continue;
        }
        create_nested(&node, name, "extended", method);
        let query = json!({"query": {"nested": {"path": "items", "query": {
            "knn": {"items.v": knn}
        }}}});
        let reply = support::request(
            node.addr(),
            "POST",
            &format!("/{name}/_search"),
            Some(query.to_string().as_bytes()),
        );
        assert_eq!(reply.status, 400, "{name}: {}", reply.text());
        assert!(
            reply.text().contains("plain top-k only"),
            "{name}: {}",
            reply.text()
        );
    }
}
