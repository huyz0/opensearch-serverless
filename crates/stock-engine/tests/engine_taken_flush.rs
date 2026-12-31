//! docs/specs/stock-write-path: a stock shard's deferred flush is taken,
//! built without the shard and published; a failed build fails the shard,
//! whose translog still holds every operation.
// ARITH: test counters stay far below overflow; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;

use lucene_store::crashing_directory::CrashingDirectory;
use lucene_store::{ByteBuffersDirectory, Directory};
use oss_doc::mapping::Mapping;
use oss_shard_engine::Expect;
use oss_stock_engine::engine::{LocalShard, Schema, TakenFlush, build_flush};
use oss_stock_engine::translog::{MemDisk, TranslogDisk};

fn create(dir: &dyn Directory) -> LocalShard<'_> {
    let disk: Arc<dyn TranslogDisk> = Arc::new(MemDisk::new());
    let mapping = Mapping::parse(br#"{"properties":{"n":{"type":"integer"}}}"#).expect("mapping");
    let mut s = LocalShard::create(dir, disk, Schema::new(Arc::new(mapping)), 1, Box::new(|| 0))
        .expect("creates");
    s.set_ram_buffer_mb(0.05).expect("buffer");
    s.defer_flush(true);
    s
}

/// Indexes until a flush is due, and takes it; how many were indexed.
fn take(s: &mut LocalShard<'_>) -> (TakenFlush, usize) {
    let pad = "q".repeat(300);
    for i in 0..10_000 {
        let source = format!(r#"{{"n":{i},"pad":"{pad}"}}"#);
        s.index(
            &format!("d{i}"),
            source.as_bytes(),
            None,
            false,
            &Expect::default(),
        )
        .expect("indexed");
        if let Some(taken) = s.take_flush().expect("take") {
            return (taken, i + 1);
        }
    }
    panic!("no flush was ever due");
}

#[test]
fn a_taken_flush_published_is_searched_after_a_refresh() {
    let dir = ByteBuffersDirectory::new();
    let mut s = create(&dir);
    let (taken, n) = take(&mut s);
    assert!(!s.flush_stalled());
    s.publish_flush(build_flush(taken, &dir))
        .expect("published");
    s.defer_flush(false);
    s.refresh().expect("refresh");
    assert_eq!(s.shard().live_docs(), Some(u64::try_from(n).unwrap()));
    assert!(s.failure().is_none());
}

#[test]
fn a_failed_build_fails_the_shard() {
    let tmp = std::env::temp_dir().join(format!("stock-taken-failed-{}", std::process::id()));
    drop(std::fs::remove_dir_all(&tmp));
    std::fs::create_dir_all(&tmp).expect("tmp");
    let dir = CrashingDirectory::new(&tmp, 3);
    let mut s = create(&dir);
    let (taken, _) = take(&mut s);
    dir.crash_after(1);
    assert!(s.publish_flush(build_flush(taken, &dir)).is_err());
    assert!(s.failure().is_some(), "the shard failed");
    assert!(s.take_flush().is_err(), "and refuses what follows");
    drop(s);
    drop(std::fs::remove_dir_all(&tmp));
}
