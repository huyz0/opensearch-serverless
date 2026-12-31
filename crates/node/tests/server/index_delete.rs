//! docs/specs/index-delete: `DELETE /{index}` with real heads, pins and the reclaim drain.

use crate::support;

use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use oss_blob::{BlobStore, Emulator, S3Op, SliceSource};
use oss_cluster::heads::shard_head_key;
use oss_format::{IndexRecord, PitShard, PointInTime, ShardHead};
use oss_mem::MemoryBudget;
use oss_meta::{DeleteMode, DescriptorStore, PitClock, PointInTimeStore};
use oss_node::index_delete::{DeleteService, NoSnapshots, SnapshotPins, StoreSnapshotPins, routes};
use oss_node::meta_registers::MetaRegisters;
use oss_rest::{Router, Server};
use oss_testkit::budget;

pub(crate) const BUF: usize = 1 << 16;
pub(crate) const NOW: u64 = 1_000_000;

pub(crate) struct Rig {
    server: Server,
    pub(crate) store: Arc<Emulator>,
    pub(crate) service: Arc<DeleteService>,
    clock: Arc<AtomicU64>,
}

pub(crate) fn rig() -> Rig {
    rig_with(|_| Arc::new(NoSnapshots))
}

/// A rig whose delete reads the snapshots in the store before it purges.
fn pinned_rig() -> Rig {
    rig_with(|store| Arc::new(StoreSnapshotPins::new(Arc::clone(store), "", 100, BUF)))
}

fn rig_with(pins: impl FnOnce(&Arc<dyn BlobStore>) -> Arc<dyn SnapshotPins>) -> Rig {
    rig_leaving(pins, None)
}

fn rig_leaving(
    pins: impl FnOnce(&Arc<dyn BlobStore>) -> Arc<dyn SnapshotPins>,
    leave: Option<oss_node::index_route::BucketLeave>,
) -> Rig {
    rig_pooled(pins, leave, (BUF, 16 << 20))
}

/// A rig whose request bodies, and the buffers a delete reserves, share a
/// pool of `pool_bytes`.
pub(crate) fn rig_pooled(
    pins: impl FnOnce(&Arc<dyn BlobStore>) -> Arc<dyn SnapshotPins>,
    leave: Option<oss_node::index_route::BucketLeave>,
    (buffer_bytes, pool_bytes): (usize, usize),
) -> Rig {
    let store = Arc::new(Emulator::new(1 << 28, 5));
    let clock = Arc::new(AtomicU64::new(NOW));
    let tick = Arc::clone(&clock);
    let pit_clock: PitClock = Arc::new(move || tick.load(Ordering::Relaxed));
    let dynstore: Arc<dyn BlobStore> = store.clone();
    let service = DeleteService::new(
        (&MetaRegisters::default(), &dynstore),
        "",
        DeleteMode::Conditional,
        pit_clock,
        pins(&dynstore),
        buffer_bytes,
        2,
    )
    .expect("service");
    let service = Arc::new(match leave {
        Some(leave) => service.with_bucket_leave(leave),
        None => service,
    });
    let router = routes(Router::new(), Arc::clone(&service)).expect("routes");
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let budget = MemoryBudget::new(&support::budget_config_with_bodies(pool_bytes));
    let server =
        Server::start(listener, support::server_config(), router, &budget).expect("starts");
    Rig {
        server,
        store,
        service,
        clock,
    }
}

pub(crate) fn delete(r: &Rig, target: &str) -> support::Reply {
    support::request(r.server.local_addr(), "DELETE", target, None)
}

pub(crate) fn descriptors(r: &Rig) -> DescriptorStore {
    let store = r.store.clone() as Arc<dyn BlobStore>;
    DescriptorStore::new(store, "", DeleteMode::Conditional).expect("store")
}

pub(crate) fn create(r: &Rig, name: &str, uuid: &str, shards: u32) {
    let d = descriptors(r);
    d.create(
        &IndexRecord::new(name, uuid, shards),
        1,
        &mut vec![0u8; BUF],
    )
    .expect("created");
}

