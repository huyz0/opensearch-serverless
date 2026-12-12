//! docs/specs/ebs-opt-in AC-9: emulator measurements, run by hand
//! (`cargo test --release -p oss-node --all-features --test
//! ebs_opt_in_measure -- --ignored --nocapture`). Provisional: one sandbox,
//! the fs store, every node on one machine.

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

fn node(id: &str, root: &Path, copies: &Path, zone: &str) -> Node {
    let (root, copies) = (root.display().to_string(), copies.display().to_string());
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
                "OSS_NODE_ATTR_ZONE" => zone,
                _ => return None,
            }
            .to_owned(),
        )
    };
    let (config, _) = oss_node::boot::persisted::node_config(lookup).expect("valid");
    start(&config).expect("starts")
}

fn seed(root: &Path, pairs: &[(&str, Option<&str>)]) {
    let store: Arc<dyn oss_blob::BlobStore> = Arc::new(FsStore::new(root).unwrap());
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    oss_meta::ClusterConfig::new(store, "")
        .unwrap()
        .update(pairs, &mut buf)
        .unwrap();
}

fn set(addr: std::net::SocketAddr, key: &str, value: &str) {
    let body = format!(r#"{{"persistent":{{"{key}":"{value}"}}}}"#);
    let reply = support::request(addr, "PUT", "/_cluster/settings", Some(body.as_bytes()));
    assert_eq!(reply.status, 200, "{}", reply.text());
    std::thread::sleep(Duration::from_millis(600));
}

/// GET and ranged GET requests node `node` made, from its metrics.
fn gets(node: &Node) -> u64 {
    let text = support::request(node.addr(), "GET", "/_prometheus/metrics", None).text();
    text.lines()
        .filter(|l| {
            l.starts_with("oss_s3_requests_total{op=\"get\"}")
                || l.starts_with("oss_s3_requests_total{op=\"get_range\"}")
        })
        // Shown in thousandths, as `12.000`.
        .filter_map(|l| l.rsplit(' ').next()?.parse::<f64>().ok())
        .sum::<f64>() as u64
}

fn percentile(sorted: &[Duration], p: usize) -> Duration {
    let at = (sorted.len().saturating_mul(p) / 100).min(sorted.len().saturating_sub(1));
    sorted[at]
}

/// `rounds` writes, each followed by a timed refresh: the refreshes'
/// durations sorted, how many published, and the GETs the fleet made.
fn rounds(nodes: &[Node], index: &str, from: u32, rounds: u32) -> (Vec<Duration>, u32, u64) {
    let addr = nodes[0].addr();
    let ok = r#"{"_shards":{"total":1,"successful":1,"failed":0}}"#;
    let before: u64 = nodes.iter().map(gets).sum();
    let mut took = Vec::new();
    let mut published = 0;
    for i in from..from.saturating_add(rounds) {
        let body = format!(r#"{{"n":{i},"text":"{}"}}"#, "x".repeat(512));
        let put = support::request(
            addr,
            "PUT",
            &format!("/{index}/_doc/{i}"),
            Some(body.as_bytes()),
        );
        assert!((200..300).contains(&put.status), "{}", put.text());
        let started = Instant::now();
        let refresh = support::request(addr, "POST", &format!("/{index}/_refresh"), None);
        took.push(started.elapsed());
        if refresh.text() == ok {
            published += 1;
        }
    }
    let after: u64 = nodes.iter().map(gets).sum();
    took.sort();
    (took, published, after.saturating_sub(before))
}

#[test]
#[ignore = "measurement, run by hand"]
fn refresh_lag_and_gets_per_publish_under_each_mode() {
    let dir = TempDir::new("ebs-opt-in-measure");
    let root = dir.path().join("store");
    std::fs::create_dir_all(&root).unwrap();
    seed(
        &root,
        &[
            ("serverless.copies.holder.enabled", Some("true")),
            ("serverless.copies.min", Some("2")),
            ("serverless.copies.min_zones", Some("1")),
            ("serverless.copies.confirm_timeout_millis", Some("2000")),
        ],
    );
    let nodes: Vec<Node> = (1..=3)
        .map(|i| {
            node(
                &format!("n{i}"),
                &root,
                &dir.path().join(format!("c{i}")),
                "az1",
            )
        })
        .collect();
    std::thread::sleep(Duration::from_secs(2));
    let addr = nodes[0].addr();
    assert_eq!(support::request(addr, "PUT", "/m", None).status, 200);
    let n = 60;
    let mut from = 0;
    for (mode, peer_reads) in [
        ("off", "off"),
        ("observe", "off"),
        ("observe", "copies"),
        ("enforce", "off"),
        ("off", "off"),
    ] {
        set(addr, "serverless.copies.publish_gate", mode);
        set(addr, "serverless.copies.peer_reads", peer_reads);
        // Warm-up rounds, not counted.
        rounds(&nodes, "m", from, 5);
        from += 5;
        let (took, published, gets) = rounds(&nodes, "m", from, n);
        from += n;
        println!(
            "mode {mode:8} peer_reads {peer_reads:6}: refresh p50 {:?} p99 {:?} max {:?}; published {published}/{n}; fleet GETs {gets} ({:.2} a publish)",
            percentile(&took, 50),
            percentile(&took, 99),
            took.last().copied().unwrap_or_default(),
            gets as f64 / f64::from(n),
        );
    }
}

/// Whether `dir` holds any file, at any depth, and its bytes.
fn bytes_under(dir: &Path) -> u64 {
    std::fs::read_dir(dir).map_or(0, |entries| {
        entries
            .flatten()
            .map(|e| match e.metadata() {
                Ok(m) if m.is_file() => m.len(),
                Ok(m) if m.is_dir() => bytes_under(&e.path()),
                _ => 0,
            })
            .sum()
    })
}

#[test]
#[ignore = "measurement, run by hand"]
fn recopy_after_a_holder_is_lost() {
    let mib: u64 = std::env::var("MEASURE_MIB")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(256);
    let dir = TempDir::new("ebs-opt-in-recopy");
    let root = dir.path().join("store");
    std::fs::create_dir_all(&root).unwrap();
    seed(
        &root,
        &[
            ("serverless.copies.holder.enabled", Some("true")),
            ("serverless.copies.publish_gate", Some("enforce")),
            ("serverless.copies.min", Some("2")),
            ("serverless.copies.min_zones", Some("1")),
            ("serverless.copies.confirm_timeout_millis", Some("60000")),
        ],
    );
    let copies: Vec<_> = (1..=3).map(|i| dir.path().join(format!("c{i}"))).collect();
    let mut nodes: Vec<Option<Node>> = (1..=3)
        .map(|i| Some(node(&format!("n{i}"), &root, &copies[i - 1], "az1")))
        .collect();
    std::thread::sleep(Duration::from_secs(2));
    let addr = nodes[0].as_ref().unwrap().addr();
    let one = br#"{"settings":{"number_of_shards":1}}"#;
    assert_eq!(support::request(addr, "PUT", "/big", Some(one)).status, 200);
    // High-entropy text, so stored fields do not compress the bytes away.
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut doc = || {
        let mut text = String::with_capacity(1000);
        while text.len() < 1000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            text.push_str(&format!("{state:016x}"));
        }
        format!(r#"{{"text":"{text}"}}"#)
    };
    let batch = 1000;
    let batches = mib.saturating_mul(1024) / batch;
    let loaded = Instant::now();
    for b in 0..batches {
        let mut body = String::new();
        for d in 0..batch {
            body.push_str(&format!(
                "{{\"index\":{{\"_id\":\"{b}-{d}\"}}}}\n{}\n",
                doc()
            ));
        }
        let reply = support::request(addr, "POST", "/big/_bulk", Some(body.as_bytes()));
        assert_eq!(reply.status, 200, "{}", reply.text());
    }
    let ok = r#"{"_shards":{"total":1,"successful":1,"failed":0}}"#;
    let refresh = support::request(addr, "POST", "/big/_refresh", None).text();
    assert_eq!(refresh, ok);
    let flushed = support::request(addr, "POST", "/big/_forcemerge?max_num_segments=1", None);
    println!(
        "loaded {mib} MiB of documents in {:?} (force merge {})",
        loaded.elapsed(),
        flushed.status
    );
    // A write and refresh so the merged commit is the one held.
    support::request(addr, "PUT", "/big/_doc/after", Some(br#"{"text":"z"}"#));
    assert_eq!(
        support::request(addr, "POST", "/big/_refresh", None).text(),
        ok
    );
    std::thread::sleep(Duration::from_secs(1));
    let held: Vec<u64> = copies
        .iter()
        .map(|c| bytes_under(&c.join("extents.v2")))
        .collect();
    println!("held bytes by node: {held:?}");
    // The node holding the most other than the first (the one asked) is lost.
    let lost = (1..3).max_by_key(|&i| held[i]).unwrap();
    let survivor_dir = &copies[3 - lost];
    let before = bytes_under(&survivor_dir.join("extents.v2"));
    drop(nodes[lost].take());
    println!("stopped n{}", lost + 1);
    let addr = nodes[0].as_ref().unwrap().addr();
    let started = Instant::now();
    support::request(addr, "PUT", "/big/_doc/after2", Some(br#"{"text":"z"}"#));
    let mut tries = 0;
    while support::request(addr, "POST", "/big/_refresh", None).text() != ok {
        tries += 1;
        assert!(
            started.elapsed() < Duration::from_secs(600),
            "never re-copied"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    let took = started.elapsed();
    let after = bytes_under(&survivor_dir.join("extents.v2"));
    let copied = after.saturating_sub(before);
    println!(
        "re-copy: published again after {took:?} ({tries} refused refreshes); n{} copied {:.1} MiB ({:.1} MiB/s)",
        4 - lost,
        copied as f64 / 1048576.0,
        copied as f64 / 1048576.0 / took.as_secs_f64(),
    );
}
