//! What a shard's upkeep asks of its engine: a flush once the translog
//! since the last flush grew past a threshold, never twice in a row, and a
//! roll of a large open generation (`shouldPeriodicallyFlush`,
//! `shouldRollGeneration`).

#[path = "fault_disk/mod.rs"]
mod fault_disk;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use lucene_store::ByteBuffersDirectory;
use oss_doc::mapping::Mapping;
use oss_shard_engine::Expect;
use oss_stock_engine::engine::{EngineError, LocalShard, Schema};
use oss_stock_engine::translog::{MemDisk, TranslogDisk};

fn mapping() -> Arc<Mapping> {
    Arc::new(Mapping::parse(br#"{"properties":{"n":{"type":"integer"}}}"#).expect("mapping"))
}

fn create<'d>(dir: &'d ByteBuffersDirectory, disk: Arc<dyn TranslogDisk>) -> LocalShard<'d> {
    LocalShard::create(dir, disk, Schema::new(mapping()), 1, Box::new(|| 0)).expect("creates")
}

fn write(s: &mut LocalShard<'_>, from: usize, count: usize) {
    for n in from..from.saturating_add(count) {
        s.index(
            &format!("d{n}"),
            br#"{"n":1}"#,
            None,
            false,
            &Expect::default(),
        )
        .expect("writes");
    }
    s.sync().expect("syncs");
}

#[test]
fn the_safe_commit_moves_once_the_global_checkpoint_covers_a_commit() {
    let dir = ByteBuffersDirectory::new();
    let mut s = create(&dir, Arc::new(MemDisk::new()));
    write(&mut s, 0, 3);
    s.flush(false).expect("flushes");
    assert_eq!(
        s.safe_commit_local_checkpoint(),
        -1,
        "no checkpoint covers it"
    );
    s.set_global_checkpoint(2);
    s.sync().expect("syncs");
    s.flush(true).expect("flushes");
    assert_eq!(s.safe_commit_local_checkpoint(), 2);
}

#[test]
fn a_translog_past_the_threshold_asks_one_flush() {
    let dir = ByteBuffersDirectory::new();
    let mut s = create(&dir, Arc::new(MemDisk::new()));
    assert!(!s.should_periodically_flush(1 << 10), "a new shard");
    write(&mut s, 0, 50);
    assert!(!s.should_periodically_flush(1 << 20), "under the threshold");
    assert!(s.should_periodically_flush(1 << 10));
    // A refresh commits but leaves the translog as it is.
    s.refresh().expect("refreshes");
    assert!(s.should_periodically_flush(1 << 10));
    // The global checkpoint never moved, so the flush trims nothing; the
    // translog since its commit is what counts, and that is empty.
    s.flush(false).expect("flushes");
    assert!(
        !s.should_periodically_flush(1 << 10),
        "no flush after a flush"
    );
    write(&mut s, 50, 50);
    assert!(s.should_periodically_flush(1 << 10));
}

#[test]
fn a_large_open_generation_is_rolled() {
    let dir = ByteBuffersDirectory::new();
    let mut s = create(&dir, Arc::new(MemDisk::new()));
    write(&mut s, 0, 20);
    assert!(!s.should_roll_translog_generation(1 << 20));
    assert!(s.should_roll_translog_generation(1 << 8));
    s.roll_translog_generation().expect("rolls");
    assert!(
        !s.should_roll_translog_generation(1 << 8),
        "the new generation is empty"
    );
    // The rolled generation still counts until a flush commits past it.
    assert!(s.should_periodically_flush(1 << 8));
}

#[test]
fn a_failed_shard_asks_nothing_and_refuses_a_roll() {
    let (dir, mem) = (ByteBuffersDirectory::new(), MemDisk::new());
    let disk = fault_disk::FaultDisk {
        inner: mem,
        writes_left: Arc::new(AtomicUsize::new(usize::MAX)),
    };
    let mut s = create(&dir, Arc::new(disk.clone()));
    write(&mut s, 0, 20);
    disk.writes_left.store(0, Ordering::SeqCst);
    assert!(matches!(
        s.roll_translog_generation(),
        Err(EngineError::Translog(_))
    ));
    assert!(s.failure().is_some());
    assert!(!s.should_periodically_flush(0));
    assert!(!s.should_roll_translog_generation(0));
    assert!(matches!(
        s.roll_translog_generation(),
        Err(EngineError::Failed(_))
    ));
}
