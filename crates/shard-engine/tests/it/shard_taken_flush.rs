//! docs/specs/stock-write-path: a flush the writer defers is taken holding
//! the shard, built without it while documents keep arriving, and
//! published; nothing is lost or counted twice.
// ARITH: test counters stay far below overflow; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_store::crashing_directory::CrashingDirectory;
use lucene_store::{ByteBuffersDirectory, Directory};
use oss_doc::mapping::Mapping;
use oss_shard_engine::{Expect, Shard, TakenFlush, build_flush};

const VERSION: LuceneVersion = LuceneVersion {
    major: 10,
    minor: 4,
    bugfix: 0,
};

fn shard(dir: &dyn Directory) -> Shard<'_> {
    let mut w = IndexWriter::open(dir, Vec::new(), "Lucene104", VERSION).expect("writer");
    w.enable_explicit_documents().expect("explicit");
    let mapping = Mapping::parse(br#"{"properties":{}}"#).expect("mapping");
    let mut s = Shard::new(dir, w, mapping, 1, Box::new(|| 0)).expect("shard");
    s.set_ram_buffer_mb(0.05).expect("buffer");
    s
}

fn add(s: &mut Shard<'_>, from: usize, to: usize) {
    let pad = "z".repeat(300);
    for i in from..to {
        let source = format!(r#"{{"n":{i},"pad":"{pad}"}}"#);
        s.index(
            &format!("d{i}"),
            source.as_bytes(),
            false,
            &Expect::default(),
        )
        .expect("indexed");
    }
}

/// Adds documents until the writer defers a flush, and takes it.
fn fill_and_take(s: &mut Shard<'_>, next: &mut usize) -> TakenFlush {
    loop {
        add(s, *next, *next + 10);
        *next += 10;
        if let Some(taken) = s.take_flush().expect("take") {
            return taken;
        }
        assert!(*next < 10_000, "no flush was ever due");
    }
}

#[test]
fn a_taken_flush_built_while_documents_arrive_keeps_every_document() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    s.defer_flush(true);
    let mut next = 0;
    for _ in 0..3 {
        let taken = fill_and_take(&mut s, &mut next);
        assert!(
            s.take_flush().expect("in flight").is_none(),
            "one at a time"
        );
        let before = s.indexing_buffer_bytes();
        assert!(before >= taken.ram_bytes(), "the flush still counts");
        let built = std::thread::scope(|scope| {
            let build = scope.spawn(|| build_flush(taken, &dir));
            add(&mut s, next, next + 20);
            next += 20;
            build.join().expect("built")
        });
        s.publish_flush(built).expect("published");
    }
    s.defer_flush(false);
    s.refresh().expect("refresh");
    assert_eq!(s.live_docs(), Some(u64::try_from(next).unwrap()));
}

#[test]
fn updates_and_deletes_while_a_flush_builds_reach_its_documents() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    s.defer_flush(true);
    let mut next = 0;
    let taken = fill_and_take(&mut s, &mut next);
    let n = next;
    let built = std::thread::scope(|scope| {
        let build = scope.spawn(|| build_flush(taken, &dir));
        // Every other taken document updated, every fourth deleted.
        for i in (0..n).step_by(2) {
            let source = format!(r#"{{"n":{i},"pad":"updated"}}"#);
            s.index(
                &format!("d{i}"),
                source.as_bytes(),
                false,
                &Expect::default(),
            )
            .expect("updated");
        }
        for i in (1..n).step_by(4) {
            s.delete(&format!("d{i}"), &Expect::default())
                .expect("deleted");
        }
        build.join().expect("built")
    });
    s.publish_flush(built).expect("published");
    s.defer_flush(false);
    s.refresh().expect("refresh");
    let deleted = (1..n).step_by(4).count();
    assert_eq!(s.live_docs(), Some(u64::try_from(n - deleted).unwrap()));
    for i in 0..n {
        let got = s.get(&format!("d{i}"), false).expect("get");
        match i % 4 {
            0 | 2 => {
                let doc = got.expect("live");
                assert!(
                    String::from_utf8_lossy(&doc.source).contains("updated"),
                    "d{i}"
                );
            }
            1 => assert!(got.is_none(), "d{i} deleted"),
            _ => assert!(got.expect("live").source.len() > 300, "d{i} kept"),
        }
    }
}

#[test]
fn a_shard_that_did_not_defer_takes_nothing() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    s.defer_flush(true);
    let mut next = 0;
    let taken = fill_and_take(&mut s, &mut next);
    s.publish_flush(build_flush(taken, &dir))
        .expect("published");
    // A flush came due while deferring, then deferral ended: nothing to take.
    add(&mut s, next, next + 400);
    s.defer_flush(false);
    assert!(s.take_flush().expect("take").is_none());
}

#[test]
fn a_flush_in_flight_stalls_once_twice_the_buffer_waits_behind_it() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    assert!(!s.flush_stalled(), "nothing in flight");
    s.defer_flush(true);
    let mut next = 0;
    let taken = fill_and_take(&mut s, &mut next);
    assert!(!s.flush_stalled());
    while !s.flush_stalled() {
        add(&mut s, next, next + 10);
        next += 10;
        assert!(next < 10_000, "never stalled");
    }
    s.publish_flush(build_flush(taken, &dir))
        .expect("published");
    assert!(!s.flush_stalled(), "published");
    s.refresh().expect("refresh");
    assert_eq!(s.live_docs(), Some(u64::try_from(next).unwrap()));
}

#[test]
fn a_failed_build_is_refused_and_a_writer_without_deferral_flushes_in_place() {
    let tmp = std::env::temp_dir().join(format!("taken-flush-failed-{}", std::process::id()));
    drop(std::fs::remove_dir_all(&tmp));
    std::fs::create_dir_all(&tmp).expect("tmp");
    let dir = CrashingDirectory::new(&tmp, 7);
    let mut s = shard(&dir);
    // Not deferred: the adds flush in place, nothing is left to take.
    add(&mut s, 0, 400);
    assert!(s.take_flush().expect("take").is_none());
    s.defer_flush(true);
    let mut next = 400;
    let taken = fill_and_take(&mut s, &mut next);
    dir.crash_after(1);
    let failed = build_flush(taken, &dir);
    assert!(failed.is_err(), "the directory failed the build");
    assert!(s.publish_flush(failed).is_err());
    drop(s);
    drop(std::fs::remove_dir_all(&tmp));
}

#[test]
fn a_native_ann_shard_keeps_its_own_buffer() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    s.set_native_flush(std::sync::Arc::new(NoGate))
        .expect("gate");
    assert!(s.set_ram_buffer_mb(1.0).is_err());
    s.defer_flush(true);
    add(&mut s, 0, 400);
    assert!(s.take_flush().expect("take").is_none(), "never deferred");
}

struct NoGate;

impl oss_shard_engine::FlushGate for NoGate {
    fn limit(&self) -> u64 {
        u64::MAX
    }

    fn block_limit(&self) -> u64 {
        u64::MAX
    }

    fn reserve(&self, _: u64) -> Option<Box<dyn oss_shard_engine::FlushCredit>> {
        None
    }
}
