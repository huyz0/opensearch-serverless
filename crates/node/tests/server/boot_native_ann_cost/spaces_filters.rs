//! Native ANN spaces and `knn` filters, checked against a Lucene HNSW field.

use std::sync::Arc;

use oss_blob::Emulator;
use oss_blob::emulator::http::S3Server;
use oss_blob::s3::sigv4::Credentials;
use oss_node::boot::Node;
use serde_json::{Value, json};

use super::{DIM, Traffic, boot_with_staging, call, publish_directly, vector};
use crate::support;

fn create_in_space(node: &Node, name: &str, engine: &str, method: &str, space: &str) {
    let mapping = json!({
        "settings": {"index.knn": true, "number_of_replicas": 0, "refresh_interval": "-1"},
        "mappings": {"properties": {"v": {
            "type": "knn_vector",
            "dimension": DIM,
            "method": {"engine": engine, "name": method, "space_type": space}
        }}}
    });
    call(node, "PUT", &format!("/{name}"), Some(&mapping.to_string()));
}

fn load(node: &Node, name: &str, docs: usize) {
    let mut body = String::new();
    for id in 0..docs {
        body.push_str(&json!({"index": {"_index": name, "_id": id.to_string()}}).to_string());
        body.push('\n');
        body.push_str(&json!({"v": vector(id)}).to_string());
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

fn top(node: &Node, name: &str, k: usize) -> Vec<(String, f64)> {
    let query = json!({"size": k, "query": {"knn": {"v": {"vector": vector(7), "k": k}}}});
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
fn native_ann_cosine_and_inner_product_rank_and_score_like_lucene_hnsw() {
    let server = S3Server::start(
        Arc::new(Emulator::new(1 << 24, 19)),
        "ann",
        "us-east-1",
        Credentials::new("access", "secret"),
    )
    .unwrap();
    let tier = oss_testkit::TempDir::new("boot-native-ann-spaces");
    let node = boot_with_staging(&server, Some(&tier.path().display().to_string()));
    publish_directly(&node);
    for space in ["cosinesimil", "innerproduct"] {
        create_in_space(&node, &format!("plain-{space}"), "lucene", "hnsw", space);
        load(&node, &format!("plain-{space}"), 60);
        let expected = top(&node, &format!("plain-{space}"), 5);
        assert_eq!(expected.len(), 5);
        for method in ["ivf", "disk_hnsw"] {
            if method == "disk_hnsw" && !cfg!(unix) {
                continue;
            }
            let name = format!("{method}-{space}");
            create_in_space(&node, &name, "extended", method, space);
            load(&node, &name, 60);
            let got = top(&node, &name, 5);
            let ids = |hits: &[(String, f64)]| hits.iter().map(|h| h.0.clone()).collect::<Vec<_>>();
            assert_eq!(ids(&got), ids(&expected), "{name}");
            for (a, b) in got.iter().zip(&expected) {
                assert!((a.1 - b.1).abs() < 1e-4, "{name}: {a:?} vs {b:?}");
            }
        }
    }
}

fn create_grouped(node: &Node, name: &str, engine: &str, method: &str) {
    let mapping = json!({
        "settings": {"index.knn": true, "number_of_replicas": 0, "refresh_interval": "-1"},
        "mappings": {"properties": {
            "g": {"type": "integer"},
            "v": {"type": "knn_vector", "dimension": DIM,
                  "method": {"engine": engine, "name": method, "space_type": "l2"}}
        }}
    });
    call(node, "PUT", &format!("/{name}"), Some(&mapping.to_string()));
    let mut body = String::new();
    for id in 0..90 {
        body.push_str(&json!({"index": {"_index": name, "_id": id.to_string()}}).to_string());
        body.push('\n');
        body.push_str(&json!({"g": id % 3, "v": vector(id)}).to_string());
        body.push('\n');
    }
    let reply = support::request(
        node.addr(),
        "POST",
        "/_bulk?refresh=true",
        Some(body.as_bytes()),
    );
    assert_eq!(reply.status, 200, "{}", reply.text());
}

fn filtered(node: &Node, name: &str, filter: Value) -> Vec<String> {
    let query = json!({"size": 5, "query": {"knn": {"v": {
        "vector": vector(7), "k": 5, "filter": filter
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
        .map(|h| h["_id"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn native_ann_knn_filter_returns_the_filtered_nearest_like_lucene_hnsw() {
    let server = S3Server::start(
        Arc::new(Emulator::new(1 << 24, 19)),
        "ann",
        "us-east-1",
        Credentials::new("access", "secret"),
    )
    .unwrap();
    let tier = oss_testkit::TempDir::new("boot-native-ann-filter");
    let node = boot_with_staging(&server, Some(&tier.path().display().to_string()));
    publish_directly(&node);
    create_grouped(&node, "plain", "lucene", "hnsw");
    for filter in [
        json!({"term": {"g": 1}}),
        json!({"range": {"g": {"gte": 2}}}),
        json!({"term": {"g": 9}}),
    ] {
        let expected = filtered(&node, "plain", filter.clone());
        for method in ["ivf", "disk_hnsw"] {
            if method == "disk_hnsw" && !cfg!(unix) {
                continue;
            }
            let name = format!("{method}-grouped");
            if filter == json!({"term": {"g": 1}}) {
                create_grouped(&node, &name, "extended", method);
            }
            assert_eq!(
                filtered(&node, &name, filter.clone()),
                expected,
                "{name} {filter}"
            );
        }
    }
}

fn search_with(node: &Node, name: &str, knn: Value) -> Vec<(String, f64)> {
    let query = json!({"size": 20, "query": {"knn": {"v": knn}}});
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
fn native_ann_radial_and_rescore_answer_like_lucene_hnsw() {
    let server = S3Server::start(
        Arc::new(Emulator::new(1 << 24, 19)),
        "ann",
        "us-east-1",
        Credentials::new("access", "secret"),
    )
    .unwrap();
    let tier = oss_testkit::TempDir::new("boot-native-ann-radial");
    let node = boot_with_staging(&server, Some(&tier.path().display().to_string()));
    publish_directly(&node);
    create_in_space(&node, "plain", "lucene", "hnsw", "l2");
    load(&node, "plain", 60);
    let ranked = top(&node, "plain", 10);
    let cut = ranked[4].1 - 1e-9;
    let radial = [
        json!({"vector": vector(7), "min_score": cut}),
        json!({"vector": vector(7), "max_distance": 1.0 / cut - 1.0}),
    ];
    let rescored = [
        json!({"vector": vector(7), "k": 5, "rescore": true}),
        json!({"vector": vector(7), "k": 5, "rescore": {"oversample_factor": 2.0}}),
    ];
    for method in ["ivf", "disk_hnsw"] {
        if method == "disk_hnsw" && !cfg!(unix) {
            continue;
        }
        let name = format!("{method}-radial");
        create_in_space(&node, &name, "extended", method, "l2");
        load(&node, &name, 60);
        for knn in radial.iter().chain(&rescored) {
            let want = search_with(&node, "plain", knn.clone());
            let got = search_with(&node, &name, knn.clone());
            let ids = |hits: &[(String, f64)]| hits.iter().map(|h| h.0.clone()).collect::<Vec<_>>();
            assert_eq!(ids(&got), ids(&want), "{name} {knn}");
            assert!(!got.is_empty(), "{name} {knn}");
            for (a, b) in got.iter().zip(&want) {
                assert!((a.1 - b.1).abs() < 1e-4, "{name} {knn}: {a:?} vs {b:?}");
            }
        }
    }
}

#[test]
fn native_ann_method_parameters_reach_their_search() {
    let server = S3Server::start(
        Arc::new(Emulator::new(1 << 25, 19)),
        "ann",
        "us-east-1",
        Credentials::new("access", "secret"),
    )
    .unwrap();
    let tier = oss_testkit::TempDir::new("boot-native-ann-params");
    let node = boot_with_staging(&server, Some(&tier.path().display().to_string()));
    publish_directly(&node);
    create_in_space(&node, "plain", "lucene", "hnsw", "l2");
    load(&node, "plain", 600);
    let exact = search_with(&node, "plain", json!({"vector": vector(7), "k": 10}));
    let ids = |hits: &[(String, f64)]| hits.iter().map(|h| h.0.clone()).collect::<Vec<_>>();
    let reject = |name: &str, knn: Value, text: &str| {
        let query = json!({"query": {"knn": {"v": knn}}}).to_string();
        let reply = support::request(
            node.addr(),
            "POST",
            &format!("/{name}/_search"),
            Some(query.as_bytes()),
        );
        assert_eq!(reply.status, 400, "{name} {knn}: {}", reply.text());
        assert!(
            reply.text().contains(text),
            "{name} {knn}: {}",
            reply.text()
        );
    };
    for (method, good, other, unknown) in [
        ("ivf", "nprobes", "ef_search", "ef_search"),
        ("disk_hnsw", "ef_search", "nprobes", "nprobes"),
    ] {
        if method == "disk_hnsw" && !cfg!(unix) {
            continue;
        }
        let name = format!("{method}-params");
        create_in_space(&node, &name, "extended", method, "l2");
        load(&node, &name, 600);
        let wide = search_with(
            &node,
            &name,
            json!({"vector": vector(7), "k": 10, "method_parameters": {good: 10000}}),
        );
        assert_eq!(ids(&wide), ids(&exact), "{name} {good}");
        let one = search_with(
            &node,
            &name,
            json!({"vector": vector(7), "k": 10, "method_parameters": {good: 1}}),
        );
        assert!(!one.is_empty() && one.len() <= 10, "{name} {good} 1");
        reject(
            &name,
            json!({"vector": vector(7), "k": 10, "method_parameters": {other: 5}}),
            &format!("Unknown parameter '{unknown}' found"),
        );
        reject(
            &name,
            json!({"vector": vector(7), "k": 10, "method_parameters": {good: 10001}}),
            "not served by this node yet",
        );
        reject(
            &name,
            json!({"vector": vector(7), "min_score": 0.5, "method_parameters": {good: 5}}),
            "plain top-k only",
        );
    }
}

/// Prints the object-store GETs and bytes of a cold top-k and two radial
/// searches over each format, and what each radial finds of the exact count
/// (run with `--ignored --nocapture`).
#[test]
#[ignore = "prints GET counts, bytes and recall from the S3 emulator"]
#[allow(clippy::print_stdout)]
fn native_ann_radial_cost_and_recall() {
    if !cfg!(unix) {
        return;
    }
    let store = Arc::new(Emulator::new(1 << 30, 19));
    let server = S3Server::start(
        Arc::clone(&store),
        "ann",
        "us-east-1",
        Credentials::new("access", "secret"),
    )
    .unwrap();
    let docs: usize = std::env::var("RADIAL_DOCS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(30_000);
    let first = boot_with_staging(&server, None);
    publish_directly(&first);
    let methods = [
        ("lucene", "hnsw"),
        ("extended", "ivf"),
        ("extended", "disk_hnsw"),
    ];
    for (engine, method) in methods {
        create_in_space(&first, method, engine, method, "l2");
        for batch in (0..docs).step_by(1000) {
            let mut body = String::new();
            for id in batch..(batch + 1000).min(docs) {
                body.push_str(
                    &json!({"index": {"_index": method, "_id": id.to_string()}}).to_string(),
                );
                body.push('\n');
                body.push_str(&json!({"v": vector(id)}).to_string());
                body.push('\n');
            }
            let reply = support::request(first.addr(), "POST", "/_bulk", Some(body.as_bytes()));
            assert_eq!(reply.status, 200, "{}", reply.text());
        }
        call(&first, "POST", &format!("/{method}/_refresh"), None);
    }
    // Exact scores of the whole corpus, from the Lucene field's exact answer.
    let query = json!({"size": 10000, "query": {"knn": {"v": {"vector": vector(7), "k": 10000}}}});
    let reply = call(&first, "POST", "/hnsw/_search", Some(&query.to_string()));
    let exact_ids: Vec<String> = reply["hits"]["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["_id"].as_str().unwrap().to_owned())
        .collect();
    let scores: Vec<f64> = reply["hits"]["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["_score"].as_f64().unwrap())
        .collect();
    drop(first);
    // Reads wait as an object store's do once the corpus is loaded.
    let get_ms: u64 = std::env::var("RADIAL_GET_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    for op in [oss_blob::S3Op::Get, oss_blob::S3Op::GetRange] {
        store.set_latency(
            op,
            oss_blob::emulator::faults::Latency {
                base: std::time::Duration::from_millis(get_ms),
                jitter: std::time::Duration::from_millis(get_ms / 2),
            },
        );
    }
    for want in [10usize, 1000] {
        let cut = scores[want - 1] - 1e-9;
        let shapes = [
            ("top-k", json!({"vector": vector(7), "k": want})),
            ("radial", json!({"vector": vector(7), "min_score": cut})),
        ];
        for (_, method) in methods {
            for (shape, knn) in &shapes {
                let tier = oss_testkit::TempDir::new("native-ann-radial-scale");
                let stage = (method == "disk_hnsw").then(|| tier.path().display().to_string());
                let node = boot_with_staging(&server, stage.as_deref());
                let before = Traffic::sample(&server);
                let query = json!({"size": 10000, "query": {"knn": {"v": knn}}});
                let started = std::time::Instant::now();
                let hits = call(
                    &node,
                    "POST",
                    &format!("/{method}/_search"),
                    Some(&query.to_string()),
                );
                let found: Vec<&str> = hits["hits"]["hits"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|h| h["_id"].as_str().unwrap())
                    .collect();
                let hits = found.len();
                let right = found
                    .iter()
                    .filter(|id| exact_ids[..want].iter().any(|e| e == **id))
                    .count();
                let used = before.since(&server);
                println!(
                    "want={want:5} {method:10} {shape:7} hits={hits:5} right={right:5} GET={:3} bytes={:9} ms={}",
                    used.count(oss_blob::S3Op::Get),
                    used.read,
                    started.elapsed().as_millis()
                );
            }
        }
    }
}
