//! docs/specs/ebs-quorum-roll AC-2 booted: a writer whose quorum log peer
//! is killed rolls its epoch to a set without it once
//! `serverless.wal.node_log.quorum.roll_after_seconds` has passed, and
//! acks every write meanwhile; when the writer is killed after the roll, a
//! survivor replays every acked write of both epochs and serves them.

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

/// The register every node reads at start: replicas and the writer side
/// on, zones by the `zone` attribute, short leases, rolls after a second.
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
        ("serverless.copies.holder.enabled", Some("true")),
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
        (
            "serverless.wal.node_log.quorum.roll_after_seconds",
            Some("1"),
        ),
        // Off so that both epochs' writes stay in the quorum log only and
        // the successor must replay them; publishing after a roll is held
        // by tests/roles/writer_ebs_roll.rs.
        (
            "serverless.wal.node_log.quorum.publish_on_roll",
            Some("false"),
        ),
    ];
    oss_meta::ClusterConfig::new(store, "")
        .unwrap()
        .update(&pairs, &mut buf)
        .unwrap();
}

/// Index `name` in the `ebs` storage mode, never published by age.
fn seed_ebs(root: &Path, name: &str) {
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(root).unwrap());
    let descriptors = DescriptorStore::new(store, "", DeleteMode::Tombstone).unwrap();
    let mut record = IndexRecord::new(name, "ebs-uuid-1", 1);
    // Three copies: the peer killed below may be one of the commit's
    // holders, and its successor opens only from a node still holding it.
    record.settings = br#"{"index.serverless.storage.mode":"ebs","index.refresh_interval":"-1","index.serverless.copies.min":"3"}"#;
    record.mapping = Some(std::borrow::Cow::Borrowed(MAPPING));
    descriptors
        .create(&record, 1, &mut vec![0u8; 1 << 16])
        .expect("created");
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

/// Writes document `id` through `node`'s bulk API: whether it was acked.
fn bulk(node: &Node, index: &str, id: &str) -> bool {
    let body = format!("{{\"index\":{{\"_index\":\"{index}\",\"_id\":\"{id}\"}}}}\n{{\"n\":1}}\n");
    let reply = support::request(node.addr(), "POST", "/_bulk", Some(body.as_bytes()));
    reply.status == 200 && reply.text().contains("\"errors\":false")
}

fn count(node: &Node, index: &str) -> Option<u64> {
    support::request(node.addr(), "POST", &format!("/{index}/_refresh"), None);
    let reply = support::request(node.addr(), "GET", &format!("/{index}/_count"), None);
    (reply.status == 200).then(|| number(&reply.text(), "{", "count"))
}

fn lease_of(root: &Path, node: &str) -> String {
    let path = root
        .join("cluster")
        .join("members")
        .join(format!("lease-{node}"));
    String::from_utf8_lossy(&std::fs::read(path).unwrap_or_default()).into_owned()
}

/// The commit shard 0 of `index` (uuid `uuid`) last published, as bytes.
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

/// The states of `writer`'s epochs in its register, oldest first.
fn states_of(root: &Path, writer: &str) -> Vec<oss_format::EnsembleState> {
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(root).unwrap());
    let state = oss_blob::state::BlobState::new(store);
    let read = oss_cluster::log_ensemble::Ensembles::new(&state, "", writer)
        .unwrap()
        .read()
        .unwrap();
    read.ensemble.epochs.iter().map(|e| e.state).collect()
}

/// The peers (node ids) of `writer`'s newest epoch in its register.
fn peers_of(root: &Path, writer: &str) -> Vec<String> {
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(root).unwrap());
    let state = oss_blob::state::BlobState::new(store);
    let read = oss_cluster::log_ensemble::Ensembles::new(&state, "", writer)
        .unwrap()
        .read()
        .unwrap();
    let epoch = read.ensemble.epochs.last().expect("an epoch");
    epoch
        .fragments
        .first()
        .expect("a fragment")
        .replicas
        .iter()
        .map(|r| r.node_id.clone())
        .filter(|n| n != writer)
        .collect()
}

