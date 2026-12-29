//! A shard's segments searched in slices answer as one collector does
//! (`serverless.search.segment_slices`), and run faster.
//!
//! The equivalence test is plain. The timing is ignored and prints its
//! numbers (provisional: in-process emulator, one machine):
//! `cargo test -p oss-reader --release --test it segment_slices:: -- --ignored --nocapture`.

// ARITH: test sizes are small constants.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use lucene_analysis::Analyzer;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_reader::dsl::parse_chunks;
use oss_reader::search::{Hits, search};
use oss_reader::search_slices::{set_escalation_micros, set_max_slices, splits};
use oss_reader::{OpenShard, open_shard};
use oss_testkit::index::{Spec, blobs};

const DOCS: usize = 120_000;

/// The shard's size: `DOCS`, or `SLICE_DOCS` for a timing run on a bigger one.
fn docs() -> usize {
    std::env::var("SLICE_DOCS")
        .ok()
        .and_then(|d| d.parse().ok())
        .unwrap_or(DOCS)
}

fn shard() -> OpenShard<Emulator> {
    let spec = Spec::new("slices", docs())
        .segments_of(10_000)
        .with_keywords(2)
        .with_texts(2);
    let config = BudgetConfig::new(64 << 20)
        .with_pool(Pool::Transport, 64 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
    let store = Arc::new(PooledStore::new(Emulator::new(1 << 30, 1), buffers));
    for (key, bytes) in blobs("", &spec) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("page cache"));
    open_shard(store, cache, "", &spec.name, 0).expect("opens")
}

fn run(shard: &OpenShard<Emulator>, body: &str) -> Hits {
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    search(shard, "idx", &source, &Analyzer::standard(None)).expect("searches")
}

const BODIES: &[&str] = &[
    r#"{"size":10,"query":{"match_all":{}}}"#,
    r#"{"size":10,"track_total_hits":true,"query":{"match":{"x0":"w3"}}}"#,
    r#"{"size":1000,"query":{"match":{"x0":"w3 u5"}}}"#,
    r#"{"size":10,"query":{"match":{"x0":"w3"}}}"#,
    r#"{"size":10,"track_total_hits":50,"query":{"match":{"x0":"w3"}}}"#,
    r#"{"size":25,"from":5,"query":{"bool":{"must":[{"match":{"x0":"w3"}}],"should":[{"match":{"x1":"u2"}}],"filter":[{"term":{"k0":"v3"}}]}}}"#,
    r#"{"size":10,"query":{"term":{"tag":"nosuchtag"}}}"#,
    r#"{"size":10,"track_total_hits":true,"sort":[{"n":"asc"}],"query":{"match":{"x0":"w3 u5 w1 u2"}}}"#,
    r#"{"size":50,"track_total_hits":true,"sort":[{"n":"desc"},{"k0":"asc"}],"query":{"bool":{"must":[{"match":{"x0":"w3"}}],"filter":[{"range":{"n":{"gte":1000}}}]}}}"#,
    r#"{"size":10,"sort":[{"k0":"asc"}],"query":{"match":{"x1":"u2"}}}"#,
];

/// Both settings in one test: the slice count is process-wide.
#[test]
fn slices_return_the_hits_and_totals_of_one_collector() {
    let shard = shard();
    // Every search splits as soon as it has searched a few segments, so the
    // equivalence is of searches that were cut, not of ones that were not.
    set_escalation_micros(0, 0);
    let before = splits();
    for body in BODIES {
        set_max_slices(1);
        let one = run(&shard, body);
        for n in [2, 3, 8, 64] {
            set_max_slices(n);
            let many = run(&shard, body);
            assert_eq!(many.hits, one.hits, "{n} slices: {body}");
            assert_eq!(many.total, one.total, "{n} slices total: {body}");
            assert_eq!(many.exact, one.exact, "{n} slices exact: {body}");
            assert_eq!(many.max_score, one.max_score, "{n} slices max: {body}");
        }
    }
    assert!(
        splits() > before,
        "no search was split: the equivalence above compared nothing"
    );
    // Searches that are not long keep their thread, whatever the setting.
    set_max_slices(8);
    set_escalation_micros(u64::MAX / 2, u64::MAX / 2);
    let before = splits();
    for body in BODIES {
        run(&shard, body);
    }
    assert_eq!(splits(), before, "a search split before it was long");
    set_max_slices(1);
    set_escalation_micros(500, 1_500);
}

/// Aggregations a slice split merges exactly (integer values, so sums are
/// exact): metrics, a `histogram` with a metric under it, `range` and
/// `filters`. A `terms` is not split and must answer as ever.
const AGGS: &[&str] = &[
    r#"{"size":0,"track_total_hits":true,"aggs":{"s":{"stats":{"field":"n"}},"a":{"avg":{"field":"n"}},"c":{"value_count":{"field":"n"}}}}"#,
    r#"{"size":0,"aggs":{"h":{"histogram":{"field":"n","interval":5000},"aggs":{"m":{"max":{"field":"n"}},"s":{"sum":{"field":"n"}}}}}}"#,
    r#"{"size":0,"query":{"match":{"x0":"w3"}},"aggs":{"h":{"histogram":{"field":"n","interval":20000,"min_doc_count":0}}}}"#,
    r#"{"size":0,"aggs":{"r":{"range":{"field":"n","ranges":[{"to":1000},{"from":1000,"to":50000},{"from":50000}]},"aggs":{"s":{"sum":{"field":"n"}}}}}}"#,
    r#"{"size":0,"aggs":{"f":{"filters":{"filters":{"a":{"term":{"k0":"v3"}},"b":{"match":{"x0":"w3"}}}},"aggs":{"mx":{"max":{"field":"n"}}}}}}"#,
    r#"{"size":0,"aggs":{"t":{"terms":{"field":"k0","size":5},"aggs":{"s":{"sum":{"field":"n"}}}}}}"#,
];

