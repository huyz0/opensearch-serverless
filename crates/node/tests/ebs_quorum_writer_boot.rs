//! docs/specs/ebs-quorum-writer AC-8, AC-9: booted nodes write the shards
//! of an `ebs` index to the quorum write log, on the writer's replica and
//! its peers' in two other zones, and none of it to the S3 log; with one
//! peer stopped writes still ack, with both they fail. With the quorum log
//! off a node reads no ensemble register and its lease names no replica.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
#![allow(clippy::disallowed_methods)]

#[path = "support/mod.rs"]
mod support;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, FsStore};
use oss_format::IndexRecord;
use oss_meta::{DeleteMode, DescriptorStore};
use oss_node::boot::{Node, start};
use oss_testkit::TempDir;

const MAPPING: &str = r#"{"properties":{"n":{"type":"integer"}}}"#;

fn node(id: &str, zone: &str, root: &Path, copies: &Path) -> Node {
    let (root, copies) = (root.display().to_string(), copies.display().to_string());
    let lookup = |key: &str| {
        Some(
            match key {
                "OSS_NODE_ID" => id,
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => &root,
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                "OSS_LOCAL_COPY_DIR" => &copies,
                "OSS_LOCAL_COPY_BYTES" => "16777216",
                "OSS_LOCAL_COPY_MAX_EXTENTS" => "1000",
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

/// The register every node reads at start: the replica on, the writer
/// side `writes`, zones by the `zone` attribute, short leases.
fn seed(root: &Path, writes: &str) {
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(root).unwrap());
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    let pairs = [
        (
            "cluster.routing.allocation.disk.threshold_enabled",
            Some("false"),
        ),
        (
            "cluster.routing.allocation.awareness.attributes",
            Some("zone"),
        ),
        ("serverless.lease.ttl_millis", Some("3000")),
        ("serverless.copies.holder.enabled", Some("true")),
        (
            "serverless.wal.node_log.quorum.replica.enabled",
            Some("true"),
        ),
        ("serverless.wal.node_log.quorum.replica.workers", Some("2")),
        ("serverless.wal.node_log.quorum.enabled", Some(writes)),
        (
            "serverless.wal.node_log.quorum.ack_timeout_millis",
            Some("1000"),
        ),
    ];
    oss_meta::ClusterConfig::new(store, "")
        .unwrap()
        .update(&pairs, &mut buf)
        .unwrap();
}

/// Asks `what` until it answers true, for at most `secs` seconds.
fn until(secs: u64, mut what: impl FnMut() -> bool) -> bool {
    let end = Instant::now()
        .checked_add(Duration::from_secs(secs))
        .expect("a near instant");
    loop {
        if what() {
            return true;
        }
        if Instant::now() > end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The node's `serverless_quorum_log` stats section, as text.
fn quorum_stats(node: &Node) -> String {
    support::request(
        node.addr(),
        "GET",
        "/_nodes/_local/stats/serverless_quorum_log",
        None,
    )
    .text()
}

/// The number after `"<field>":` following `after` in `text`, or 0.
fn number(text: &str, after: &str, field: &str) -> u64 {
    let Some(at) = text.find(after) else {
        return 0;
    };
    let rest = &text[at..];
    let key = format!("\"{field}\":");
    let Some(f) = rest.find(&key) else {
        return 0;
    };
    rest[f.saturating_add(key.len())..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .unwrap_or(0)
}

/// Seeds index `name` in the `ebs` storage mode: a create through the API
/// answers 501 until the mode is lifted.
fn seed_ebs(root: &Path, name: &str) {
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(root).unwrap());
    let descriptors = DescriptorStore::new(store, "", DeleteMode::Tombstone).unwrap();
    let mut record = IndexRecord::new(name, "ebs-uuid-1", 1);
    record.settings = br#"{"index.serverless.storage.mode":"ebs"}"#;
    record.mapping = Some(std::borrow::Cow::Borrowed(MAPPING));
    descriptors
        .create(&record, 1, &mut vec![0u8; 1 << 16])
        .expect("created");
}

/// Writes document `id` through `node`'s bulk API: whether it was acked.
fn bulk(node: &Node, index: &str, id: &str) -> (bool, String) {
    let body = format!("{{\"index\":{{\"_index\":\"{index}\",\"_id\":\"{id}\"}}}}\n{{\"n\":1}}\n");
    let reply = support::request(node.addr(), "POST", "/_bulk", Some(body.as_bytes()));
    let text = reply.text();
    (
        reply.status == 200 && text.contains("\"errors\":false"),
        text,
    )
}

/// Whether the S3 log of `node` under `root` holds any blob.
fn s3_log_blobs(root: &Path, node: &str) -> bool {
    fn any_file(dir: &Path) -> bool {
        std::fs::read_dir(dir).is_ok_and(|entries| {
            entries.flatten().any(|e| {
                e.metadata()
                    .is_ok_and(|m| m.is_file() || (m.is_dir() && any_file(&e.path())))
            })
        })
    }
    any_file(&root.join("nodelog").join(node))
}

// docs/specs/ebs-quorum-writer AC-8
#[test]
fn an_ebs_bulk_lands_on_the_writers_replica_and_a_peer_and_never_on_s3() {
    let dir = TempDir::new("ebs-quorum-writer-boot");
    let root = dir.path().join("store");
    std::fs::create_dir_all(&root).unwrap();
    seed(&root, "true");
    seed_ebs(&root, "durable");
    let mut nodes: Vec<Option<Node>> = (1..=3)
        .map(|i| {
            let copies = dir.path().join(format!("copies-{i}"));
            Some(node(&format!("n{i}"), &format!("az{i}"), &root, &copies))
        })
        .collect();
    let first = nodes[0].as_ref().expect("running");
    // Peers are picked once every replica opened and its lease says so.
    assert!(
        until(30, || (1..=3).all(
            |i| lease_of(&root, &format!("n{i}")).contains("\"quorum\":true")
        )),
        "every lease names its open replica: {}",
        lease_of(&root, "n1")
    );
    assert!(
        until(60, || bulk(first, "durable", "1").0),
        "never acked: {} / {:?}",
        bulk(first, "durable", "1").1,
        nodes.iter().flatten().map(quorum_stats).collect::<Vec<_>>()
    );
    let writer = nodes
        .iter()
        .position(|n| {
            n.as_ref()
                .is_some_and(|n| number(&quorum_stats(n), "\"writer\":{", "landed") > 0)
        })
        .expect("a writer landed a window");
    let id = format!("n{}", writer.saturating_add(1));
    let held: Vec<u64> = nodes
        .iter()
        .flatten()
        .map(|n| number(&quorum_stats(n), "{", "live_entries"))
        .collect();
    assert!(
        held[writer] > 0 && held.iter().filter(|&&n| n > 0).count() >= 2,
        "the writer's replica and a peer's hold entries: {held:?}"
    );
    assert!(!s3_log_blobs(&root, &id), "the S3 log holds nothing of it");
    // One peer stopped: the other still makes the quorum.
    let peers: Vec<usize> = (0..3).filter(|&i| i != writer).collect();
    drop(nodes[peers[0]].take());
    let w = nodes[writer].as_ref().expect("running");
    let (acked, text) = bulk(w, "durable", "2");
    assert!(acked, "{text}");
    // Both stopped: no quorum, the write fails.
    drop(nodes[peers[1]].take());
    let w = nodes[writer].as_ref().expect("running");
    let (acked, text) = bulk(w, "durable", "3");
    assert!(!acked, "{text}");
    assert!(!s3_log_blobs(&root, &id), "nor after the failure");
}

// docs/specs/ebs-quorum-writer AC-9
#[test]
fn with_the_quorum_log_off_a_node_reads_no_ensemble_and_names_no_replica() {
    let dir = TempDir::new("ebs-quorum-writer-off");
    let root = dir.path().join("store");
    std::fs::create_dir_all(&root).unwrap();
    seed(&root, "false");
    // n1 runs a replica and writes no quorum log; n2 runs neither.
    let n1 = node("n1", "az1", &root, &dir.path().join("copies-1"));
    let lookup_root = root.display().to_string();
    let lookup = |key: &str| {
        Some(
            match key {
                "OSS_NODE_ID" => "n2",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => &lookup_root,
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                "OSS_CLUSTER_SETTINGS_POLL_MS" => "100",
                "OSS_NODE_ATTR_ZONE" => "az2",
                _ => return None,
            }
            .to_owned(),
        )
    };
    let (config, _) = oss_node::boot::persisted::node_config(lookup).expect("valid");
    let n2 = start(&config).expect("starts");
    assert_eq!(
        support::request(n1.addr(), "PUT", "/plain", None).status,
        200
    );
    let (acked, text) = bulk(&n1, "plain", "1");
    assert!(acked, "{text}");
    // An ebs index is refused by a writer that writes no quorum log, and
    // opens no ensemble for it.
    seed_ebs(&root, "durable");
    let (acked, text) = bulk(&n1, "durable", "1");
    assert!(!acked, "{text}");
    assert!(text.contains("quorum write log"), "{text}");
    assert!(
        ["n1", "n2"].into_iter().any(|n| s3_log_blobs(&root, n)),
        "the hybrid write is in an S3 log"
    );
    for (id, node) in [("n1", &n1), ("n2", &n2)] {
        let ensemble = root.join("cluster").join("log-ensembles").join(id);
        assert!(!ensemble.exists(), "no ensemble register for {id}");
        let stats = quorum_stats(node);
        assert!(!stats.contains("\"writer\""), "{stats}");
    }
    let lease = lease_of(&root, "n2");
    assert!(lease.contains("\"node_id\":\"n2\""), "{lease}");
    assert!(
        !lease.contains("\"quorum\""),
        "no replica, no flag: {lease}"
    );
}

/// The lease node `node` last wrote, as text.
fn lease_of(root: &Path, node: &str) -> String {
    let path = root
        .join("cluster")
        .join("members")
        .join(format!("lease-{node}"));
    String::from_utf8_lossy(&std::fs::read(path).unwrap_or_default()).into_owned()
}
