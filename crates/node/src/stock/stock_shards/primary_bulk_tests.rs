//! Segments built after a bulk lets its copy go.
// ARITH: test counters stay far below overflow; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::atomic::Ordering;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use lucene_store::Directory;
use oss_stock_engine::engine::build_flush;
use oss_stock_wire::stats::CommonStatsFlags;
use oss_testkit::TempDir;
use oss_transport::actions::write::{BulkOperation, BulkRequest};
use oss_writer::index::Expect;

use super::super::data_plane::{Engine, INDEX};
use super::StockShards;
use super::primary_bulk::lock_bulk;
use super::shards::{lock, lock_now};
use super::tests::{assigned, index, shards, state};

/// A document about `bytes` long, so a small buffer fills in a few.
fn wide(id: &str, n: usize, bytes: usize) -> BulkOperation<'static> {
    BulkOperation {
        source: format!(r#"{{"n":{n},"pad":"{}"}}"#, "x".repeat(bytes)).into(),
        ..index(id, 0)
    }
}

#[test]
fn bulks_on_many_threads_with_refreshes_keep_every_document() {
    let root = TempDir::new("stock-bulk-taken");
    let engine = shards(&root);
    let copy = assigned(true, "new shard recovery", "a0");
    engine.open(&state(), &copy).unwrap();
    let slot = engine.slot(&copy.shard).unwrap();
    lock(&slot)
        .with(|s| s.set_ram_buffer_mb(0.05))
        .unwrap()
        .unwrap();
    let (threads, bulks, per) = (4, 12, 20);
    thread::scope(|scope| {
        for t in 0..threads {
            let engine = &engine;
            scope.spawn(move || {
                for b in 0..bulks {
                    let ops = (0..per)
                        .map(|d| wide(&format!("{t}-{b}-{d}"), d, 200))
                        .collect();
                    let answer = engine
                        .bulk(BulkRequest {
                            index: INDEX.into(),
                            shard: 0,
                            operations: ops,
                            // One bulk in four refreshes, which commits.
                            refresh: b % 4 == 3,
                            ..BulkRequest::default()
                        })
                        .unwrap();
                    assert!(answer.outcomes.iter().all(|o| o.failure.is_none()));
                }
            });
        }
    });
    let building = Arc::clone(&lock_now(&slot).building);
    assert!(!building.is_busy());
    assert!(
        building.builds.load(Ordering::Relaxed) > 0,
        "a bulk built a segment"
    );
    engine.refresh(&copy.shard).unwrap();
    let stats = engine.stats(&copy.shard, &CommonStatsFlags::all()).unwrap();
    assert_eq!(
        stats.docs.map(|d| d.count),
        Some(i64::try_from(threads * bulks * per).unwrap())
    );
    let dir = lock(&slot).directory().unwrap();
    let segments = dir
        .list_all()
        .unwrap()
        .iter()
        .filter(|f| f.ends_with(".si"))
        .count();
    assert!(
        segments > 1,
        "the small buffer flushed: {segments} segments"
    );
}

