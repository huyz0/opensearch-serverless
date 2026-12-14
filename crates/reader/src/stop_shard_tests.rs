//! docs/specs/search-limits-in-shard: a search's cancel flag and `timeout`
//! reach the collecting loops of a shard.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

// ARITH: test sizes are small constants; an overflow panics the test, which
// fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use lucene_analysis::Analyzer;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_testkit::index::{Spec, blobs};

use crate::dsl::parse_chunks;
use crate::search::{Hits, ShardError, search};
use crate::stop::Control;
use crate::{OpenShard, open_shard};

const DOCS: usize = 300_000;

fn shard() -> OpenShard<Emulator> {
    let config = BudgetConfig::new(64 << 20)
        .with_pool(Pool::Transport, 64 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
    let store = PooledStore::new(Emulator::new(512 << 20, 1), buffers);
    let spec = Spec::new("big", DOCS).segments_of(DOCS);
    for (key, bytes) in blobs("", &spec) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("page cache"));
    open_shard(Arc::new(store), cache, "", "big", 0).expect("opens")
}

fn count(shard: &OpenShard<Emulator>) -> Result<Hits, ShardError> {
    let source = parse_chunks([
        br#"{"size":0,"track_total_hits":true,"query":{"match_all":{}}}"#.as_slice(),
    ])
    .expect("parses");
    search(shard, "idx", &source, &Analyzer::standard(None))
}

/// Reads every document with two aggregations: a scan, not a count from the
/// segments' own totals.
fn scan(shard: &OpenShard<Emulator>) -> Result<Hits, ShardError> {
    let source = parse_chunks([br#"{"size":0,"query":{"match_all":{}},"aggs":{"t":{"terms":{"field":"tag"}},"s":{"stats":{"field":"n"}}}}"#
        .as_slice()])
    .expect("parses");
    search(shard, "idx", &source, &Analyzer::standard(None))
}

#[test]
fn a_shard_without_limits_counts_every_document() {
    let shard = shard();
    assert_eq!(count(&shard).expect("searches").total, DOCS as u64);
    // A search with no limit and no cancel enters no scope at all.
    assert!(Control::new().enter_shard().is_none());
}

#[test]
fn a_spent_timeout_cuts_the_collection_inside_the_shard() {
    let shard = shard();
    let control = Control::new();
    control.set_timeout(1);
    std::thread::sleep(Duration::from_millis(5));
    let guard = control.enter_shard().expect("a limited search enters");
    let hits = count(&shard).expect("a timeout answers what was collected");
    assert!(hits.total < DOCS as u64, "counted {}", hits.total);
    assert!(guard.timed_out());
    drop(guard);
    assert!(control.collection_cut());
}

#[test]
fn a_spent_cancel_interval_stops_the_shard_with_an_error() {
    let shard = shard();
    let control = Control::new();
    control.set_cancel_after(1);
    std::thread::sleep(Duration::from_millis(5));
    let _guard = control.enter_shard().expect("a limited search enters");
    assert!(
        count(&shard).is_err(),
        "cancel_after cancels inside the shard"
    );
}

#[test]
fn a_cancel_inside_the_shard_stops_it_with_an_error() {
    let shard = shard();
    let control = Control::new();
    control.set_cancel_after(600_000);
    let guard = control.enter_shard().expect("a limited search enters");
    // A cancel after the shard began reaches it through the control.
    control.cancel();
    assert!(count(&shard).is_err(), "a cancelled shard fails");
    drop(guard);
}

#[test]
fn a_cancel_from_another_thread_ends_a_running_shard_within_a_few_windows() {
    let _window = crate::stop_tests::WINDOW
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let shard = shard();
    // The window the engine checks at: small, so a cancel is seen at once.
    crate::stop::set_check_docs(1_000);
    let uncancelled = {
        scan(&shard).expect("warms");
        let started = Instant::now();
        scan(&shard).expect("searches");
        started.elapsed()
    };
    // Timing on a loaded machine is noisy: one run in three ending early
    // shows the cancel reaches a running shard.
    let early = (0..3).any(|_| {
        let control = Control::new();
        control.set_cancel_after(600_000);
        let guard = control.enter_shard().expect("enters");
        let canceller = {
            let control = Arc::clone(&control);
            std::thread::spawn(move || {
                std::thread::sleep(uncancelled / 10);
                control.cancel();
            })
        };
        let started = Instant::now();
        // An aggregation answers what it had, the node turns the cancel into the
        // error; a scoring loop fails at once. Either way the shard ends early.
        drop(scan(&shard));
        let took = started.elapsed();
        canceller.join().expect("joins");
        drop(guard);
        took < uncancelled / 2
    });
    crate::stop::set_check_docs(0);
    assert!(
        early,
        "no cancel ended a shard before half of {uncancelled:?}"
    );
}