pub(crate) fn blob(r: &Rig, name: &str, uuid: &str, shard: u32) -> String {
    let key = format!("segments/{name}#{uuid}#{shard}/seg");
    r.store
        .put(&key, &mut SliceSource::new(b"bytes"), &mut [0u8; 16])
        .expect("put");
    key
}

pub(crate) fn present(r: &Rig, key: &str) -> bool {
    r.store.head(key).expect("head").is_some()
}

fn head(r: &Rig, name: &str, uuid: &str, shard: u32, owner: Option<&str>) -> String {
    let h = ShardHead {
        index: name.to_owned(),
        shard,
        term: 1,
        owner_node_id: owner.map(str::to_owned),
        owner_ephemeral_id: owner.map(str::to_owned),
        lease_expires_at_millis: 0,
        index_uuid: Some(uuid.to_owned()),
        writers: Vec::new(),
        sealed: false,
    };
    let key = shard_head_key("", name, shard);
    r.store
        .create_register(&key, &h.to_bytes().expect("bytes"))
        .expect("head");
    key
}

pub(crate) fn descriptor_gone(r: &Rig, name: &str) -> bool {
    let d = descriptors(r);
    d.get(name, &mut vec![0u8; BUF]).expect("get").is_none()
}

#[test]
fn a_delete_removes_the_descriptor_heads_and_unowned_bytes() {
    let r = rig();
    create(&r, "logs", "u1", 2);
    let (b0, b1) = (blob(&r, "logs", "u1", 0), blob(&r, "logs", "u1", 1));
    let h0 = head(&r, "logs", "u1", 0, None);
    let reply = delete(&r, "/logs");
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(reply.text(), r#"{"acknowledged":true}"#);
    assert!(descriptor_gone(&r, "logs"));
    assert!(!present(&r, &b0) && !present(&r, &b1));
    let mut buf = [0u8; 4096];
    assert!(
        r.store
            .read_register(&h0, &mut buf)
            .expect("read")
            .is_none()
    );
}

#[test]
fn a_shard_a_point_in_time_names_keeps_its_bytes() {
    let r = rig();
    create(&r, "logs", "u1", 2);
    let (b0, b1) = (blob(&r, "logs", "u1", 0), blob(&r, "logs", "u1", 1));
    let pits = PointInTimeStore::new(r.store.clone() as Arc<dyn BlobStore>, "", Arc::new(|| NOW))
        .expect("pits");
    let view = PointInTime {
        id: "AAAAAAAAAAAAAAAAAAAAAA".to_owned(),
        index: "logs".to_owned(),
        index_uuid: Some("u1".to_owned()),
        expires_at_millis: NOW + 600_000,
        capturing: false,
        shards: vec![PitShard {
            shard: 0,
            term: 1,
            files: Vec::new(),
        }],
    };
    pits.create(&view, &mut vec![0u8; BUF]).expect("pit");
    assert_eq!(delete(&r, "/logs").status, 200);
    assert!(present(&r, &b0), "pinned shard kept");
    assert!(!present(&r, &b1), "unpinned shard purged");
}

#[test]
fn an_owned_shard_waits_for_the_drain() {
    let r = rig();
    create(&r, "logs", "u1", 1);
    let b0 = blob(&r, "logs", "u1", 0);
    head(&r, "logs", "u1", 0, Some("n1"));
    assert_eq!(delete(&r, "/logs").status, 200);
    assert!(present(&r, &b0), "purge waits for the intent");
    assert_eq!(r.service.drain().expect("drain"), 0, "not due yet");
    r.clock.fetch_add(10 * 60_000, Ordering::Relaxed);
    assert_eq!(r.service.drain().expect("drain"), 1);
    assert!(!present(&r, &b0));
    assert_eq!(r.service.drain().expect("drain"), 0, "intent taken");
}

#[test]
fn a_missing_index_is_404_and_several_names_are_refused() {
    let r = rig();
    assert_eq!(delete(&r, "/nope").status, 404);
    assert_eq!(delete(&r, "/nope?ignore_unavailable=false").status, 404);
    let skipped = delete(&r, "/nope?ignore_unavailable=true");
    assert_eq!(skipped.status, 200);
    assert_eq!(skipped.text(), r#"{"acknowledged":true}"#);
    assert_eq!(delete(&r, "/a,b").status, 400);
    assert_eq!(delete(&r, "/a*").status, 400);
}

#[test]
fn a_capture_in_progress_pins_every_shard() {
    let r = rig();
    create(&r, "logs", "u1", 2);
    let (b0, b1) = (blob(&r, "logs", "u1", 0), blob(&r, "logs", "u1", 1));
    let pits = PointInTimeStore::new(r.store.clone() as Arc<dyn BlobStore>, "", Arc::new(|| NOW))
        .expect("pits");
    let view = PointInTime {
        id: "BBBBBBBBBBBBBBBBBBBBBB".to_owned(),
        index: "logs".to_owned(),
        index_uuid: None,
        expires_at_millis: NOW + 600_000,
        capturing: true,
        shards: Vec::new(),
    };
    pits.create(&view, &mut vec![0u8; BUF]).expect("pit");
    assert_eq!(delete(&r, "/logs").status, 200);
    assert!(present(&r, &b0) && present(&r, &b1));
}

#[test]
fn a_view_of_another_index_pins_nothing() {
    let r = rig();
    create(&r, "logs", "u1", 1);
    let b0 = blob(&r, "logs", "u1", 0);
    let pits = PointInTimeStore::new(r.store.clone() as Arc<dyn BlobStore>, "", Arc::new(|| NOW))
        .expect("pits");
    let view = PointInTime {
        id: "CCCCCCCCCCCCCCCCCCCCCC".to_owned(),
        index: "other".to_owned(),
        index_uuid: Some("u9".to_owned()),
        expires_at_millis: NOW + 600_000,
        capturing: false,
        shards: vec![PitShard {
            shard: 0,
            term: 1,
            files: Vec::new(),
        }],
    };
    pits.create(&view, &mut vec![0u8; BUF]).expect("pit");
    assert_eq!(delete(&r, "/logs").status, 200);
    assert!(!present(&r, &b0));
}

#[test]
fn a_drain_with_nothing_due_is_one_list() {
    let r = rig();
    let before = r.store.meter().count(oss_blob::S3Op::List);
    assert_eq!(r.service.drain().expect("drain"), 0);
    assert_eq!(r.store.meter().count(oss_blob::S3Op::List) - before, 1);
}

#[test]
fn a_large_index_is_purged_at_the_reclaim_and_a_pinned_shard_when_its_view_ends() {
    let r = rig();
    create(&r, "big", "u1", 3);
    let blobs: Vec<String> = (0..3).map(|s| blob(&r, "big", "u1", s)).collect();
    assert_eq!(delete(&r, "/big").status, 200);
    assert!(
        blobs.iter().all(|k| present(&r, k)),
        "above the inline limit"
    );
    r.clock.fetch_add(10 * 60_000, Ordering::Relaxed);
    assert_eq!(r.service.drain().expect("drain"), 1);
    assert!(blobs.iter().all(|k| !present(&r, k)));

    // A view pins shard 0 of a small index: the drain keeps it, then lets go.
    create(&r, "small", "u2", 1);
    let kept = blob(&r, "small", "u2", 0);
    let now = r.clock.load(Ordering::Relaxed);
    let clock = Arc::clone(&r.clock);
    let pits = PointInTimeStore::new(
        r.store.clone() as Arc<dyn BlobStore>,
        "",
        Arc::new(move || clock.load(Ordering::Relaxed)),
    )
    .expect("pits");
    let view = PointInTime {
        id: "DDDDDDDDDDDDDDDDDDDDDD".to_owned(),
        index: "small".to_owned(),
        index_uuid: Some("u2".to_owned()),
        expires_at_millis: now + 20 * 60_000,
        capturing: false,
        shards: vec![PitShard {
            shard: 0,
            term: 1,
            files: Vec::new(),
        }],
    };
    pits.create(&view, &mut vec![0u8; BUF]).expect("pit");
    assert_eq!(delete(&r, "/small").status, 200);
    r.clock.fetch_add(10 * 60_000, Ordering::Relaxed);
    r.service.drain().expect("drain");
    assert!(present(&r, &kept), "still pinned");
    r.clock.fetch_add(30 * 60_000, Ordering::Relaxed);
    r.service.drain().expect("drain");
    assert!(!present(&r, &kept), "purged once the view expired");
}

/// Reserves and protects a snapshot of `logs`, as a take does before it
/// reads a shard.
fn snapshot_of_logs(r: &Rig) -> (oss_meta::SnapshotTaker, oss_meta::Reservation) {
    let blobs = r.store.clone() as Arc<dyn BlobStore>;
    let taker = oss_meta::SnapshotTaker::new(Arc::clone(&blobs), "");
    let d = DescriptorStore::new(blobs, "", DeleteMode::Conditional).expect("store");
    let described = taker
        .describe(&d, "logs", &mut vec![0u8; BUF])
        .expect("described");
    let draft = oss_format::SnapshotDraft {
        repo: "backups".into(),
        name: "daily".into(),
        uuid: "s".into(),
        storage_generation: Some("genAAAAAAAAAAAAAAAAAAA".into()),
        shallow: true,
        start_millis: 1,
        end_millis: 1,
        global_state: None,
        indices: vec![described.capture(Vec::new(), false)],
    };
    let mut value = vec![0u8; BUF];
    let reservation = taker.reserve(&draft, &mut value).expect("reserved");
    taker
        .publish_marker(&reservation, &draft, &mut value)
        .expect("marker");
    (taker, reservation)
}

#[test]
fn an_index_a_snapshot_names_keeps_its_bytes_and_another_is_purged() {
    let r = pinned_rig();
    create(&r, "logs", "u1", 2);
    create(&r, "other", "u2", 1);
    let (b0, b1) = (blob(&r, "logs", "u1", 0), blob(&r, "logs", "u1", 1));
    let other = blob(&r, "other", "u2", 0);
    let (_taker, _held) = snapshot_of_logs(&r);
    assert_eq!(delete(&r, "/logs").status, 200);
    assert!(descriptor_gone(&r, "logs"));
    assert!(
        present(&r, &b0) && present(&r, &b1),
        "a snapshot names them"
    );
    assert_eq!(delete(&r, "/other").status, 200);
    assert!(!present(&r, &other), "no snapshot names it");
}

#[test]
fn without_the_snapshot_reading_a_delete_purges_what_a_snapshot_names() {
    // The default: the delete does not read snapshots, so nothing is held.
    let r = rig();
    create(&r, "logs", "u1", 1);
    let b0 = blob(&r, "logs", "u1", 0);
    let (_taker, _held) = snapshot_of_logs(&r);
    assert_eq!(delete(&r, "/logs").status, 200);
    assert!(!present(&r, &b0));
}

#[test]
fn a_released_snapshot_names_nothing_and_a_retried_drain_frees_the_bytes() {
    let r = pinned_rig();
    create(&r, "logs", "u1", 1);
    let b0 = blob(&r, "logs", "u1", 0);
    let (taker, _held) = snapshot_of_logs(&r);
    assert_eq!(delete(&r, "/logs").status, 200);
    assert!(present(&r, &b0));
    assert!(
        taker
            .remove("backups", "daily", &mut vec![0u8; BUF])
            .expect("removed")
    );
    // The pin is gone: the intent the delete left purges on the drain.
    r.clock.fetch_add(10 * 60_000, Ordering::Relaxed);
    r.service.drain().expect("drain");
    assert!(!present(&r, &b0), "released: purged");
}

pub(crate) fn requests(r: &Rig) -> u64 {
    S3Op::ALL.iter().map(|op| r.store.meter().count(*op)).sum()
}

#[test]
fn a_delete_that_reads_the_snapshots_costs_what_the_budget_says() {
    let r = pinned_rig();
    create(&r, "logs", "u1", 1);
    let (_taker, _held) = snapshot_of_logs(&r);
    let before = requests(&r);
    assert_eq!(delete(&r, "/logs").status, 200);
    budget::check(
        "index.delete_pinned.requests",
        requests(&r) - before,
        "a delete of an index one snapshot names",
    );
}

#[test]
fn a_store_that_fails_while_reading_the_snapshots_refuses_the_purge_as_a_store_error() {
    let store = Arc::new(Emulator::new(1 << 28, 5));
    let pins = StoreSnapshotPins::new(store.clone() as Arc<dyn BlobStore>, "", 100, BUF);
    store.fail_next(S3Op::List, 1);
    let err = pins
        .pinned("logs", "u1", 1, BUF)
        .expect_err("the read failed");
    assert!(matches!(err, oss_meta::MetaError::Blob(_)), "{err:?}");
    // Healed, nothing names the index.
    assert_eq!(
        pins.pinned("logs", "u1", 1, BUF).expect("read"),
        Vec::<u32>::new()
    );
}

#[test]
fn a_delete_that_reads_no_snapshots_costs_one_list_more_than_one_that_does_not() {
    let r = pinned_rig();
    create(&r, "logs", "u1", 1);
    let before = requests(&r);
    assert_eq!(delete(&r, "/logs").status, 200);
    let spent = requests(&r) - before;
    budget::check(
        "index.delete_no_snapshots.requests",
        spent,
        "a delete that reads the snapshots and finds none",
    );
    let plain = rig();
    create(&plain, "logs", "u1", 1);
    let before = requests(&plain);
    assert_eq!(delete(&plain, "/logs").status, 200);
    assert_eq!(spent, requests(&plain) - before + 1, "one LIST page more");
}

type Left = Arc<std::sync::Mutex<Vec<(String, String)>>>;

fn leaving(fail: bool) -> (Rig, Left) {
    let seen: Left = Arc::default();
    let log = Arc::clone(&seen);
    let rig = rig_leaving(
        |_| Arc::new(NoSnapshots),
        Some(Arc::new(move |bucket, uuid| {
            log.lock().unwrap().push((bucket.into(), uuid.into()));
            if fail { Err("busy".into()) } else { Ok(()) }
        })),
    );
    (rig, seen)
}

fn create_in(r: &Rig, name: &str, uuid: &str, bucket: Option<&str>) {
    let d = descriptors(r);
    let mut record = IndexRecord::new(name, uuid, 1);
    record.bucket = bucket.map(|b| std::borrow::Cow::Owned(b.to_owned()));
    d.create(&record, 1, &mut vec![0u8; BUF]).expect("created");
}

// docs/specs/bucket-member-on-delete AC-1
#[test]
fn a_delete_takes_a_bucketed_index_out_of_its_bucket() {
    let (r, seen) = leaving(false);
    create_in(&r, "a", "ua", Some("b-1"));
    create_in(&r, "plain", "up", None);
    assert_eq!(delete(&r, "/a").status, 200);
    assert_eq!(delete(&r, "/plain").status, 200);
    assert_eq!(*seen.lock().unwrap(), [("b-1".to_owned(), "ua".to_owned())]);
}

// docs/specs/bucket-member-on-delete AC-2
#[test]
fn a_bucket_that_will_not_let_go_does_not_fail_the_delete() {
    let (r, seen) = leaving(true);
    create_in(&r, "a", "ua", Some("b-1"));
    assert_eq!(delete(&r, "/a").status, 200);
    assert_eq!(seen.lock().unwrap().len(), 1);
}

// docs/specs/bucket-member-on-delete AC-3
#[test]
fn a_missing_index_and_a_remove_of_another_incarnation_leave_nothing() {
    let (r, seen) = leaving(false);
    assert_eq!(delete(&r, "/ghost").status, 404);
    create_in(&r, "a", "ua", Some("b-1"));
    assert!(!r.service.remove("a", "other").expect("removes"));
    assert!(seen.lock().unwrap().is_empty());
    assert!(r.service.remove("a", "ua").expect("removes"));
    assert_eq!(seen.lock().unwrap().len(), 1);
}

mod options;