#[test]
fn a_build_in_flight_holds_back_all_but_bulks_until_it_publishes() {
    let root = TempDir::new("stock-bulk-wait");
    let engine = shards(&root);
    let copy = assigned(true, "new shard recovery", "a0");
    engine.open(&state(), &copy).unwrap();
    let slot = engine.slot(&copy.shard).unwrap();
    let pad = "y".repeat(400);
    let add = |from: usize, to: usize| {
        lock_now(&slot).with(|s| {
            for i in from..to {
                let source = format!(r#"{{"n":{i},"pad":"{pad}"}}"#);
                s.index(
                    &i.to_string(),
                    source.as_bytes(),
                    None,
                    false,
                    &Expect::default(),
                )
                .unwrap();
            }
        });
    };
    let taken = {
        let mut held = lock(&slot);
        held.with(|s| {
            s.set_ram_buffer_mb(0.05).unwrap();
            s.defer_flush(true);
        });
        drop(held);
        add(0, 200);
        let mut held = lock(&slot);
        let taken = held.with(|s| s.take_flush()).unwrap().unwrap().unwrap();
        held.with(|s| s.defer_flush(false));
        held.building.set(true);
        taken
    };
    // Not stalled: a bulk locks at once.
    drop(lock_bulk(&slot));
    let (sent, waited) = mpsc::sync_channel(2);
    thread::scope(|scope| {
        let slot = &slot;
        let first = sent.clone();
        scope.spawn(move || {
            drop(lock(slot));
            first.send("lock").unwrap();
        });
        assert!(waited.recv_timeout(Duration::from_millis(100)).is_err());
        // Twice the buffer arrives behind the flush: the next bulk waits.
        add(200, 600);
        assert_eq!(lock_now(slot).with(|s| s.flush_stalled()), Some(true));
        scope.spawn(move || {
            drop(lock_bulk(slot));
            sent.send("bulk").unwrap();
        });
        assert!(waited.recv_timeout(Duration::from_millis(100)).is_err());
        let dir = lock_now(slot).directory().unwrap();
        let built = build_flush(taken, &dir);
        let mut held = lock_now(slot);
        held.with(|s| s.publish_flush(built)).unwrap().unwrap();
        held.building.set(false);
        drop(held);
        let mut woke = [waited.recv().unwrap(), waited.recv().unwrap()];
        woke.sort_unstable();
        assert_eq!(woke, ["bulk", "lock"]);
    });
    engine.refresh(&copy.shard).unwrap();
    let stats = engine.stats(&copy.shard, &CommonStatsFlags::all()).unwrap();
    assert_eq!(stats.docs.map(|d| d.count), Some(600));
}

fn send(
    engine: &StockShards,
    ops: Vec<BulkOperation<'static>>,
    refresh: bool,
) -> Vec<Option<String>> {
    engine
        .bulk(BulkRequest {
            index: INDEX.into(),
            shard: 0,
            operations: ops,
            refresh,
            ..BulkRequest::default()
        })
        .unwrap()
        .outcomes
        .into_iter()
        .map(|o| o.failure)
        .collect()
}

#[test]
fn while_a_bulk_builds_other_bulks_apply_and_a_refresh_waits_for_it() {
    let root = TempDir::new("stock-bulk-paused");
    let engine = shards(&root);
    let copy = assigned(true, "new shard recovery", "a0");
    engine.open(&state(), &copy).unwrap();
    let slot = engine.slot(&copy.shard).unwrap();
    lock(&slot)
        .with(|s| s.set_ram_buffer_mb(0.5))
        .unwrap()
        .unwrap();
    let building = Arc::clone(&lock_now(&slot).building);
    let (started, on_start) = mpsc::sync_channel(1);
    let (go, on_go) = mpsc::sync_channel(1);
    *building.pause.lock().unwrap() = Some((started, on_go));
    let (sent, done) = mpsc::sync_channel(8);
    let ops = |from: usize, to: usize| -> Vec<BulkOperation<'static>> {
        (from..to).map(|i| wide(&i.to_string(), i, 200)).collect()
    };
    let paused = std::sync::atomic::AtomicBool::new(false);
    thread::scope(|scope| {
        let (engine, s1, paused) = (&engine, sent.clone(), &paused);
        // Small bulks until one takes a flush and holds in its build.
        let builder = scope.spawn(move || {
            let mut next = 0;
            while !paused.load(Ordering::Relaxed) {
                assert!(
                    send(engine, ops(next, next + 20), false)
                        .iter()
                        .all(Option::is_none)
                );
                next += 20;
                assert!(next < 100_000, "no flush came due");
            }
            s1.send("builder").unwrap();
            next
        });
        on_start.recv().unwrap();
        paused.store(true, Ordering::Relaxed);
        assert!(building.is_busy());
        assert_eq!(lock_now(&slot).with(|s| s.flush_stalled()), Some(false));
        // Another bulk applies while the segment builds.
        assert!(
            send(engine, ops(1_000_000, 1_000_020), false)
                .iter()
                .all(Option::is_none)
        );
        let s2 = sent.clone();
        let shard = copy.shard.clone();
        scope.spawn(move || {
            engine.refresh(&shard).unwrap();
            s2.send("refresh").unwrap();
        });
        // A refresh bulk of conflicts alone: it adds nothing, takes no
        // flush and commits once the build is published.
        let s3 = sent.clone();
        scope.spawn(move || {
            let mut create = wide("0", 0, 10);
            create.require_absent = true;
            let failures = send(engine, vec![create], true);
            assert!(
                failures[0]
                    .as_deref()
                    .is_some_and(|f| f.contains("version conflict"))
            );
            s3.send("refresh bulk").unwrap();
        });
        assert!(
            done.recv_timeout(Duration::from_millis(200)).is_err(),
            "all wait"
        );
        go.send(()).unwrap();
        let mut woke: Vec<_> = (0..3).map(|_| done.recv().unwrap()).collect();
        woke.sort_unstable();
        assert_eq!(woke, ["builder", "refresh", "refresh bulk"]);
        let indexed = builder.join().unwrap() + 20;
        assert!(!building.is_busy());
        assert!(engine.slot(&copy.shard).is_some(), "the copy is still held");
        engine.refresh(&copy.shard).unwrap();
        let stats = engine.stats(&copy.shard, &CommonStatsFlags::all()).unwrap();
        assert_eq!(
            stats.docs.map(|d| d.count),
            Some(i64::try_from(indexed).unwrap())
        );
    });
}

