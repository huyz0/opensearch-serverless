//! docs/specs/ebs-snapshots S2: a take of an `ebs` index into a stock
//! repository reads the commit's files from the nodes holding them, never
//! the bucket (its requests are the describe's and the commit's reads),
//! asking them once a file, and writes each one whole; refused 501 while the take switch
//! is off or the node has no holders' source, 503 when the holders let the
//! commit go.

// The source is the recorded shard's files; the target is a temporary directory.
#![allow(clippy::disallowed_methods)]

use std::collections::BTreeMap;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use oss_blob::copy::RangeSource;
use oss_blob::{
    BlobError, BlobResult, BlobStore, ByteRange, ChunkSink, Emulator, GetOutcome, S3Op, SourceRoots,
};
use oss_format::{
    FileLocation, IndexRecord, ManifestEntry, ShardRef, encode_manifest, encode_segment_header,
    manifest_with_holders,
};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_meta::{DeleteMode, DescriptorStore, PeerRanges};
use oss_node::snapshot_ebs::OnDisksTake;
use oss_node::snapshot_route::{SnapshotService, routes};
use oss_node::snapshot_take_route::SnapshotTakeService;
use oss_node::stock_export_route::StockExportSettings;
use oss_rest::{Router, Server};
use oss_testkit::budget;

use crate::stock_export::{TAKE, WAIT, shard_files};
use crate::support;

/// Holders serving the writer's blob of the recorded shard.
#[derive(Default)]
struct Holders {
    blobs: BTreeMap<String, Vec<u8>>,
    /// Whether they let the commit go.
    gone: AtomicBool,
    /// Times they were asked.
    asks: AtomicU64,
}

