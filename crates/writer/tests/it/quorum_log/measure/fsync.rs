//! Measurement 5 of docs/specs/ebs-quorum-measure: replica fsyncs and
//! IOPS. Three nodes in three zones, each writing at one of measurement
//! 1's loads and each a peer of the other two, one journal each, all in
//! this process; per node: groups (one write and fsync each) a second,
//! entries a group, journal bytes a second, at window 0 and 250 us.
//! Sandbox disk latency says nothing about EBS: counts are reported, not
//! latencies. Ignored: run by hand in release, numbers provisional.
//!
//! `cargo test --release -p oss-writer --test it
//! quorum_log::measure::fsync -- --ignored --nocapture`, with
//! `QUORUM_MEASURE_{SECS,WINDOW_US,WRITERS,RECORD_BYTES,THINK_US}` to narrow.

use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use oss_blob::{BlobStore, MemState, StateStore};
use oss_quorum_log::{Disk, DiskFile, FsDisk, QuorumReplica};
use oss_testkit::TempDir;
use oss_writer::log::NodeLogCommitter;
use oss_writer::log::quorum::{Candidate, LogPeer, QuorumConfig, QuorumLog};

use super::super::rig::*;
use super::{drive, list, secs};
use crate::common::committer::{Admission, rec, shard, window};
use crate::common::emulated;

/// The nodes and their zones.
const NODES: [(&str, &str); 3] = [("n1", "a"), ("n2", "b"), ("n3", "c")];

/// The peers' round trip.
const RTT: Duration = Duration::from_millis(2);

/// The largest I/O EBS counts as one operation on an SSD volume (gp3,
/// io2): 256 KiB. Assumed: each journal write is sequential and merged, so
/// it counts as its bytes over this, rounded up; its fsync counts as none.
const EBS_IO_BYTES: u64 = 256 << 10;

/// Bytes appended, EBS operations they make by the rule above, and fsyncs
/// made through a disk.
#[derive(Default)]
struct Counts {
    bytes: AtomicU64,
    ios: AtomicU64,
    syncs: AtomicU64,
}

struct Counting {
    inner: FsDisk,
    counts: Arc<Counts>,
}

struct CountingFile {
    inner: Arc<dyn DiskFile>,
    counts: Arc<Counts>,
}

impl Disk for Counting {
    fn names(&self) -> io::Result<Vec<String>> {
        self.inner.names()
    }

    fn open(&self, name: &str, create: bool) -> io::Result<Arc<dyn DiskFile>> {
        Ok(Arc::new(CountingFile {
            inner: self.inner.open(name, create)?,
            counts: Arc::clone(&self.counts),
        }))
    }

    fn remove(&self, name: &str) -> io::Result<()> {
        self.inner.remove(name)
    }

    fn sync_dir(&self) -> io::Result<()> {
        self.inner.sync_dir()
    }

    fn lock(&self) -> io::Result<Option<Box<dyn Send + Sync>>> {
        self.inner.lock()
    }
}

impl DiskFile for CountingFile {
    fn len(&self) -> io::Result<u64> {
        self.inner.len()
    }

    fn append(&self, bytes: &[u8]) -> io::Result<()> {
        let len = bytes.len() as u64;
        self.counts.bytes.fetch_add(len, Ordering::Relaxed);
        self.counts
            .ios
            .fetch_add(len.div_ceil(EBS_IO_BYTES), Ordering::Relaxed);
        self.inner.append(bytes)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.inner.read_at(offset, buf)
    }

    fn sync(&self) -> io::Result<()> {
        self.counts.syncs.fetch_add(1, Ordering::Relaxed);
        self.inner.sync()
    }

    fn truncate(&self, len: u64) -> io::Result<()> {
        self.inner.truncate(len)
    }
}

/// One node: its replica, its disk's counts and its committer.
struct Node {
    name: &'static str,
    replica: Arc<QuorumReplica>,
    counts: Arc<Counts>,
    committer: Arc<NodeLogCommitter>,
    store: Arc<oss_blob::Emulator>,
}

