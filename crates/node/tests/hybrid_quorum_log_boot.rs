//! docs/specs/hybrid-quorum-log AC-3, AC-4: booted nodes in three zones
//! write a `hybrid` index created with `index.serverless.write_log:
//! quorum` to the quorum write log and none of it to the S3 log, publish
//! its segments to the object store, and a survivor replays a killed
//! writer's acked, unpublished writes from the quorum log.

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
const UUID: &str = "hybrid-quorum-uuid-1";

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

/// The register every node reads at start: the replica and the quorum
/// writer on, zones by the `zone` attribute, short leases. The copy gate
/// stays the cluster's default (off): the index is `hybrid`.
fn seed(root: &Path) {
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
        (
            "serverless.wal.node_log.quorum.replica.enabled",
            Some("true"),
        ),
        ("serverless.wal.node_log.quorum.replica.workers", Some("2")),
        ("serverless.wal.node_log.quorum.enabled", Some("true")),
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

fn bulk(node: &Node, index: &str, id: &str) -> (bool, String) {
    let body = format!("{{\"index\":{{\"_index\":\"{index}\",\"_id\":\"{id}\"}}}}\n{{\"n\":1}}\n");
    let reply = support::request(node.addr(), "POST", "/_bulk", Some(body.as_bytes()));
    let text = reply.text();
    (
        reply.status == 200 && text.contains("\"errors\":false"),
        text,
    )
}

/// Whether any node's S3 log under `root` holds a blob.
fn s3_log_blobs(root: &Path) -> bool {
    fn any_file(dir: &Path) -> bool {
        std::fs::read_dir(dir).is_ok_and(|entries| {
            entries.flatten().any(|e| {
                e.metadata()
                    .is_ok_and(|m| m.is_file() || (m.is_dir() && any_file(&e.path())))
            })
        })
    }
    any_file(&root.join("nodelog"))
}

fn count(node: &Node, index: &str) -> Option<u64> {
    support::request(node.addr(), "POST", &format!("/{index}/_refresh"), None);
    let reply = support::request(node.addr(), "GET", &format!("/{index}/_count"), None);
    (reply.status == 200).then(|| number(&reply.text(), "{", "count"))
}

/// Every file under `dir`.
fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else {
            out.push(path);
        }
    }
    out
}

fn manifest(root: &Path, index: &str, uuid: &str) -> Option<Vec<u8>> {
    let store = FsStore::new(root).unwrap();
    let at = oss_format::ShardRef {
        index,
        uuid,
        shard: 0,
    };
    let key = at.manifest_key("").unwrap();
    let mut buf = vec![0u8; 1 << 16];
    let read = store.read_register(&key, &mut buf).unwrap()?;
    buf.truncate(read.len);
    Some(buf)
}

fn lease_of(root: &Path, node: &str) -> String {
    let path = root
        .join("cluster")
        .join("members")
        .join(format!("lease-{node}"));
    String::from_utf8_lossy(&std::fs::read(path).unwrap_or_default()).into_owned()
}

fn replicas_open(root: &Path, ids: &[&str]) -> bool {
    until(30, || {
        ids.iter()
            .all(|id| lease_of(root, id).contains("\"quorum\":true"))
    })
}

/// The slot of the node whose quorum writer landed a window.
fn writer_of(nodes: &[Option<Node>]) -> usize {
    nodes
        .iter()
        .position(|n| {
            n.as_ref()
                .is_some_and(|n| number(&quorum_stats(n), "\"writer\":{", "landed") > 0)
        })
        .expect("a writer landed a window")
}

/// The uuid of index `name` as its settings report it.
fn uuid_of(node: &Node, name: &str) -> String {
    let text = support::request(node.addr(), "GET", &format!("/{name}/_settings"), None).text();
    let key = "\"uuid\":\"";
    let at = text.find(key).expect("a uuid").saturating_add(key.len());
    text[at..].chars().take_while(|&c| c != '"').collect()
}

