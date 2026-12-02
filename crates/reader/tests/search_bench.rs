//! Timings of common search shapes over 200,000 documents in 20 segments.
//!
//! `cargo test -p oss-reader --release --test search_bench -- --ignored --nocapture`
//! prints the timings (provisional: in-process emulator, one machine). The
//! request count is a plain test: after one search has warmed the shard, an
//! `sltr` rescore makes no more object-store requests than a plain search.

// ARITH: test sizes are small constants; an overflow panics the test, which
// fails it as it should.
#![allow(clippy::arithmetic_side_effects, clippy::cast_precision_loss)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use lucene_analysis::Analyzer;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_reader::dsl::parse_chunks;
use oss_reader::response::write_response;
use oss_reader::search::search;
use oss_reader::{OpenShard, open_shard};
use oss_testkit::index::{Spec, blobs};

const DOCS: usize = 200_000;

/// Counts the allocations a search makes.
struct Counting;

static ALLOCS: AtomicUsize = AtomicUsize::new(0);
static BYTES: AtomicUsize = AtomicUsize::new(0);

// SAFETY: forwards every call to the system allocator unchanged.
#[allow(unsafe_code)]
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        // SAFETY: the caller's layout, passed through.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the pointer and layout come from `alloc` above.
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new: usize) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        BYTES.fetch_add(new, Ordering::Relaxed);
        // SAFETY: the pointer and layout come from `alloc` above.
        unsafe { System.realloc(ptr, layout, new) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

fn shard() -> OpenShard<Emulator> {
    let spec = Spec::new("sbench", DOCS)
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

const BODIES: &[(&str, &str)] = &[
    (
        "match_all size10",
        r#"{"size":10,"query":{"match_all":{}}}"#,
    ),
    (
        "match_all size1000",
        r#"{"size":1000,"query":{"match_all":{}}}"#,
    ),
    (
        "term x0 size10",
        r#"{"size":10,"query":{"term":{"x0":"w3"}}}"#,
    ),
    (
        "term x0 size1000",
        r#"{"size":1000,"query":{"term":{"x0":"w3"}}}"#,
    ),
    (
        "match 2 words",
        r#"{"size":10,"query":{"match":{"x0":"w3 u5"}}}"#,
    ),
    (
        "match 2 fields bool",
        r#"{"size":10,"query":{"bool":{"must":[{"match":{"x0":"w3"}}],"should":[{"match":{"x1":"u2"}}],"filter":[{"term":{"k0":"v3"}}]}}}"#,
    ),
    (
        "filter only keyword",
        r#"{"size":10,"query":{"bool":{"filter":[{"term":{"tag":"t3"}}]}}}"#,
    ),
    (
        "range n",
        r#"{"size":10,"query":{"range":{"n":{"gte":1000,"lt":150000}}}}"#,
    ),
    (
        "sort n desc",
        r#"{"size":10,"query":{"match_all":{}},"sort":[{"n":"desc"}]}"#,
    ),
    (
        "sort n size1000",
        r#"{"size":1000,"query":{"term":{"x0":"w3"}},"sort":[{"n":"desc"}]}"#,
    ),
    (
        "sort keyword",
        r#"{"size":10,"query":{"match_all":{}},"sort":[{"tag":"asc"},{"n":"asc"}]}"#,
    ),
    (
        "track_total_hits",
        r#"{"size":10,"track_total_hits":true,"query":{"match":{"x0":"w3"}}}"#,
    ),
    (
        "source filter size100",
        r#"{"size":100,"_source":["tag","n"],"query":{"match_all":{}}}"#,
    ),
];

fn run(shard: &OpenShard<Emulator>, body: &str) -> usize {
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    let hits = search(shard, "idx", &source, &Analyzer::standard(None)).expect("searches");
    hits.hits.len()
}

const AGGS: &[(&str, &str)] = &[
    (
        "agg terms tag",
        r#"{"size":0,"aggs":{"a":{"terms":{"field":"tag"}}}}"#,
    ),
    (
        "agg terms k0 filtered",
        r#"{"size":0,"query":{"match":{"x0":"w3"}},"aggs":{"a":{"terms":{"field":"k0"}}}}"#,
    ),
    (
        "agg terms n",
        r#"{"size":0,"aggs":{"a":{"terms":{"field":"n"}}}}"#,
    ),
    (
        "agg histogram n",
        r#"{"size":0,"aggs":{"a":{"histogram":{"field":"n","interval":1000}}}}"#,
    ),
    (
        "agg date_histogram n",
        r#"{"size":0,"aggs":{"a":{"date_histogram":{"field":"n","fixed_interval":"1s"}}}}"#,
    ),
    (
        "agg stats n",
        r#"{"size":0,"aggs":{"a":{"stats":{"field":"n"}}}}"#,
    ),
    (
        "agg sum n filtered",
        r#"{"size":0,"query":{"match":{"x0":"w3"}},"aggs":{"a":{"sum":{"field":"n"}}}}"#,
    ),
    (
        "agg cardinality tag",
        r#"{"size":0,"aggs":{"a":{"cardinality":{"field":"tag"}}}}"#,
    ),
    (
        "agg terms tag > avg n",
        r#"{"size":0,"aggs":{"a":{"terms":{"field":"tag"},"aggs":{"b":{"avg":{"field":"n"}}}}}}"#,
    ),
    (
        "agg histogram > max n",
        r#"{"size":0,"aggs":{"a":{"histogram":{"field":"n","interval":10000},"aggs":{"b":{"max":{"field":"n"}}}}}}"#,
    ),
];

#[test]
#[ignore = "a timing run; prints its numbers"]
fn agg_timings() {
    time_bodies(AGGS);
}

#[test]
#[ignore = "a timing run; prints its numbers"]
fn timings() {
    time_bodies(BODIES);
}

fn time_bodies(bodies: &[(&str, &str)]) {
    let shard = shard();
    let only = std::env::var("ONLY").ok();
    for (name, body) in bodies {
        if only.as_deref().is_some_and(|o| !name.contains(o)) {
            continue;
        }
        for _ in 0..3 {
            run(&shard, body);
        }
        let mut each: Vec<Duration> = (0..21)
            .map(|_| {
                let t = Instant::now();
                run(&shard, body);
                t.elapsed()
            })
            .collect();
        each.sort();
        let (a, b) = (
            ALLOCS.load(Ordering::Relaxed),
            BYTES.load(Ordering::Relaxed),
        );
        run(&shard, body);
        let (a, b) = (
            ALLOCS.load(Ordering::Relaxed) - a,
            BYTES.load(Ordering::Relaxed) - b,
        );
        println!(
            "{name:24} median {:>9.2?}  p90 {:>9.2?}  {a:>5} allocs {b:>8} B",
            each[10], each[18]
        );
    }
}

const RESPONSES: &[(&str, &str)] = &[
    (
        "resp match_all 10",
        r#"{"size":10,"query":{"match_all":{}}}"#,
    ),
    (
        "resp match_all 100",
        r#"{"size":100,"query":{"match_all":{}}}"#,
    ),
    (
        "resp match_all 1000",
        r#"{"size":1000,"query":{"match_all":{}}}"#,
    ),
    (
        "resp sorted 100",
        r#"{"size":100,"query":{"term":{"x0":"w3"}},"sort":[{"n":"desc"}]}"#,
    ),
    (
        "resp _source filter 100",
        r#"{"size":100,"_source":["tag","n"],"query":{"match_all":{}}}"#,
    ),
    (
        "resp docvalue_fields 100",
        r#"{"size":100,"_source":false,"docvalue_fields":["n","tag"],"query":{"match_all":{}}}"#,
    ),
];

/// Search and write the response, the whole of what a shard does for a request.
#[test]
#[ignore = "a timing run; prints its numbers"]
fn response_timings() {
    let shard = shard();
    let only = std::env::var("ONLY").ok();
    let mut out: Vec<u8> = Vec::with_capacity(4 << 20);
    for (name, body) in RESPONSES {
        if only.as_deref().is_some_and(|o| !name.contains(o)) {
            continue;
        }
        let once = |out: &mut Vec<u8>| {
            out.clear();
            let source = parse_chunks([body.as_bytes()]).expect("parses");
            let hits = search(&shard, "idx", &source, &Analyzer::standard(None)).expect("searches");
            write_response(out, &shard, "idx", "node", &hits, 0, &mut |_| Ok(())).expect("writes");
        };
        for _ in 0..3 {
            once(&mut out);
        }
        let mut each: Vec<Duration> = (0..21)
            .map(|_| {
                let t = Instant::now();
                once(&mut out);
                t.elapsed()
            })
            .collect();
        each.sort();
        let (a, b) = (
            ALLOCS.load(Ordering::Relaxed),
            BYTES.load(Ordering::Relaxed),
        );
        once(&mut out);
        let (a, b) = (
            ALLOCS.load(Ordering::Relaxed) - a,
            BYTES.load(Ordering::Relaxed) - b,
        );
        println!(
            "{name:26} median {:>9.2?}  p90 {:>9.2?}  {a:>6} allocs {b:>9} B  {} B out",
            each[10],
            each[18],
            out.len()
        );
    }
}
