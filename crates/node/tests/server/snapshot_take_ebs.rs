//! docs/specs/ebs-snapshots AC-1, AC-2, AC-4: a take of an `ebs` index over
//! REST: refused 501 with no write while its switch is off or the node has
//! no holders' source; with both, its compact blobs are put once, never at
//! the writer's keys, and the request counts the budget table holds.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use oss_blob::copy::{RangeSource, lucene_file};
use oss_blob::{BlobError, BlobResult, BlobStore, ByteRange, ChunkSink, GetOutcome, S3Op};
use oss_format::{
    FileLocation, IndexRecord, ManifestEntry, ShardRef, encode_manifest, encode_segment_header,
    manifest_with_holders,
};
use oss_meta::{DeleteMode, DescriptorStore, PeerRanges};
use oss_node::snapshot_ebs::OnDisksTake;
use oss_node::snapshot_route::{SnapshotService, routes};
use oss_node::snapshot_take_route::SnapshotTakeService;
use oss_rest::{Router, Server};
use oss_testkit::budget;

use crate::snapshot_take::{Rig, TAKE, repository, requests, send};
use crate::support;

/// Holders serving each blob's bytes as the writer laid them out.
#[derive(Default)]
struct Holders(BTreeMap<String, Vec<u8>>);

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
        let blob = self.0.get(key).ok_or(BlobError::NotFound)?;
        let bytes = blob
            .get(start as usize..start.saturating_add(len) as usize)
            .ok_or(BlobError::NotFound)?;
        sink.accept(bytes)?;
        Ok(GetOutcome {
            object_len: start.saturating_add(len),
            bytes: len,
        })
    }
}

impl PeerRanges for Holders {
    fn with_nodes(
        &self,
        _nodes: &[String],
        read: &mut dyn FnMut(&dyn RangeSource) -> BlobResult<()>,
    ) -> BlobResult<bool> {
        read(self).map(|()| true)
    }
}

/// A take service whose `ebs` takes read `holders` when given.
fn rig(on: bool, holders: Option<Holders>) -> Rig {
    rig_rechecking(on, holders, 0)
}

/// As [`rig`], a take that found blobs present looking for them again
/// `recheck` ms after its marker.
fn rig_rechecking(on: bool, holders: Option<Holders>, recheck: u64) -> Rig {
    let store = Arc::new(oss_blob::Emulator::new(1 << 28, 5));
    let blobs = Arc::clone(&store) as Arc<dyn BlobStore>;
    let clock: oss_meta::PitClock = Arc::new(|| 1_700_000_000_000);
    let service = Arc::new(SnapshotService::new(
        Arc::clone(&blobs),
        "",
        "node-1",
        Arc::clone(&clock),
    ));
    let on_disks = OnDisksTake::default();
    on_disks.enabled.store(on, Ordering::Relaxed);
    on_disks.max_upload_bytes.store(u64::MAX, Ordering::Relaxed);
    on_disks.recheck_millis.store(recheck, Ordering::Relaxed);
    if let Some(holders) = holders {
        assert!(on_disks.peers.set(Arc::new(holders)));
    }
    let taker = Arc::new(
        SnapshotTakeService::new(
            Default::default(),
            Arc::clone(&blobs),
            "",
            DescriptorStore::new(Arc::clone(&blobs), "", DeleteMode::Conditional).unwrap(),
            clock,
        )
        .with_on_disks(on_disks),
    );
    let router = routes(Router::new(), &service, Some(&taker)).expect("routes");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("binds");
    let budget = oss_mem::MemoryBudget::new(
        &oss_mem::BudgetConfig::new(256 << 20)
            .with_pool(oss_mem::Pool::RequestBodies, 64 << 20)
            .expect("fits"),
    );
    let server =
        Server::start(listener, support::server_config(), router, &budget).expect("starts");
    Rig {
        server,
        store,
        descriptors: DescriptorStore::new(blobs, "", DeleteMode::Conditional).unwrap(),
    }
}

