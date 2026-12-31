//! docs/specs/stock-write-path: a shard's sync taken holding the shard and
//! run without it marks its operations persisted only once finished, and a
//! failed one fails the shard.

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use lucene_store::{ByteBuffersDirectory, Directory};
use oss_doc::mapping::Mapping;
use oss_shard_engine::Expect;
use oss_stock_engine::engine::{LocalShard, Schema};
use oss_stock_engine::translog::{MemDisk, TranslogDisk};

#[path = "fault_disk/mod.rs"]
mod fault_disk;
use fault_disk::FaultDisk;

fn create(dir: &dyn Directory, disk: Arc<dyn TranslogDisk>) -> LocalShard<'_> {
    let mapping = Mapping::parse(br#"{"properties":{"n":{"type":"integer"}}}"#).expect("mapping");
    LocalShard::create(dir, disk, Schema::new(Arc::new(mapping)), 1, Box::new(|| 0))
        .expect("creates")
}

fn index(s: &mut LocalShard<'_>, n: usize) {
    let source = format!(r#"{{"n":{n}}}"#);
    s.index(
        &format!("d{n}"),
        source.as_bytes(),
        None,
        false,
        &Expect::default(),
    )
    .expect("indexed");
}

#[test]
fn operations_are_persisted_once_a_taken_sync_is_finished() {
    let dir = ByteBuffersDirectory::new();
    let mut s = create(&dir, Arc::new(MemDisk::new()));
    index(&mut s, 0);
    index(&mut s, 1);
    s.set_global_checkpoint(s.processed_checkpoint());
    let pending = s.take_sync().expect("taken");
    assert_eq!(s.seq_no_stats().local_checkpoint, -1, "not yet run");
    let ran = pending.run();
    assert!(!ran.failed());
    index(&mut s, 2);
    s.finish_sync(ran).expect("finished");
    assert_eq!(s.seq_no_stats().local_checkpoint, 1);
    assert_eq!(s.synced_global_checkpoint(), 1);
    assert!(s.failure().is_none());
}

#[test]
fn a_failed_taken_sync_fails_the_shard_once_finished() {
    let dir = ByteBuffersDirectory::new();
    let disk = FaultDisk {
        inner: MemDisk::new(),
        writes_left: Arc::new(AtomicUsize::new(usize::MAX)),
    };
    let mut s = create(&dir, Arc::new(disk.clone()));
    index(&mut s, 0);
    let pending = s.take_sync().expect("taken");
    disk.writes_left
        .store(0, std::sync::atomic::Ordering::SeqCst);
    let ran = pending.run();
    assert!(ran.failed());
    assert!(s.finish_sync(ran).is_err());
    assert!(s.failure().is_some(), "the shard failed");
    assert_eq!(s.seq_no_stats().local_checkpoint, -1);
}

#[test]
fn syncs_finished_out_of_order_never_move_checkpoints_back() {
    let dir = ByteBuffersDirectory::new();
    let mut s = create(&dir, Arc::new(MemDisk::new()));
    index(&mut s, 0);
    s.set_global_checkpoint(0);
    let first = s.take_sync().expect("taken");
    index(&mut s, 1);
    s.set_global_checkpoint(1);
    let second = s.take_sync().expect("taken");
    let (second, first) = (second.run(), first.run());
    s.finish_sync(second).expect("finished");
    assert_eq!(
        s.seq_no_stats().local_checkpoint,
        -1,
        "seq_no 0 not yet marked"
    );
    assert_eq!(s.synced_global_checkpoint(), 1);
    s.finish_sync(first).expect("finished");
    assert_eq!(s.seq_no_stats().local_checkpoint, 1);
    assert_eq!(
        s.synced_global_checkpoint(),
        1,
        "not lowered by the earlier sync"
    );
}

#[test]
fn a_sync_from_a_closed_translog_changes_nothing_on_the_reopened_shard() {
    let dir = ByteBuffersDirectory::new();
    let disk: Arc<dyn TranslogDisk> = Arc::new(MemDisk::new());
    let mut s = create(&dir, Arc::clone(&disk));
    index(&mut s, 0);
    let ran = s.take_sync().expect("taken").run();
    index(&mut s, 1);
    let late = s.take_sync().expect("taken");
    drop(s);
    let (mut again, _) = LocalShard::open(
        &dir,
        disk,
        Schema::new(Arc::new(
            Mapping::parse(br#"{"properties":{"n":{"type":"integer"}}}"#).expect("mapping"),
        )),
        1,
        Box::new(|| 0),
    )
    .expect("reopens");
    let before = again.seq_no_stats();
    assert!(
        again.finish_sync(ran).is_ok(),
        "a sync that ran is no error"
    );
    let late = late.run();
    assert!(late.failed(), "run after its translog was dropped");
    assert!(
        again.finish_sync(late).is_err(),
        "its bulk is not acknowledged"
    );
    assert!(
        again.failure().is_none(),
        "nor is the reopened shard failed"
    );
    assert_eq!(again.seq_no_stats(), before);
}