// docs/specs/hybrid-quorum-log AC-3
#[test]
fn a_hybrid_index_on_the_quorum_log_acks_there_and_publishes_to_the_object_store() {
    let dir = TempDir::new("hybrid-quorum-log-boot");
    let root = dir.path().join("store");
    std::fs::create_dir_all(&root).unwrap();
    seed(&root);
    let nodes: Vec<Option<Node>> = (1..=3)
        .map(|i| {
            let copies = dir.path().join(format!("copies-{i}"));
            Some(node(&format!("n{i}"), &format!("az{i}"), &root, &copies))
        })
        .collect();
    assert!(replicas_open(&root, &["n1", "n2", "n3"]), "replicas open");
    let first = nodes[0].as_ref().expect("running");
    let body = format!(
        r#"{{"settings":{{"index.serverless.write_log":"quorum","index.refresh_interval":"-1"}},"mappings":{MAPPING}}}"#
    );
    let created = support::request(first.addr(), "PUT", "/fast", Some(body.as_bytes()));
    assert_eq!(created.status, 200, "{}", created.text());
    assert!(
        until(60, || bulk(first, "fast", "1").0),
        "never acked: {}",
        bulk(first, "fast", "1").1
    );
    for id in ["2", "3"] {
        let (acked, text) = bulk(first, "fast", id);
        assert!(acked, "{text}");
    }
    let writer = writer_of(&nodes);
    let held: Vec<u64> = nodes
        .iter()
        .flatten()
        .map(|n| number(&quorum_stats(n), "{", "live_entries"))
        .collect();
    assert!(
        held[writer] > 0 && held.iter().filter(|&&n| n > 0).count() >= 2,
        "the writer's replica and a peer's hold entries: {held:?}"
    );
    assert!(!s3_log_blobs(&root), "the S3 log holds nothing of it");
    // A refresh publishes the segments to the object store, as for any
    // hybrid index.
    assert!(
        until(30, || count(first, "fast") == Some(3)),
        "served: {:?}",
        count(first, "fast")
    );
    let uuid = uuid_of(first, "fast");
    assert!(manifest(&root, "fast", &uuid).is_some(), "published");
    let shard_dir = root.join("segments").join(format!("fast#{uuid}#0"));
    let blobs = |dir: &Path| {
        walk(dir)
            .into_iter()
            .filter(|p| p.file_name().is_some_and(|n| n != "manifest"))
            .count()
    };
    assert!(
        blobs(&shard_dir) + blobs(&root.join("packs")) > 0,
        "segment blobs in the object store"
    );
    assert!(!s3_log_blobs(&root), "nor after the publish");
}

// docs/specs/hybrid-quorum-log AC-4
#[test]
fn a_killed_writers_acked_hybrid_writes_are_replayed_from_the_quorum_log() {
    let dir = TempDir::new("hybrid-quorum-takeover-boot");
    let root = dir.path().join("store");
    std::fs::create_dir_all(&root).unwrap();
    seed(&root);
    {
        let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(&root).unwrap());
        let descriptors = DescriptorStore::new(store, "", DeleteMode::Tombstone).unwrap();
        let mut record = IndexRecord::new("fast", UUID, 1);
        record.settings =
            br#"{"index.serverless.write_log":"quorum","index.refresh_interval":"-1"}"#;
        record.mapping = Some(std::borrow::Cow::Borrowed(MAPPING));
        descriptors
            .create(&record, 1, &mut vec![0u8; 1 << 16])
            .expect("created");
    }
    let start_node = |i: usize, zone: usize| {
        let copies = dir.path().join(format!("copies-{i}"));
        node(&format!("n{i}"), &format!("az{zone}"), &root, &copies)
    };
    let mut nodes: Vec<Option<Node>> = (1..=3).map(|i| Some(start_node(i, i))).collect();
    assert!(replicas_open(&root, &["n1", "n2", "n3"]), "replicas open");
    let first = nodes[0].as_ref().expect("running");
    assert!(until(60, || bulk(first, "fast", "1").0), "never acked");
    // The first write's publish; later writes stay unpublished.
    assert!(
        until(30, || manifest(&root, "fast", UUID).is_some()),
        "the first write's publish"
    );
    let first_commit = manifest(&root, "fast", UUID);
    for id in ["2", "3"] {
        let (acked, text) = bulk(first, "fast", id);
        assert!(acked, "{text}");
    }
    let writer = writer_of(&nodes);
    nodes[writer].take().expect("running").crash();
    assert!(
        manifest(&root, "fast", UUID) == first_commit && !s3_log_blobs(&root),
        "writes 2 and 3 are in the quorum log only"
    );
    let zone = writer.saturating_add(1);
    nodes.push(Some(start_node(4, zone)));
    assert!(replicas_open(&root, &["n4"]), "the new node's replica");
    let survivor = nodes.iter().flatten().next().expect("a survivor");
    assert!(
        until(60, || bulk(survivor, "fast", "4").0),
        "never taken over: {}",
        bulk(survivor, "fast", "4").1
    );
    assert!(
        manifest(&root, "fast", UUID) != first_commit,
        "the replay was published"
    );
    assert!(
        until(30, || count(survivor, "fast") == Some(4)),
        "every acked write is served: {:?}",
        count(survivor, "fast")
    );
}