/// An `ebs` index `logs` whose one shard's commit names two blobs, laid
/// out in `holders`.
fn ebs_logs(r: &Rig, holders: &mut Holders) {
    let mut record = IndexRecord::new("logs", "u1", 1);
    record.settings = br#"{"index.serverless.storage.mode":"ebs"}"#;
    r.descriptors
        .create(&record, 1, &mut vec![0u8; 1 << 16])
        .unwrap();
    let at = ShardRef {
        index: "logs",
        uuid: "u1",
        shard: 0,
    };
    let mut entries = Vec::new();
    for (blob, files) in [
        (
            "_0-a.seg",
            vec![
                ("_0.cfe", lucene_file(&[1; 300])),
                ("_0.cfs", lucene_file(&[2; 900])),
            ],
        ),
        ("_1-b.seg", vec![("_1.cfs", lucene_file(&[3; 500]))]),
    ] {
        let named: Vec<(&str, u64)> = files.iter().map(|(n, b)| (*n, b.len() as u64)).collect();
        let mut bytes = encode_segment_header(&named).unwrap();
        let mut key = String::new();
        for (name, body) in &files {
            let location = FileLocation::OnDisks {
                term_dir: "t=1",
                blob,
                offset: bytes.len() as u64,
                length: body.len() as u64,
            };
            key = at.blob_key("", name, &location).unwrap().0;
            entries.push((name.to_string(), location.encode(), body.len() as u64));
            bytes.extend_from_slice(body);
        }
        holders.0.insert(key, bytes);
    }
    let list: Vec<ManifestEntry<'_>> = entries
        .iter()
        .map(|(n, l, len)| ManifestEntry {
            name: n,
            location: l.clone(),
            length: *len,
        })
        .collect();
    let plain = encode_manifest(1, Some("w1"), &list, -1, -1).unwrap();
    let value = manifest_with_holders(&plain, &["h1"]).unwrap();
    r.store
        .create_register(&at.manifest_key("").unwrap(), &value)
        .unwrap();
}

fn puts(r: &Rig) -> u64 {
    r.store.meter().count(S3Op::Put)
}

#[test]
fn with_the_switch_off_an_ebs_take_is_501_and_writes_nothing() {
    let mut holders = Holders::default();
    let probe = rig(true, None);
    ebs_logs(&probe, &mut holders);
    let r = rig(false, Some(holders));
    repository(&r, true);
    ebs_logs(&r, &mut Holders::default());
    let before = puts(&r);
    let put = send(&r, "PUT", "/_snapshot/backups/daily", Some(TAKE));
    assert_eq!(put.status, 501, "{}", put.text());
    assert!(
        put.text().contains("index.serverless.storage.mode [ebs]"),
        "{}",
        put.text()
    );
    assert_eq!(puts(&r), before, "no write");
}

#[test]
fn a_node_without_holders_source_refuses_an_ebs_take_and_writes_nothing() {
    let mut holders = Holders::default();
    let r = rig(true, None);
    repository(&r, true);
    ebs_logs(&r, &mut holders);
    let before = puts(&r);
    let put = send(&r, "PUT", "/_snapshot/backups/daily", Some(TAKE));
    assert_eq!(put.status, 501, "{}", put.text());
    assert!(put.text().contains("local copies"), "{}", put.text());
    assert_eq!(puts(&r), before, "no write");
}

#[test]
fn an_ebs_take_puts_each_blob_once_and_costs_what_the_spec_budgets() {
    let mut holders = Holders::default();
    let probe = rig(true, None);
    ebs_logs(&probe, &mut holders);
    let expected: Vec<(String, Vec<u8>)> = holders.0.clone().into_iter().collect();
    let r = rig(true, Some(holders));
    repository(&r, true);
    ebs_logs(&r, &mut Holders::default());
    let before = requests(&r);
    let put = send(&r, "PUT", "/_snapshot/backups/daily", Some(TAKE));
    assert_eq!(put.status, 200, "{}", put.text());
    budget::check(
        "snapshot.take_ebs.requests",
        requests(&r).saturating_sub(before),
        "a one-shard ebs take whose commit names two blobs, none in the bucket",
    );
    // The take's compact blobs sit beside the writer's keys, which stay
    // free: an ebs reader resolves its locations to them.
    for (key, _) in &expected {
        assert_eq!(r.store.head(key).unwrap(), None, "{key}");
    }
    let before = requests(&r);
    let put = send(&r, "PUT", "/_snapshot/backups/again", Some(TAKE));
    assert_eq!(put.status, 200, "{}", put.text());
    budget::check(
        "snapshot.take_ebs_again.requests",
        requests(&r).saturating_sub(before),
        "the same take again: two HEADs a blob, no segment PUT",
    );
}

#[test]
fn a_take_that_found_its_blobs_present_looks_again_after_the_fence() {
    let mut holders = Holders::default();
    let probe = rig(true, None);
    ebs_logs(&probe, &mut holders);
    let r = rig_rechecking(true, Some(holders), 400);
    repository(&r, true);
    ebs_logs(&r, &mut Holders::default());
    let first = send(&r, "PUT", "/_snapshot/backups/daily", Some(TAKE));
    assert_eq!(first.status, 200, "{}", first.text());
    let heads = r.store.meter().count(S3Op::Head);
    let started = std::time::Instant::now();
    let again = send(&r, "PUT", "/_snapshot/backups/again", Some(TAKE));
    assert_eq!(again.status, 200, "{}", again.text());
    assert!(
        started.elapsed() >= std::time::Duration::from_millis(400),
        "waited out the fence"
    );
    assert_eq!(
        r.store.meter().count(S3Op::Head).saturating_sub(heads),
        5,
        "two HEADs a blob, the second on the recheck, and the take's own"
    );
}
