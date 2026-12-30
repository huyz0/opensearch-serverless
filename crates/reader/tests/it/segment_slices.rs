//! An aggregation pass split into slices answers as an unsplit one does
//! (`serverless.search.segment_slices`), and a search for hits is one
//! collector over the segments in order whatever the setting.
//!
//! The equivalence tests are plain. The timing is ignored and prints its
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
use oss_reader::search_slices::{set_max_slices, splits};
use oss_reader::{OpenShard, open_shard};
use oss_testkit::index::{Spec, blobs};

const DOCS: usize = 120_000;

/// Held by each test that sets the process-wide slice count or reads the
/// split counter, so tests running at once do not see each other's.
static SETTING: std::sync::Mutex<()> = std::sync::Mutex::new(());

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

/// A search for hits answers the same at every setting and is never split:
/// one collector over the segments in order, as Lucene's `IndexSearcher`
/// without an executor. One test: the slice count is process-wide.
#[test]
fn a_search_for_hits_is_one_collector_whatever_the_setting() {
    let _setting = SETTING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let shard = shard();
    let before = splits();
    for body in BODIES {
        set_max_slices(1);
        let one = run(&shard, body);
        for n in [2, 8, 64] {
            set_max_slices(n);
            let many = run(&shard, body);
            assert_eq!(many.hits, one.hits, "{n} slices: {body}");
            assert_eq!(many.total, one.total, "{n} slices total: {body}");
            assert_eq!(many.exact, one.exact, "{n} slices exact: {body}");
            assert_eq!(many.max_score, one.max_score, "{n} slices max: {body}");
        }
    }
    set_max_slices(1);
    assert_eq!(splits(), before, "a search for hits was split");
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
    let _setting = SETTING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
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

fn p50_p90(mut times: Vec<Duration>) -> (Duration, Duration) {
    times.sort();
    (times[times.len() / 2], times[times.len() * 9 / 10])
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
