//! docs/specs/ebs-plugin-state AC-10, run with `serverless.state.backend`
//! = `group`: a booted node whose plugin registers live on the state group
//! counts a monitor's registration as state operations and keeps fewer
//! files in the bucket than the same node on the blob backend; with an
//! `ebs` index in that bucket, a leader read of it (what a CCR follower
//! does) is refused with `OnNodeDisks`, the 501 case, and a plain index's
//! is not.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: test offsets, counts and deadlines are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]
// A measurement prints what it saw.
#![allow(clippy::print_stdout)]

#[path = "support/mod.rs"]
mod support;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, FsStore};
use oss_node::boot::{Node, start};
use oss_replication::{RemoteError, RemoteStore};
use oss_testkit::TempDir;
use serde_json::{Value, json};

const EBS: &str =
    r#"{"settings":{"index.serverless.storage.mode":"ebs","index.serverless.bucket":"off"}}"#;

fn node(root: &Path, copies: &Path, group: bool) -> Node {
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(root).unwrap());
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    oss_meta::ClusterConfig::new(store, "")
        .unwrap()
        .update(
            &[
                (
                    "cluster.routing.allocation.disk.threshold_enabled",
                    Some("false"),
                ),
                // An `ebs` index is written to the quorum log.
                ("serverless.wal.node_log.quorum.enabled", Some("true")),
                (
                    "serverless.wal.node_log.quorum.replica.enabled",
                    Some("true"),
                ),
            ],
            &mut buf,
        )
        .unwrap();
    let (root, copies) = (root.display().to_string(), copies.display().to_string());
    let lookup = |key: &str| match key {
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".to_owned()),
        "OSS_LOCAL_COPY_DIR" => Some(copies.clone()),
        "OSS_LOCAL_COPY_BYTES" => Some("16777216".to_owned()),
        "OSS_LOCAL_COPY_MAX_EXTENTS" => Some("1000".to_owned()),
        "OSS_JANITOR_EVERY_MS" => Some("200".to_owned()),
        "serverless.state.enabled" if group => Some("true".to_owned()),
        "serverless.state.voters" if group => Some("1=n1".to_owned()),
        "serverless.state.backend" if group => Some("group".to_owned()),
        _ => None,
    };
    let (config, _) = oss_node::boot::persisted::node_config(lookup).expect("valid");
    start(&config).expect("starts")
}

/// The node's state operations that write, on the blob backend and on the
/// group: creates and swaps.
fn writes(node: &Node) -> (u64, u64) {
    let stats = support::request(
        node.addr(),
        "GET",
        "/_nodes/_local/stats/serverless_cost",
        None,
    )
    .text();
    let body: Value = serde_json::from_str(&stats).unwrap();
    let cost = &body["nodes"].as_object().unwrap().values().next().unwrap()["serverless_cost"];
    let sum = |family: &str| {
        ["swap", "create"]
            .iter()
            .map(|k| cost[family][k].as_u64().unwrap())
            .fold(0, u64::saturating_add)
    };
    (sum("state_ops"), sum("state_group_ops"))
}

fn put_until(node: &Node, path: &str, body: &str) -> u16 {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let made = support::request(node.addr(), "PUT", path, Some(body.as_bytes()));
        if made.status == 200 || Instant::now() > deadline {
            return made.status;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Registers a query monitor on `src`; returns the state writes it took, (blob, group),
/// and the files the bucket holds for plugins afterwards.
fn monitor_run(root: &Path, copies: &Path, group: bool) -> ((u64, u64), usize, Node) {
    let node = node(root, copies, group);
    assert_eq!(put_until(&node, "/src", "{}"), 200);
    let before = writes(&node);
    let monitor = json!({
        "type": "monitor", "name": "m", "monitor_type": "query_level_monitor",
        "enabled": true,
        "schedule": {"period": {"interval": 5, "unit": "MINUTES"}},
        "inputs": [{"search": {"indices": ["src"], "query": {"size": 0, "query": {"match_all": {}}}}}],
        "triggers": []
    })
    .to_string();
    let made = support::request(
        node.addr(),
        "POST",
        "/_plugins/_alerting/monitors",
        Some(monitor.as_bytes()),
    );
    assert_eq!(made.status, 201, "{}", made.text());
    let after = writes(&node);
    let taken = (
        after.0.saturating_sub(before.0),
        after.1.saturating_sub(before.1),
    );
    (taken, plugin_files(root), node)
}

/// Files under `root` whose path names a plugin's register or blob.
fn plugin_files(root: &Path) -> usize {
    fn walk(root: &Path, dir: &Path, found: &mut usize) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, found);
            } else {
                // The key under the bucket: the temp directory's own name must not count.
                let name = path
                    .strip_prefix(root)
                    .unwrap()
                    .display()
                    .to_string()
                    .to_lowercase();
                if ["alert", "monitor", "schedule", "plugin"]
                    .iter()
                    .any(|m| name.contains(m))
                {
                    *found += 1;
                }
            }
        }
    }
    let mut found = 0;
    walk(root, root, &mut found);
    found
}

// docs/specs/ebs-plugin-state AC-10
#[test]
fn plugin_registers_on_the_group_leave_the_bucket_and_an_ebs_leader_is_refused() {
    let blob = TempDir::new("plugin-state-blob");
    let (blob_taken, blob_files, blob_node) = monitor_run(
        &blob.path().join("store"),
        &blob.path().join("copies"),
        false,
    );
    drop(blob_node);
    let group = TempDir::new("plugin-state-group");
    let root = group.path().join("store");
    let (taken, files, node) = monitor_run(&root, &group.path().join("copies"), true);
    println!(
        "AC-10: a monitor took (blob, group) state writes {blob_taken:?} and {blob_files} plugin \
         files in the bucket on the blob backend, {taken:?} and {files} on the group"
    );
    assert!(blob_taken.0 >= 2 && blob_taken.1 == 0, "{blob_taken:?}");
    assert!(taken.1 >= 2 && taken.0 == 0, "{taken:?}");
    assert!(
        files < blob_files,
        "plugin files in the bucket: group {files}, blob {blob_files}"
    );

    // A leader read of an `ebs` index is refused; a plain index's is not.
    let on = r#"{"persistent":{"serverless.storage.ebs.enabled":true}}"#;
    let set = support::request(
        node.addr(),
        "PUT",
        "/_cluster/settings",
        Some(on.as_bytes()),
    );
    assert_eq!(set.status, 200, "{}", set.text());
    assert_eq!(put_until(&node, "/logs", EBS), 200);
    let leader = RemoteStore::new(
        Arc::new(FsStore::new(&root).unwrap()) as Arc<dyn BlobStore>,
        "",
    )
    .unwrap();
    assert!(
        matches!(
            leader.index_descriptor("logs"),
            Err(RemoteError::OnNodeDisks)
        ),
        "an ebs leader is refused"
    );
    assert!(
        leader.index_descriptor("src").is_ok(),
        "a plain leader is read"
    );
}