impl RangeSource for Holders {
    fn get_range(
        &self,
        key: &str,
        range: ByteRange,
        _buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome> {
        let ByteRange::From { start, len } = range else {
            return Err(BlobError::InvalidArgument("ranges only"));
        };
        if self.gone.load(Ordering::SeqCst) {
            return Err(BlobError::NoHolder);
        }
        let end = start.saturating_add(len);
        let bytes = self
            .blobs
            .get(key)
            .and_then(|b| b.get(start as usize..end as usize))
            .ok_or(BlobError::NotFound)?;
        sink.accept(bytes)?;
        Ok(GetOutcome {
            object_len: end,
            bytes: len,
        })
    }
}

impl PeerRanges for Holders {
    fn with_nodes(
        &self,
        nodes: &[String],
        read: &mut dyn FnMut(&dyn RangeSource) -> BlobResult<()>,
    ) -> BlobResult<bool> {
        assert_eq!(nodes, ["h1", "n1"]);
        self.asks.fetch_add(1, Ordering::SeqCst);
        read(self).map(|()| true)
    }
}

struct Rig {
    server: Server,
    store: Arc<Emulator>,
    root: PathBuf,
    holders: Arc<Holders>,
}

/// An `ebs` index `logs` whose one shard is the recorded one, its files in
/// one writer's blob on node disks only; a take service whose `ebs` reads
/// go through the holders when `peers`, under the switch `on`.
fn rig(on: bool, peers: bool, tag: &str) -> Rig {
    let root = std::env::temp_dir().join(format!("oss-export-ebs-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("out")).unwrap();
    let root = root.canonicalize().unwrap();
    let store = Arc::new(Emulator::new(1 << 28, 5));
    let blobs = Arc::clone(&store) as Arc<dyn BlobStore>;
    let clock: oss_meta::PitClock = Arc::new(|| 1_700_000_000_000);
    let descriptors =
        DescriptorStore::new(Arc::clone(&blobs), "", DeleteMode::Conditional).unwrap();
    let mut record = IndexRecord::new("logs", "u1", 1);
    record.settings = br#"{"index.serverless.storage.mode":"ebs"}"#;
    record.mapping = Some(r#"{"properties":{"title":{"type":"text"}}}"#.into());
    descriptors
        .create(&record, 1, &mut vec![0u8; 1 << 16])
        .unwrap();
    let at = ShardRef {
        index: "logs",
        uuid: "u1",
        shard: 0,
    };
    let files = shard_files();
    let named: Vec<(&str, u64)> = files
        .iter()
        .filter(|(_, b)| !b.is_empty())
        .map(|(n, b)| (n.as_str(), b.len() as u64))
        .collect();
    let mut bytes = encode_segment_header(&named).unwrap();
    let mut entries = Vec::new();
    let mut key = String::new();
    for (name, body) in &files {
        let location = FileLocation::OnDisks {
            term_dir: "t=1",
            blob: "_0-a.seg",
            offset: bytes.len() as u64,
            length: body.len() as u64,
        };
        key = at.blob_key("", name, &location).unwrap().0;
        entries.push((name.clone(), location.encode(), body.len() as u64));
        bytes.extend_from_slice(body);
    }
    let holders = Arc::new(Holders::default());
    let mut held = Holders::default();
    held.blobs.insert(key, bytes);
    let holders = if peers { Arc::new(held) } else { holders };
    let list: Vec<ManifestEntry<'_>> = entries
        .iter()
        .map(|(n, l, len)| ManifestEntry {
            name: n,
            location: l.clone(),
            length: *len,
        })
        .collect();
    let plain = encode_manifest(1, Some("n1"), &list, -1, -1).unwrap();
    let value = manifest_with_holders(&plain, &["h1"]).unwrap();
    store
        .create_register(&at.manifest_key("").unwrap(), &value)
        .unwrap();
    let on_disks = OnDisksTake::default();
    on_disks.enabled.store(on, Ordering::Relaxed);
    if peers {
        let source: Arc<dyn PeerRanges> = Arc::clone(&holders) as Arc<dyn PeerRanges>;
        assert!(on_disks.peers.set(source));
    }
    let service = Arc::new(SnapshotService::new(
        Arc::clone(&blobs),
        "",
        "node-1",
        Arc::clone(&clock),
    ));
    let taker = Arc::new(
        SnapshotTakeService::new(
            Default::default(),
            Arc::clone(&blobs),
            "",
            descriptors,
            clock,
        )
        .with_stock_export(StockExportSettings {
            enabled: true,
            roots: SourceRoots::parse(root.to_str().unwrap(), ""),
            s3: None,
            chunk_bytes: 1 << 16,
        })
        .with_on_disks(on_disks),
    );
    let router = routes(Router::new(), &service, Some(&taker)).expect("routes");
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let config = BudgetConfig::new(256 << 20)
        .with_pool(Pool::RequestBodies, 200 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let server =
        Server::start(listener, support::server_config(), router, &budget).expect("starts");
    let r = Rig {
        server,
        store,
        root,
        holders,
    };
    let repo = format!(
        r#"{{"type":"fs","settings":{{"format":"stock","location":"{}"}}}}"#,
        r.root.join("out").display()
    );
    assert_eq!(send(&r, "PUT", "/_snapshot/stock", Some(&repo)).status, 200);
    r
}

fn send(r: &Rig, method: &str, target: &str, body: Option<&str>) -> support::Reply {
    support::request(
        r.server.local_addr(),
        method,
        target,
        body.map(str::as_bytes),
    )
}

/// The `__` blobs written under the target.
fn copied(r: &Rig) -> Vec<Vec<u8>> {
    fn walk(dir: &std::path::Path, out: &mut Vec<Vec<u8>>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(&p, out);
            } else if p
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("__"))
            {
                out.push(std::fs::read(&p).unwrap());
            }
        }
    }
    let mut out = Vec::new();
    walk(&r.root.join("out"), &mut out);
    out
}

fn bucket_requests(r: &Rig) -> u64 {
    S3Op::ALL.iter().map(|op| r.store.meter().count(*op)).sum()
}

#[test]
fn an_ebs_index_is_exported_from_its_holders_and_the_bucket_gets_nothing() {
    let r = rig(true, true, "take");
    let before = bucket_requests(&r);
    let reply = send(&r, "PUT", &format!("/_snapshot/stock/s1{WAIT}"), Some(TAKE));
    assert_eq!(reply.status, 200, "{}", reply.text());
    budget::check(
        "snapshot.export_ebs.requests",
        bucket_requests(&r).saturating_sub(before),
        "a stock export of one ebs index of one shard: its files read from holders",
    );
    let written = copied(&r);
    let files = shard_files();
    assert_eq!(
        r.holders.asks.load(Ordering::SeqCst),
        files.len() as u64,
        "the holders are asked once a file, each with its own deadline"
    );
    assert_eq!(written.len(), files.len());
    for (name, bytes) in &files {
        assert!(written.contains(bytes), "{name} is in the repository whole");
    }
}

#[test]
fn with_the_switch_off_or_no_holders_source_an_ebs_export_is_501_and_writes_nothing() {
    for (on, peers, words) in [
        (false, true, "storage.mode [ebs]"),
        (true, false, "local copies"),
    ] {
        let r = rig(on, peers, if on { "nopeers" } else { "off" });
        let reply = send(&r, "PUT", &format!("/_snapshot/stock/s1{WAIT}"), Some(TAKE));
        assert_eq!(reply.status, 501, "{}", reply.text());
        assert!(reply.text().contains(words), "{}", reply.text());
        assert!(copied(&r).is_empty());
    }
}

#[test]
fn holders_that_let_the_commit_go_answer_503_to_retry() {
    let r = rig(true, true, "gone");
    r.holders.gone.store(true, Ordering::SeqCst);
    let reply = send(&r, "PUT", &format!("/_snapshot/stock/s1{WAIT}"), Some(TAKE));
    assert_eq!(reply.status, 503, "{}", reply.text());
    assert!(
        reply.text().contains("no_shard_available_action_exception"),
        "{}",
        reply.text()
    );
}