/// One run: every node writing `writers` closed-loop (or thinking) writers
/// of `record_bytes` records at `window_us`.
fn run(window_us: u64, writers: u32, record_bytes: usize, think: u64) {
    let dir = TempDir::new("quorum-fsync");
    let link = Arc::new(Link::default());
    let state = Arc::new(MemState::new(1 << 20));
    let mut parts = Vec::new();
    for (name, _) in NODES {
        let counts = Arc::new(Counts::default());
        let disk = Counting {
            inner: FsDisk::new(dir.path().join(name)).unwrap(),
            counts: Arc::clone(&counts),
        };
        let replica = Arc::new(QuorumReplica::open(Box::new(disk)).unwrap());
        link.replicas
            .lock()
            .unwrap()
            .insert(name.to_owned(), Arc::clone(&replica));
        link.set(name, Mode::Jittered(RTT));
        parts.push((name, replica, counts));
    }
    let nodes: Vec<Node> = parts
        .into_iter()
        .map(|(name, replica, counts)| {
            let zone = NODES.iter().find(|(n, _)| *n == name).unwrap().1;
            let fleet = Fleet {
                zone: Some(zone.to_owned()),
                candidates: NODES
                    .iter()
                    .filter(|(n, _)| *n != name)
                    .map(|(n, z)| Candidate {
                        node_id: (*n).to_owned(),
                        zone: (*z).to_owned(),
                    })
                    .collect(),
            };
            let log = QuorumLog::new(
                name,
                "t/",
                Arc::clone(&state) as Arc<dyn StateStore>,
                Box::new(FleetRef(Arc::new(Mutex::new(fleet)))),
                Arc::clone(&link) as Arc<dyn LogPeer>,
                Box::new(Own(Arc::new(Mutex::new(Some(Arc::clone(&replica)))))),
                QuorumConfig {
                    window: Duration::from_micros(window_us),
                    ack_timeout: QuorumConfig::default().ack_timeout,
                    ..config()
                },
            );
            let (store, node_log) = emulated();
            let committer = Arc::new(NodeLogCommitter::quorum(
                node_log,
                log,
                Box::new(Arc::new(Admission::default())),
                window(100),
            ));
            committer.commit(&shard(0), 1, &[rec("warm", 1)]).unwrap();
            Node {
                name,
                replica,
                counts,
                committer,
                store,
            }
        })
        .collect();
    let before: Vec<Snap> = nodes.iter().map(snapshot).collect();
    let secs = secs();
    let loads: Vec<_> = nodes
        .iter()
        .map(|n| {
            let committer = Arc::clone(&n.committer);
            std::thread::spawn(move || drive(&committer, writers, record_bytes, think, secs))
        })
        .collect();
    let loads: Vec<_> = loads.into_iter().map(|t| t.join().unwrap()).collect();
    for ((node, load), was) in nodes.iter().zip(&loads).zip(&before) {
        let now = snapshot(node);
        let groups = now.groups.saturating_sub(was.groups);
        let entries = now.entries.saturating_sub(was.entries);
        let bytes = now.bytes.saturating_sub(was.bytes);
        let ios = now.ios.saturating_sub(was.ios);
        let syncs = now.syncs.saturating_sub(was.syncs);
        // Since the replica opened (a difference could catch a group
        // between its fsync and its count): a group is counted once synced.
        let all = snapshot(node);
        assert!(
            groups > 0 && all.syncs >= all.groups,
            "{}: every group written is fsynced",
            node.name
        );
        let per_sec = |n: u64| n as f64 / load.secs;
        assert_eq!(
            node.store.meter().total(),
            0,
            "a quorum run made S3 requests"
        );
        println!(
            "fsync {} window {window_us}us w{writers} {record_bytes}B think {think}us  {:>7.0} acks/s  groups {:>7.0}/s  entries {:>5.2} a group  journal {:>7.2} MB/s  fsyncs {:>7.0}/s  EBS IOPS {:>7.0}  failed {}",
            node.name,
            load.acks() as f64 / load.secs,
            per_sec(groups),
            entries as f64 / groups.max(1) as f64,
            per_sec(bytes) / 1e6,
            per_sec(syncs),
            per_sec(ios),
            load.failed,
        );
    }
}

/// A node's counts so far.
struct Snap {
    groups: u64,
    entries: u64,
    bytes: u64,
    ios: u64,
    syncs: u64,
}

/// A node's counts so far: the replica's, then its disk's (a group is
/// counted after its fsync, so fsyncs read later are never fewer).
fn snapshot(node: &Node) -> Snap {
    let stats = node.replica.stats();
    Snap {
        groups: stats.groups,
        entries: stats.entries,
        bytes: node.counts.bytes.load(Ordering::Relaxed),
        ios: node.counts.ios.load(Ordering::Relaxed),
        syncs: node.counts.syncs.load(Ordering::Relaxed),
    }
}

#[test]
#[ignore = "a measurement, run by hand"]
fn symmetric_three_node_fsyncs() {
    let windows = list("QUORUM_MEASURE_WINDOW_US", &[0u64, 250]);
    let writers = list("QUORUM_MEASURE_WRITERS", &[1u32, 8, 64]);
    let sizes = list("QUORUM_MEASURE_RECORD_BYTES", &[200usize, 16384]);
    let thinks = list("QUORUM_MEASURE_THINK_US", &[0u64, 20_000]);
    for &window_us in &windows {
        for &w in &writers {
            for &size in &sizes {
                for &think in &thinks {
                    run(window_us, w, size, think);
                }
            }
        }
    }
}
