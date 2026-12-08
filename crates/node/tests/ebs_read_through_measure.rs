//! docs/specs/ebs-holder-routing slice 2: emulator measurements, run by
//! hand (`cargo test -p oss-node --all-features --test
//! ebs_read_through_measure -- --ignored --nocapture`; `--release` too). Provisional: one
//! sandbox, the fs store (far faster than S3, so latencies here do not
//! show what a peer saves), every node on one machine. The counts are the
//! result: how many of a cold node's missed reads a peer could answer, how
//! many name only a node pack, and the S3 GETs a cold search makes.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
#![allow(clippy::disallowed_methods)]
// A by-hand measurement: counts and rates in plain arithmetic.
#![allow(
    clippy::arithmetic_side_effects,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

#[path = "support/mod.rs"]
mod support;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::FsStore;
use oss_node::boot::{Node, start};
use oss_testkit::TempDir;

fn node(id: &str, root: &Path, copies: &Path, packs: bool) -> Node {
    let (root, copies) = (root.display().to_string(), copies.display().to_string());
    let packs = if packs { "true" } else { "false" };
    let lookup = |key: &str| {
        Some(
            match key {
                "OSS_NODE_ID" => id,
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => &root,
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                "OSS_LOCAL_COPY_DIR" => &copies,
                "OSS_LOCAL_COPY_BYTES" => "2147483648",
                "OSS_LOCAL_COPY_MAX_EXTENTS" => "100000",
                "OSS_REFRESH_VISIBILITY" => "owner",
                "OSS_CLUSTER_SETTINGS_POLL_MS" => "100",
                "OSS_NODE_ATTR_ZONE" => "az1",
                "OSS_NODE_PACKS" => packs,
                _ => return None,
            }
            .to_owned(),
        )
    };
    let (config, _) = oss_node::boot::persisted::node_config(lookup).expect("valid");
    start(&config).expect("starts")
}

fn seed(root: &Path, peer_reads: &str) {
    let store: Arc<dyn oss_blob::BlobStore> = Arc::new(FsStore::new(root).unwrap());
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    oss_meta::ClusterConfig::new(store, "")
        .unwrap()
        .update(
            &[
                ("serverless.copies.holder.enabled", Some("true")),
                (
                    "cluster.routing.allocation.disk.threshold_enabled",
                    Some("false"),
                ),
                ("serverless.copies.publish_gate", Some("enforce")),
                ("serverless.copies.min", Some("2")),
                ("serverless.copies.min_zones", Some("1")),
                ("serverless.copies.confirm_timeout_millis", Some("10000")),
                ("serverless.copies.peer_reads", Some(peer_reads)),
                // A searcher's own copies crawl, so it stays cold; holders
                // keep their pace.
                ("indices.recovery.max_bytes_per_sec", Some("1b")),
                ("indices.replication.max_bytes_per_sec", Some("1gb")),
            ],
            &mut buf,
        )
        .unwrap();
}

/// GET and ranged GET requests node `node` made, from its metrics.
fn gets(node: &Node) -> u64 {
    let text = support::request(node.addr(), "GET", "/_prometheus/metrics", None).text();
    text.lines()
        .filter(|l| {
            l.starts_with("oss_s3_requests_total{op=\"get\"}")
                || l.starts_with("oss_s3_requests_total{op=\"get_range\"}")
        })
        .filter_map(|l| l.rsplit(' ').next()?.parse::<f64>().ok())
        .sum::<f64>() as u64
}

/// The node's `read_through` stats object, as text.
fn read_through(node: &Node) -> String {
    let text = support::request(
        node.addr(),
        "GET",
        "/_nodes/_local/stats/serverless_copies",
        None,
    )
    .text();
    text.find(r#""read_through":{"#)
        .and_then(|at| {
            let rest = &text[at..];
            rest.find('}').map(|end| rest[..=end].to_owned())
        })
        .unwrap_or_default()
}

fn percentile(sorted: &[Duration], p: usize) -> Duration {
    let at = (sorted.len().saturating_mul(p) / 100).min(sorted.len().saturating_sub(1));
    sorted[at]
}

/// Loads `batches` bulk batches of `docs` documents into `index`, each
/// followed by a refresh that publishes.
fn load(addr: std::net::SocketAddr, index: &str, batches: u32, docs: u32) {
    let ok = r#""failed":0"#;
    for b in 0..batches {
        let mut body = String::new();
        for d in 0..docs {
            let words: Vec<String> = (0..24)
                .map(|w| format!("w{}", (b * 7 + d * 13 + w * 31) % 997))
                .collect();
            body.push_str(&format!(
                "{{\"index\":{{\"_id\":\"{b}-{d}\"}}}}\n{{\"t\":\"{}\",\"n\":{d}}}\n",
                words.join(" ")
            ));
        }
        let put = support::request(
            addr,
            "POST",
            &format!("/{index}/_bulk"),
            Some(body.as_bytes()),
        );
        assert!((200..300).contains(&put.status), "{}", put.text());
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let refresh = support::request(addr, "POST", &format!("/{index}/_refresh"), None);
            if refresh.text().contains(ok) {
                break;
            }
            assert!(Instant::now() < deadline, "{}", refresh.text());
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// One fleet: three nodes loaded, then a fourth, cold, searching.
fn run(label: &str, peer_reads: &str, packs: bool) {
    let batches: u32 = std::env::var("MEASURE_BATCHES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10);
    let docs: u32 = std::env::var("MEASURE_DOCS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2000);
    let dir = TempDir::new("ebs-read-through-measure");
    let root = dir.path().join("store");
    std::fs::create_dir_all(&root).unwrap();
    seed(&root, peer_reads);
    let nodes: Vec<Node> = (1..=3)
        .map(|i| {
            node(
                &format!("n{i}"),
                &root,
                &dir.path().join(format!("c{i}")),
                packs,
            )
        })
        .collect();
    std::thread::sleep(Duration::from_secs(2));
    let addr = nodes[0].addr();
    let two = br#"{"settings":{"number_of_shards":2}}"#;
    assert_eq!(support::request(addr, "PUT", "/r", Some(two)).status, 200);
    load(addr, "r", batches, docs);
    let cold = node("n4", &root, &dir.path().join("c4"), packs);
    std::thread::sleep(Duration::from_secs(2));
    let before = gets(&cold);
    let mut took = Vec::new();
    let queries = 40;
    for q in 0..queries {
        let body = format!(
            r#"{{"query":{{"match":{{"t":"w{}"}}}},"size":5}}"#,
            q * 17 % 997
        );
        let started = Instant::now();
        let found = support::request(cold.addr(), "POST", "/r/_search", Some(body.as_bytes()));
        took.push(started.elapsed());
        assert_eq!(found.status, 200, "{}", found.text());
    }
    let s3 = gets(&cold).saturating_sub(before);
    took.sort();
    println!(
        "{label:28} cold searches {queries}: p50 {:?} max {:?}; cold node S3 GETs {s3} ({:.1} a search); read_through {}",
        percentile(&took, 50),
        took.last().copied().unwrap_or_default(),
        s3 as f64 / f64::from(queries),
        read_through(&cold),
    );
}

#[test]
#[ignore = "measurement, run by hand"]
fn a_cold_searchers_reads_under_each_mode() {
    run("packs on, copies (shadow)", "copies", true);
    run("packs off, copies (shadow)", "copies", false);
    run("packs off, read_through", "read_through", false);
    run("packs on, read_through", "read_through", true);
}
