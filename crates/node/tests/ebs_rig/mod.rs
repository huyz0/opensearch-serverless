//! A fleet of nodes in three zones holding `ebs` indices over one file
//! store, shared by the zone-loss and plugin-state boot tests: the switch
//! on, holders confirming copies, the quorum log on, every node's local
//! copies in a directory of its own so a node can be killed and started
//! again over the same disk.

// ARITH: test offsets, counts and deadlines are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::state::BlobState;
use oss_blob::{BlobStore, FsStore};
use oss_cluster::holdings::Holdings;
use oss_cluster::holdings::pending::PendingRepairs;
use oss_node::boot::{Node, start};
use oss_testkit::TempDir;

use crate::support;

/// Settings of an `ebs` index in the object store's bucket of its own.
pub const EBS: &str =
    r#"{"settings":{"index.serverless.storage.mode":"ebs","index.serverless.bucket":"off"}}"#;

/// Node `id` in `zone` of a fleet whose holders confirm copies; started
/// again over the same `root` it takes its local copies back.
pub fn zoned(store: &Arc<dyn BlobStore>, root: &Path, id: &str, zone: &str) -> Node {
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    oss_meta::ClusterConfig::new(Arc::clone(store), "")
        .unwrap()
        .update(
            &[
                (
                    "cluster.routing.allocation.disk.threshold_enabled",
                    Some("false"),
                ),
                (
                    "cluster.routing.allocation.awareness.attributes",
                    Some("zone"),
                ),
                (
                    "cluster.routing.allocation.unassigned.node_left.delayed_timeout",
                    Some("1s"),
                ),
                ("serverless.lease.ttl_millis", Some("3000")),
                ("serverless.copies.holder.enabled", Some("true")),
                ("serverless.copies.confirm_timeout_millis", Some("2000")),
                ("serverless.wal.node_log.quorum.replica.workers", Some("2")),
                (
                    "serverless.wal.node_log.quorum.ack_timeout_millis",
                    Some("1000"),
                ),
                ("serverless.wal.node_log.quorum.enabled", Some("true")),
                (
                    "serverless.wal.node_log.quorum.replica.enabled",
                    Some("true"),
                ),
            ],
            &mut buf,
        )
        .unwrap();
    let copies = root.join(format!("copies-{id}")).display().to_string();
    let root = root.join("store").display().to_string();
    let lookup = |key: &str| match key {
        "OSS_LOCAL_COPY_DIR" => Some(copies.clone()),
        "OSS_LOCAL_COPY_BYTES" => Some("16777216".to_owned()),
        "OSS_LOCAL_COPY_MAX_EXTENTS" => Some("1000".to_owned()),
        "OSS_NODE_ID" => Some(id.to_owned()),
        "OSS_NODE_ATTR_ZONE" => Some(zone.to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".to_owned()),
        "OSS_CLUSTER_SETTINGS_POLL_MS" => Some("100".to_owned()),
        "OSS_JANITOR_EVERY_MS" => Some("200".to_owned()),
        "OSS_DRAIN_SETTLE_MS" => Some("500".to_owned()),
        _ => None,
    };
    let (config, _) = oss_node::boot::persisted::node_config(lookup).expect("valid");
    start(&config).expect("starts")
}

/// Whether `check` holds within `secs` seconds, asked every 200 ms.
pub fn until(secs: u64, mut check: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        if check() {
            return true;
        }
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// The `serverless_copies` stats of `node`.
pub fn stats(node: &Node) -> String {
    support::request(
        node.addr(),
        "GET",
        "/_nodes/_local/stats/serverless_copies",
        None,
    )
    .text()
}

/// The number after the first `"key":` in `text`.
pub fn count(text: &str, key: &str) -> Option<u64> {
    let at = text.find(&format!("\"{key}\":"))? + key.len() + 3;
    text[at..]
        .split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

fn state(root: &Path) -> BlobState {
    BlobState::new(Arc::new(FsStore::new(root).unwrap()))
}

/// The shards node `node`'s holdings record names.
pub fn recorded(root: &Path, node: &str) -> Vec<String> {
    let mut found = Vec::new();
    Holdings::read(&state(root), "", node, &mut |s| found.push(s.to_owned())).unwrap();
    found
}

/// The nodes the pending repairs register names.
pub fn pending(root: &Path) -> Vec<String> {
    let (_, entries) = PendingRepairs::new(&state(root), "")
        .unwrap()
        .read()
        .unwrap();
    entries.into_iter().map(|e| e.node_id).collect()
}

/// Removes every segment blob of index `index` from the store at `root`;
/// how many were removed.
pub fn drop_segment_blobs(root: &Path, index: &str) -> usize {
    let mut dropped = 0;
    for shard in std::fs::read_dir(root.join("segments")).unwrap().flatten() {
        let name = shard.file_name().to_string_lossy().into_owned();
        if !name.starts_with(&format!("{index}#")) {
            continue;
        }
        for entry in std::fs::read_dir(shard.path()).unwrap().flatten() {
            // Term directories hold the blobs; the commit register is a file.
            if entry.file_type().unwrap().is_dir() {
                dropped += std::fs::read_dir(entry.path()).unwrap().count();
                std::fs::remove_dir_all(entry.path()).unwrap();
            }
        }
    }
    dropped
}

/// A fleet holding the `ebs` index `kept` whose published segment blobs
/// are gone from the object store.
pub struct Fleet {
    pub dir: TempDir,
    pub root: PathBuf,
    pub store: Arc<dyn BlobStore>,
    pub nodes: Vec<Option<Node>>,
    pub uuid: String,
    /// The shard's writer and a node holding it besides.
    pub writer: usize,
    pub holder: usize,
}

impl Fleet {
    /// The node's id and zone: `n1` in `az1`, `n2` in `az2`, `n3` in `az3`,
    /// `n4` in `az1` again.
    pub fn name(i: usize) -> (String, String) {
        (format!("n{}", i + 1), format!("az{}", i % 3 + 1))
    }

    /// The zone of node `i`.
    pub fn zone(i: usize) -> usize {
        i % 3
    }

    /// Starts node `i` again over its own disk.
    pub fn restart(&mut self, i: usize) {
        let (id, zone) = Self::name(i);
        self.nodes[i] = Some(zoned(&self.store, self.dir.path(), &id, &zone));
    }

    /// The running nodes.
    pub fn live(&self) -> Vec<&Node> {
        self.nodes.iter().flatten().collect()
    }

    /// Every running node's copies stats, one a line.
    pub fn all_stats(&self) -> String {
        self.live()
            .iter()
            .map(|n| stats(n))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// `fleet` nodes over three zones, the switch on, one document written to
/// a one-shard `ebs` index and published to a holder besides its writer,
/// then every segment blob of it deleted from the object store.
pub fn ebs_fleet(fleet: usize) -> Fleet {
    let dir = TempDir::new("ebs-zone");
    let root = dir.path().join("store");
    std::fs::create_dir_all(&root).unwrap();
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(&root).unwrap());
    let nodes: Vec<Option<Node>> = (0..fleet)
        .map(|i| {
            let (id, zone) = Fleet::name(i);
            Some(zoned(&store, dir.path(), &id, &zone))
        })
        .collect();
    let first = nodes[0].as_ref().expect("running");
    let on = r#"{"persistent":{"serverless.storage.ebs.enabled":true}}"#;
    let set = support::request(
        first.addr(),
        "PUT",
        "/_cluster/settings",
        Some(on.as_bytes()),
    );
    assert_eq!(set.status, 200, "{}", set.text());
    assert!(
        until(30, || support::request(
            first.addr(),
            "PUT",
            "/kept",
            Some(EBS.as_bytes())
        )
        .status
            == 200),
        "created"
    );
    let doc = br#"{"n":1}"#;
    assert!(
        until(60, || {
            let put = support::request(first.addr(), "PUT", "/kept/_doc/1", Some(doc));
            (200..300).contains(&put.status)
        }),
        "never written"
    );
    let got = support::request(first.addr(), "GET", "/kept/_settings", None).text();
    let at = got.find(r#""uuid":""#).expect("uuid") + 8;
    let uuid = got[at..].split('"').next().expect("closed").to_owned();
    // The writer kept its own copy and another node holds the commit.
    let (mut writer, mut holder) = (None, None);
    assert!(
        until(60, || {
            let _ = support::request(first.addr(), "POST", "/kept/_refresh", None);
            let all: Vec<String> = nodes.iter().flatten().map(stats).collect();
            writer = all
                .iter()
                .position(|s| count(s, "own_kept").is_some_and(|n| n > 0));
            holder = (0..fleet).find(|&i| {
                Some(i) != writer
                    && recorded(&root, &format!("n{}", i + 1))
                        .iter()
                        .any(|l| l.starts_with(&uuid))
            });
            writer.is_some() && holder.is_some()
        }),
        "no writer kept and no other node holds: {:?}",
        nodes.iter().flatten().map(stats).collect::<Vec<_>>()
    );
    let (writer, holder) = (writer.expect("a writer"), holder.expect("a holder"));
    assert!(
        drop_segment_blobs(&root, "kept") > 0,
        "segment blobs in the bucket"
    );
    Fleet {
        dir,
        root,
        store,
        nodes,
        uuid,
        writer,
        holder,
    }
}