/// A split pass merges to the aggregations of an unsplit one.
#[test]
fn split_aggregations_equal_unsplit_ones() {
    let shard = shard();
    let mut split_some = false;
    for body in AGGS {
        set_max_slices(1);
        let one = run(&shard, body);
        for n in [2, 3, 8] {
            set_max_slices(n);
            let before = splits();
            let many = run(&shard, body);
            split_some |= splits() > before;
            assert_eq!(
                format!("{:?}", many.aggregations),
                format!("{:?}", one.aggregations),
                "{n} slices: {body}"
            );
            assert_eq!(many.total, one.total, "{n} slices total: {body}");
        }
    }
    set_max_slices(1);
    assert!(split_some, "no aggregation was split: nothing was compared");
    // Setting 1 never splits.
    let before = splits();
    for body in AGGS {
        run(&shard, body);
    }
    assert_eq!(splits(), before, "a pass split with the setting at 1");
}

/// Queries with a lot to scan: every match counted, and no pruning.
const HEAVY: &[&str] = &[
    r#"{"size":10,"track_total_hits":true,"query":{"match":{"x0":"w3 u5 w1 u2"}}}"#,
    r#"{"size":100,"track_total_hits":true,"query":{"bool":{"must":[{"match":{"x0":"w3"}}],"should":[{"match":{"x1":"u2"}},{"match":{"x1":"w4"}}],"filter":[{"range":{"n":{"gte":1000}}}]}}}"#,
    r#"{"size":10,"track_total_hits":true,"query":{"bool":{"filter":[{"range":{"n":{"gte":1000,"lt":900000}}}]}}}"#,
    r#"{"size":10,"track_total_hits":true,"sort":[{"n":"asc"}],"query":{"match":{"x0":"w3 u5 w1 u2"}}}"#,
    r#"{"size":50,"track_total_hits":true,"sort":[{"n":"desc"},{"k0":"asc"}],"query":{"bool":{"must":[{"match":{"x0":"w3"}}],"filter":[{"range":{"n":{"gte":1000}}}]}}}"#,
    r#"{"size":10,"sort":[{"k0":"asc"}],"query":{"match":{"x1":"u2"}}}"#,
    r#"{"size":10,"sort":[{"n":"desc"}],"query":{"match_all":{}}}"#,
];

fn p50_p90(mut times: Vec<Duration>) -> (Duration, Duration) {
    times.sort();
    (times[times.len() / 2], times[times.len() * 9 / 10])
}

#[test]
#[ignore = "a timing run; prints its numbers"]
fn timings() {
    let shard = shard();
    for body in BODIES.iter().chain(HEAVY) {
        for n in [1, 4] {
            set_max_slices(n);
            for _ in 0..3 {
                run(&shard, body);
            }
            let times: Vec<Duration> = (0..30)
                .map(|_| {
                    let t = Instant::now();
                    run(&shard, body);
                    t.elapsed()
                })
                .collect();
            let (p50, p90) = p50_p90(times);
            println!("{n} slices p50 {p50:?} p90 {p90:?}  {body}");
        }
    }
    set_max_slices(1);
}

#[test]
#[ignore = "a timing run; prints its numbers"]
fn agg_timings() {
    let shard = shard();
    for body in AGGS {
        for n in [1, 2, 4] {
            set_max_slices(n);
            for _ in 0..3 {
                run(&shard, body);
            }
            let times: Vec<Duration> = (0..30)
                .map(|_| {
                    let t = Instant::now();
                    run(&shard, body);
                    t.elapsed()
                })
                .collect();
            let (p50, p90) = p50_p90(times);
            println!("{n} slices p50 {p50:?} p90 {p90:?}  {body}");
        }
    }
    set_max_slices(1);
}

/// `clients` threads search in a loop for two seconds: throughput and the
/// latency a search sees, with slicing off and at 4.
#[test]
#[ignore = "a timing run; prints its numbers"]
fn under_load() {
    let shard = shard();
    for body in HEAVY.iter().take(2).chain(&BODIES[3..4]) {
        for clients in [1, 2, 4, 8] {
            for n in [1, 4] {
                set_max_slices(n);
                let stop = Instant::now() + Duration::from_secs(2);
                let all: Vec<Vec<Duration>> = std::thread::scope(|s| {
                    let handles: Vec<_> = (0..clients)
                        .map(|_| {
                            s.spawn(|| {
                                let mut times = Vec::new();
                                while Instant::now() < stop {
                                    let t = Instant::now();
                                    run(&shard, body);
                                    times.push(t.elapsed());
                                }
                                times
                            })
                        })
                        .collect();
                    handles
                        .into_iter()
                        .map(|h| h.join().expect("joins"))
                        .collect()
                });
                let times: Vec<Duration> = all.into_iter().flatten().collect();
                let done = times.len();
                let (p50, p90) = p50_p90(times);
                println!(
                    "{clients} clients, {n} slices: {} searches/s p50 {p50:?} p90 {p90:?}  {body}",
                    done / 2
                );
            }
        }
    }
    set_max_slices(1);
}