#[test]
fn a_writer_rolls_past_a_killed_peer_and_its_successor_replays_both_epochs() {
    let dir = TempDir::new("ebs-quorum-roll-boot");
    let root = dir.path().join("store");
    std::fs::create_dir_all(&root).unwrap();
    seed(&root);
    seed_ebs(&root, "durable");
    // Zone 1 has one node, zones 2 and 3 two each: whichever node writes,
    // one of its peers has another node in its zone to replace it.
    let zones = [1usize, 2, 3, 2, 3];
    let start_node = |i: usize, zone: usize| {
        let copies = dir.path().join(format!("copies-{i}"));
        node(&format!("n{i}"), &format!("az{zone}"), &root, &copies)
    };
    let mut nodes: Vec<Option<Node>> = zones
        .iter()
        .enumerate()
        .map(|(i, z)| Some(start_node(i.saturating_add(1), *z)))
        .collect();
    assert!(
        until(30, || (1..=zones.len()).all(|i| lease_of(
            &root,
            &format!("n{i}")
        )
        .contains("\"quorum\":true"))),
        "every lease names its open replica"
    );
    let first = nodes[0].as_ref().expect("running");
    assert!(until(60, || bulk(first, "durable", "0")), "never acked");
    // A writer publishes a shard once after its first write; writes past
    // that one stay unpublished (refresh_interval -1).
    assert!(
        until(30, || manifest(&root, "durable", "ebs-uuid-1").is_some()),
        "the first write's publish"
    );
    let first_commit = manifest(&root, "durable", "ebs-uuid-1");
    let writer = nodes
        .iter()
        .position(|n| {
            n.as_ref()
                .is_some_and(|n| number(&quorum_stats(n), "\"writer\":{", "landed") > 0)
        })
        .expect("a writer landed a window");
    let writer_id = format!("n{}", writer.saturating_add(1));
    let zone_of = |id: &str| -> usize {
        let i: usize = id.trim_start_matches('n').parse().unwrap();
        zones[i.saturating_sub(1)]
    };
    let peers = peers_of(&root, &writer_id);
    let failing = peers
        .iter()
        .find(|p| zone_of(p) != 1)
        .expect("a peer in a zone of two")
        .clone();
    let failing_at: usize = failing.trim_start_matches('n').parse().unwrap();
    nodes[failing_at.saturating_sub(1)]
        .take()
        .expect("running")
        .crash();
    // Every write acks while the writer runs on two copies and rolls, and
    // a few more after the roll open the next epoch.
    let mut acked = 1u64;
    let mut after_roll = 0u32;
    let end = Instant::now().checked_add(Duration::from_secs(60)).unwrap();
    while Instant::now() < end && after_roll < 5 {
        let w = nodes[writer].as_ref().expect("running");
        assert!(bulk(w, "durable", &acked.to_string()), "write {acked}");
        acked = acked.saturating_add(1);
        if after_roll > 0 || number(&quorum_stats(w), "\"writer\":{", "rolled") > 0 {
            after_roll = after_roll.saturating_add(1);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let rolled = after_roll > 0;
    assert!(
        rolled,
        "{}",
        quorum_stats(nodes[writer].as_ref().expect("running"))
    );
    let now_peers = peers_of(&root, &writer_id);
    // With three zones, the replacement can only be in the failing peer's:
    // the writer's and the remaining peer's are excluded.
    assert!(
        !now_peers.contains(&failing) && now_peers.iter().any(|p| zone_of(p) == zone_of(&failing)),
        "the new epoch's peers {now_peers:?} replace {failing} within its zone"
    );
    let states = states_of(&root, &writer_id);
    assert!(
        states.len() >= 2
            && matches!(
                states.get(states.len().saturating_sub(2)),
                Some(oss_format::EnsembleState::Closed(Some(_)))
            )
            && states.last() == Some(&oss_format::EnsembleState::Open),
        "the rolled epoch closed with entries, the next open: {states:?}"
    );
    // The writer dies; a new node takes its zone so three zones hold
    // replicas, and a survivor takes the shard over at its next write.
    nodes[writer].take().expect("running").crash();
    assert!(
        manifest(&root, "durable", "ebs-uuid-1") == first_commit
            && !s3_log_blobs(&root, &writer_id),
        "nothing published since the first write nor in an S3 log: both epochs' writes are in \
         the quorum log only"
    );
    nodes.push(Some(start_node(
        zones.len().saturating_add(1),
        zones[writer],
    )));
    let fresh = format!("n{}", zones.len().saturating_add(1));
    assert!(
        until(30, || lease_of(&root, &fresh).contains("\"quorum\":true")),
        "the new node's replica is open"
    );
    let survivor = nodes.iter().flatten().next().expect("a survivor");
    assert!(
        until(60, || bulk(survivor, "durable", "last")),
        "never taken over"
    );
    assert!(
        manifest(&root, "durable", "ebs-uuid-1") != first_commit,
        "the replay was published"
    );
    assert!(
        until(30, || count(survivor, "durable")
            == Some(acked.saturating_add(1))),
        "every acked write is served: {:?} of {}",
        count(survivor, "durable"),
        acked.saturating_add(1)
    );
}
