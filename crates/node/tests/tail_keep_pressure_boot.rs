//! docs/specs/tail-keep-pressure AC-6: on a booted node the pressure switch
//! is read from the cluster register, a shard whose kept tail passes three
//! quarters of the keep's bytes has its register written before the keep
//! drops anything, and `serverless_tail` counts it.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
#![allow(clippy::disallowed_methods)]
// ARITH: a booted test's sizes and counts are small; an overflow panics it.
#![allow(clippy::arithmetic_side_effects)]

#[path = "support/mod.rs"]
mod support;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, FsStore};
use oss_node::boot::{Node, start};
use oss_testkit::TempDir;

/// Three quarters of the bytes a shard's keep holds before it drops.
const PRESSED_BYTES: u64 = 12 << 20;

fn node(root: &Path) -> Node {
    let root = root.display().to_string();
    let lookup = |key: &str| {
        Some(
            match key {
                "OSS_NODE_ID" => "n0",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => &root,
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                "OSS_CLUSTER_SETTINGS_POLL_MS" => "100",
                _ => return None,
            }
            .to_owned(),
        )
    };
    let (config, _) = oss_node::boot::persisted::node_config(lookup).expect("valid");
    start(&config).expect("starts")
}

/// The default checkpoint age (a minute) and the pressure switch at `on`.
fn seed(root: &Path, on: &str) {
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(root).unwrap());
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    let pairs = [
        (
            "cluster.routing.allocation.disk.threshold_enabled",
            Some("false"),
        ),
        ("serverless.wal.node_log.commits.pressure_flush", Some(on)),
    ];
    oss_meta::ClusterConfig::new(store, "")
        .unwrap()
        .update(&pairs, &mut buf)
        .unwrap();
}

fn until(secs: u64, mut what: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if what() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    what()
}

/// The number after `"<field>":` in the `serverless_tail` section.
fn tail(node: &Node, field: &str) -> u64 {
    let text = support::request(
        node.addr(),
        "GET",
        "/_nodes/_local/stats/serverless_tail",
        None,
    )
    .text();
    let key = format!("\"{field}\":");
    let at = text
        .find(&key)
        .unwrap_or_else(|| panic!("no {field}: {text}"));
    text[at + key.len()..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .unwrap_or_else(|_| panic!("{field} not a number: {text}"))
}

fn bulk(node: &Node, first: u64, n: u64, size: usize) {
    let text = "x".repeat(size);
    let mut body = String::new();
    for id in first..first + n {
        body.push_str(&format!(
            "{{\"index\":{{\"_index\":\"pressed\",\"_id\":\"{id}\"}}}}\n{{\"text\":\"{text}\"}}\n"
        ));
    }
    let reply = support::request(node.addr(), "POST", "/_bulk", Some(body.as_bytes()));
    assert!(
        reply.status == 200 && reply.text().contains("\"errors\":false"),
        "{}",
        reply.text()
    );
}

/// About 19.5 MiB in bulks of 1 MiB, one every half second: past the 16 MiB
/// keep, at a pace a pass a second keeps up with.
fn write_past_the_bound(node: &Node) {
    let created = support::request(
        node.addr(),
        "PUT",
        "/pressed",
        Some(br#"{"settings":{"number_of_shards":1,"refresh_interval":"1s"}}"#),
    );
    assert_eq!(created.status, 200, "{}", created.text());
    for b in 0..20 {
        bulk(node, b * 256, 256, 4_000);
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[test]
fn a_node_with_the_switch_on_writes_a_pressed_shard_before_its_keep_drops() {
    let dir = TempDir::new("tail-keep-pressure-on");
    seed(dir.path(), "true");
    let n = node(dir.path());
    write_past_the_bound(&n);
    assert!(
        until(10, || tail(&n, "pressure_flushes")
            + tail(&n, "pressure_publishes")
            > 0),
        "a pressed shard was written early: flushes {} publishes {}",
        tail(&n, "pressure_flushes"),
        tail(&n, "pressure_publishes")
    );
    assert!(until(10, || tail(&n, "bytes") <= PRESSED_BYTES));
    assert_eq!(tail(&n, "dropped"), 0);
    assert!(tail(&n, "high_bytes") > PRESSED_BYTES, "it was pressed");
}

#[test]
fn a_node_with_the_switch_off_keeps_the_tail_until_its_checkpoint() {
    let dir = TempDir::new("tail-keep-pressure-off");
    seed(dir.path(), "false");
    let n = node(dir.path());
    write_past_the_bound(&n);
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(
        tail(&n, "pressure_flushes") + tail(&n, "pressure_publishes"),
        0
    );
    assert!(tail(&n, "bytes") > PRESSED_BYTES, "nothing written early");
    assert!(tail(&n, "dropped") > 0, "the keep dropped past its bound");
}