#[test]
fn a_bulk_answers_once_its_sync_without_the_copy_persisted_it() {
    let root = TempDir::new("stock-bulk-sync");
    let engine = shards(&root);
    let copy = assigned(true, "new shard recovery", "a0");
    engine.open(&state(), &copy).unwrap();
    let slot = engine.slot(&copy.shard).unwrap();
    for b in 0..3 {
        let answer = engine
            .bulk(BulkRequest {
                index: INDEX.into(),
                shard: 0,
                operations: (0..5).map(|d| wide(&format!("{b}-{d}"), d, 10)).collect(),
                ..BulkRequest::default()
            })
            .unwrap();
        assert!(answer.outcomes.iter().all(|o| o.failure.is_none()));
        let stats = lock_now(&slot).with(|s| s.seq_no_stats()).unwrap();
        assert_eq!(stats.local_checkpoint, stats.max_seq_no, "bulk {b}");
        assert_eq!(stats.max_seq_no, 5 * b + 4);
        let synced = lock_now(&slot)
            .with(|s| s.synced_global_checkpoint())
            .unwrap();
        assert_eq!(
            synced, stats.max_seq_no,
            "one copy: the global checkpoint is synced"
        );
    }
}

#[test]
fn while_a_bulk_syncs_without_the_copy_another_applies_and_it_answers_after() {
    let root = TempDir::new("stock-bulk-sync-paused");
    let engine = shards(&root);
    let copy = assigned(true, "new shard recovery", "a0");
    engine.open(&state(), &copy).unwrap();
    let slot = engine.slot(&copy.shard).unwrap();
    let building = Arc::clone(&lock_now(&slot).building);
    let (started, on_start) = mpsc::sync_channel(1);
    let (go, on_go) = mpsc::sync_channel(1);
    *building.sync_pause.lock().unwrap() = Some((started, on_go));
    let ops = |from: usize| -> Vec<BulkOperation<'static>> {
        (from..from + 5)
            .map(|i| wide(&i.to_string(), i, 10))
            .collect()
    };
    let (sent, done) = mpsc::sync_channel(1);
    thread::scope(|scope| {
        let engine = &engine;
        scope.spawn(move || {
            assert!(send(engine, ops(0), false).iter().all(Option::is_none));
            sent.send(()).unwrap();
        });
        on_start.recv().unwrap();
        // The first bulk's fsync is held: the copy is free for another.
        assert!(send(engine, ops(100), false).iter().all(Option::is_none));
        assert!(done.try_recv().is_err(), "the first has not answered");
        let stats = lock_now(&slot).with(|s| s.seq_no_stats()).unwrap();
        assert_eq!(stats.max_seq_no, 9);
        assert_eq!(
            stats.local_checkpoint, -1,
            "the first bulk's operations are not yet marked persisted"
        );
        go.send(()).unwrap();
        done.recv().unwrap();
    });
    let stats = lock_now(&slot).with(|s| s.seq_no_stats()).unwrap();
    assert_eq!(stats.local_checkpoint, 9);
}
