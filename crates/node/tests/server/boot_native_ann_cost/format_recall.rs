//! Recall and wall time of the native formats against a Lucene HNSW field on
//! the S3 emulator, over clustered vectors with brute-force truth (run with
//! `--ignored --nocapture`). `ANN_DOCS` sets the corpus size (default
//! 30,000), `ANN_DIM` the dimension (default 32), `ANN_GET_MS` the emulator's
//! GET latency.

use std::time::Instant;

use std::sync::Arc;

use oss_blob::Emulator;
use oss_blob::emulator::http::S3Server;
use oss_blob::s3::sigv4::Credentials;
use oss_node::boot::{Node, NodeConfig, start};
use serde_json::json;

use crate::support;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> f32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 40) as f32 / (1u64 << 24) as f32) - 0.5
    }
}

fn clustered(n: usize, dim: usize, centers: usize, seed: u64) -> Vec<Vec<f32>> {
    let mut rng = Rng(seed);
    let cs: Vec<Vec<f32>> = (0..centers)
        .map(|_| (0..dim).map(|_| rng.next() * 4.0).collect())
        .collect();
    (0..n)
        .map(|i| cs[i % centers].iter().map(|x| x + rng.next()).collect())
        .collect()
}

fn env(key: &str, default: usize) -> usize {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn boot(endpoint: &str, tier: &str) -> Node {
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "ann",
                "OSS_TAIL_OVERLAY" => "false",
                "OSS_STORE" => "s3",
                "OSS_S3_ENDPOINT" => endpoint,
                "OSS_S3_BUCKET" => "ann",
                "OSS_S3_REGION" => "us-east-1",
                "OSS_S3_ACCESS_KEY" => "access",
                "OSS_S3_SECRET_KEY" => "secret",
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                "OSS_PAGE_CACHE_DIR" => tier,
                "OSS_PAGE_CACHE_BYTES" => "268435456",
                "OSS_DISK_HNSW_SPILL_BYTES" => "268435456",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .unwrap();
    start(&config).unwrap()
}

fn call(node: &Node, method: &str, path: &str, body: Option<&str>) -> serde_json::Value {
    let reply = support::request(node.addr(), method, path, body.map(str::as_bytes));
    assert_eq!(reply.status, 200, "{method} {path}: {}", reply.text());
    serde_json::from_str(&reply.text()).unwrap()
}

#[test]
#[ignore = "a measurement: run by hand with --release --nocapture"]
#[allow(clippy::print_stdout)]
fn native_formats_recall_on_the_emulator() {
    let store = Arc::new(Emulator::new(1 << 31, 19));
    let server = S3Server::start(
        Arc::clone(&store),
        "ann",
        "us-east-1",
        Credentials::new("access", "secret"),
    )
    .unwrap();
    let endpoint = server.endpoint();
    let (docs, dim) = (env("ANN_DOCS", 30_000), env("ANN_DIM", 32));
    let vectors = clustered(docs, dim, 30, 5);
    let queries = clustered(30, dim, 30, 77);
    let truth: Vec<Vec<usize>> = queries
        .iter()
        .map(|q| {
            let mut all: Vec<(f32, usize)> = vectors
                .iter()
                .enumerate()
                .map(|(i, v)| (v.iter().zip(q).map(|(a, b)| (a - b) * (a - b)).sum(), i))
                .collect();
            all.sort_by(|a, b| a.0.total_cmp(&b.0));
            all.into_iter().take(10).map(|(_, i)| i).collect()
        })
        .collect();
    let tier = oss_testkit::TempDir::new("rustfs-ann-tier");
    let tier_path = tier.path().display().to_string();
    let node = boot(&endpoint, &tier_path);
    call(
        &node,
        "PUT",
        "/_cluster/settings",
        Some(concat!(
            r#"{"persistent":{"serverless.wal.node_log.commits.staging":false,"#,
            r#""serverless.wal.node_log.commits.logged":false,"#,
            r#""serverless.wal.node_log.commits.open_from_logged":false}}"#,
        )),
    );
    let fields: [(&str, serde_json::Value); 5] = [
        (
            "hnsw",
            json!({"engine": "lucene", "name": "hnsw", "space_type": "l2"}),
        ),
        (
            "ivf",
            json!({"engine": "extended", "name": "ivf", "space_type": "l2"}),
        ),
        (
            "disk-bbq",
            json!({"engine": "extended", "name": "disk_hnsw", "space_type": "l2", "parameters": {"quantizer": "bbq"}}),
        ),
        (
            "disk-nibble",
            json!({"engine": "extended", "name": "disk_hnsw", "space_type": "l2"}),
        ),
        (
            "disk-int7",
            json!({"engine": "extended", "name": "disk_hnsw", "space_type": "l2", "parameters": {"quantizer": "int7"}}),
        ),
    ];
    for (name, method) in &fields {
        let mapping = json!({
            "settings": {"index.knn": true, "number_of_replicas": 0, "refresh_interval": "-1"},
            "mappings": {"properties": {"v": {"type": "knn_vector", "dimension": dim, "method": method}}}
        });
        call(
            &node,
            "PUT",
            &format!("/{name}"),
            Some(&mapping.to_string()),
        );
        let started = Instant::now();
        for (chunk, batch) in vectors.chunks(1000).enumerate() {
            let mut body = String::new();
            for (offset, vector) in batch.iter().enumerate() {
                let id = chunk * 1000 + offset;
                body.push_str(
                    &json!({"index": {"_index": name, "_id": id.to_string()}}).to_string(),
                );
                body.push('\n');
                body.push_str(&json!({"v": vector}).to_string());
                body.push('\n');
            }
            let reply = support::request(node.addr(), "POST", "/_bulk", Some(body.as_bytes()));
            assert_eq!(reply.status, 200, "{}", reply.text());
        }
        call(&node, "POST", &format!("/{name}/_refresh"), None);
        println!("{name}: loaded {docs} in {:?}", started.elapsed());
    }
    drop(node);
    let get_ms = env("ANN_GET_MS", 0) as u64;
    for op in [oss_blob::S3Op::Get, oss_blob::S3Op::GetRange] {
        store.set_latency(
            op,
            oss_blob::emulator::faults::Latency {
                base: std::time::Duration::from_millis(get_ms),
                jitter: std::time::Duration::from_millis(get_ms / 2),
            },
        );
    }
    for (name, _) in &fields {
        let tier = oss_testkit::TempDir::new("rustfs-ann-cold");
        let node = boot(&endpoint, &tier.path().display().to_string());
        let mut found = 0;
        let mut first = None;
        let mut rest = std::time::Duration::ZERO;
        for (qi, q) in queries.iter().enumerate() {
            let query = json!({"size": 10, "query": {"knn": {"v": {"vector": q, "k": 10}}}});
            let started = Instant::now();
            let reply = call(
                &node,
                "POST",
                &format!("/{name}/_search"),
                Some(&query.to_string()),
            );
            let took = started.elapsed();
            if qi == 0 {
                first = Some(took);
            } else {
                rest += took;
            }
            found += reply["hits"]["hits"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|h| truth[qi].contains(&h["_id"].as_str().unwrap().parse().unwrap()))
                .count();
        }
        println!(
            "{name}: recall@10 {:.3} over {} queries, first query {:?}, later mean {:?}",
            found as f64 / (queries.len() * 10) as f64,
            queries.len(),
            first.unwrap(),
            rest / (queries.len() as u32 - 1),
        );
    }
}
