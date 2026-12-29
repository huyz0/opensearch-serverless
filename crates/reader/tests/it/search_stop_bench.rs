//! What checking a search's limits inside a shard costs, and how soon a cancel
//! ends the shards: docs/specs/search-limits-in-shard.
//!
//! `cargo test -p oss-reader --release --test it search_stop_bench:: -- --ignored --nocapture`
//! prints the timings (provisional: in-process emulator, one machine). The
//! fast test checks only that the shard counts every document with no limit.

// ARITH: test sizes are small constants; an overflow panics the test, which
// fails it as it should.
#![allow(clippy::arithmetic_side_effects, clippy::cast_precision_loss)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use lucene_analysis::Analyzer;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_reader::dsl::parse_chunks;
use oss_reader::search::{Hits, ShardError, search};
use oss_reader::stop::Control;
use oss_reader::{OpenShard, open_shard};
use oss_testkit::index::{Spec, blobs};

/// The window the run under test checks at.
static WINDOW: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

fn set_check_docs(n: i32) {
    WINDOW.store(n, std::sync::atomic::Ordering::Relaxed);
}

fn window() -> i32 {
    WINDOW.load(std::sync::atomic::Ordering::Relaxed)
}

const DOCS: usize = 1_000_000;

fn shard() -> OpenShard<Emulator> {
    let config = BudgetConfig::new(256 << 20)
        .with_pool(Pool::Transport, 256 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
    let store = PooledStore::new(Emulator::new(1 << 30, 1), buffers);
    let spec = Spec::new("big", DOCS).segments_of(250_000).with_texts(1);
    for (key, bytes) in blobs("", &spec) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("page cache"));
    open_shard(Arc::new(store), cache, "", "big", 0).expect("opens")
}

/// Every document is read by two aggregations.
const AGGS: &str = r#"{"size":0,"track_total_hits":true,"query":{"match_all":{}},"aggs":{"t":{"terms":{"field":"tag"}},"s":{"stats":{"field":"n"}}}}"#;
/// Every document is scored: all fifty words, the exact total wanted.
const SCORED: &str = r#"{"size":10,"track_total_hits":true,"query":{"match":{"x0":"w0 w1 w2 w3 w4 w5 w6 w7 w8 w9 w10 w11 w12 w13 w14 w15 w16 w17 w18 w19 w20 w21 w22 w23 w24 w25 w26 w27 w28 w29 w30 w31 w32 w33 w34 w35 w36 w37 w38 w39 w40 w41 w42 w43 w44 w45 w46 w47 w48 w49"}}}"#;

fn run(shard: &OpenShard<Emulator>, body: &str) -> Result<Hits, ShardError> {
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    search(shard, "idx", &source, &Analyzer::standard(None))
}

#[test]
fn a_shard_with_no_limit_counts_every_document() {
    let shard = shard();
    assert_eq!(run(&shard, AGGS).expect("searches").total, DOCS as u64);
}

fn median(mut runs: Vec<Duration>) -> Duration {
    runs.sort();
    runs[runs.len() / 2]
}

/// Median time of `body` on `shard`, under the limits of `control` when given.
fn timed(shard: &OpenShard<Emulator>, body: &str, control: Option<&Control>) -> Duration {
    let one = || {
        let _guard = control.and_then(|c| c.enter_shard(window));
        let started = Instant::now();
        run(shard, body).expect("searches");
        started.elapsed()
    };
    one();
    median((0..15).map(|_| one()).collect())
}

#[test]
#[ignore = "prints timings"]
fn per_document_cost_of_the_checks() {
    let shard = shard();
    for (name, body) in [("two aggregations", AGGS), ("scored, every word", SCORED)] {
        set_check_docs(0);
        let none = timed(&shard, body, None);
        println!("{name}: no limit {none:?} ({:.2} ns/doc)", ns(none));
        for n in [0, 64, 256, 1024, 4096, 16_384, 65_536] {
            set_check_docs(n);
            let control = Control::new();
            control.set_cancel_after(600_000);
            control.set_timeout(600_000);
            let took = timed(&shard, body, Some(&control));
            println!(
                "{name}: N={n:<6} {took:?} ({:.2} ns/doc, {:+.1}% against no limit)",
                ns(took),
                (took.as_secs_f64() / none.as_secs_f64() - 1.0) * 100.0
            );
        }
    }
    set_check_docs(0);
}

fn ns(d: Duration) -> f64 {
    d.as_nanos() as f64 / DOCS as f64
}

/// Runs `body` on `shards` threads under one control, cancels it `after`
/// into the run, and returns the time from the cancel until the last thread
/// ended.
fn cancelled_after(
    shard: &OpenShard<Emulator>,
    body: &str,
    shards: usize,
    after: Duration,
) -> Duration {
    let control = Control::new();
    control.set_cancel_after(600_000);
    let ended = std::sync::Mutex::new(Vec::new());
    let mut cancelled_at = None;
    std::thread::scope(|scope| {
        for _ in 0..shards {
            scope.spawn(|| {
                let _guard = control.enter_shard(window);
                let _ = run(shard, body);
                ended.lock().expect("lock").push(Instant::now());
            });
        }
        std::thread::sleep(after);
        cancelled_at = Some(Instant::now());
        control.cancel();
    });
    let last = ended
        .lock()
        .expect("lock")
        .iter()
        .copied()
        .max()
        .expect("ran");
    last.saturating_duration_since(cancelled_at.expect("cancelled"))
}

#[test]
#[ignore = "prints timings"]
fn time_from_a_cancel_to_the_shards_ending() {
    let shard = shard();
    for (name, body) in [("two aggregations", AGGS), ("scored, every word", SCORED)] {
        set_check_docs(0);
        let whole = timed(&shard, body, None);
        let after = whole / 5;
        println!(
            "{name}: one shard runs {whole:?}; cancelled at {after:?}, without a check inside the \
             shard it would end {:?} later",
            whole.saturating_sub(after)
        );
        for shards in [1, 4, 16] {
            for n in [0, 1024, 16_384] {
                set_check_docs(n);
                let runs: Vec<Duration> = (0..7)
                    .map(|_| cancelled_after(&shard, body, shards, after))
                    .collect();
                let worst = runs.iter().max().copied().expect("ran");
                println!(
                    "{name}: {shards:>2} shards, N={n:<6} cancel to end: median {:?}, worst {worst:?}",
                    median(runs)
                );
            }
        }
    }
    set_check_docs(0);
}
