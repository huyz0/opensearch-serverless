//! What a cold shard costs to open and answer its first search, by the
//! read-ahead the reader runs: the open prefetch (on, off) and the page
//! cache's download window over a disk tier (none, a page, 1 MiB, 4 MiB).
//! Requests, round trips and bytes from the store, and the pages read ahead.
//!
//! `cargo test -p oss-reader --release --test it prefetch_costs:: -- --ignored --nocapture`
//! (provisional: in-process emulator, the test kit's one blob per file).

// ARITH: test sizes are small constants.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;

use lucene_analysis::Analyzer;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{BlobStore, Emulator, PooledStore, Rounds, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_reader::dsl::parse_chunks;
use oss_reader::prefetch::OpenPrefetch;
use oss_reader::search::search;
use oss_reader::{ShardFiles, open_located_with};
use oss_testkit::index::{Spec, blobs};

const BODIES: &[(&str, &str)] = &[
    ("match_all 10", r#"{"size":10,"query":{"match_all":{}}}"#),
    ("term x0 10", r#"{"size":10,"query":{"term":{"x0":"w3"}}}"#),
    ("sort n desc", r#"{"size":10,"sort":[{"n":"desc"}]}"#),
    (
        "range n",
        r#"{"size":10,"query":{"range":{"n":{"gte":1000,"lt":150000}}}}"#,
    ),
    (
        "agg terms tag",
        r#"{"size":0,"aggs":{"a":{"terms":{"field":"tag"}}}}"#,
    ),
    (
        "agg stats n",
        r#"{"size":0,"aggs":{"a":{"stats":{"field":"n"}}}}"#,
    ),
    (
        "agg histogram n",
        r#"{"size":0,"aggs":{"a":{"histogram":{"field":"n","interval":1000}}}}"#,
    ),
];

#[test]
#[ignore = "a measurement run; prints its numbers"]
fn cold_costs() {
    let spec = Spec::new("pcost", 200_000)
        .segments_of(20_000)
        .with_keywords(2)
        .with_texts(2);
    let spec = if std::env::var("SEPARATE").is_ok() {
        spec.separate_files()
    } else {
        spec
    };
    let only = std::env::var("ONLY").ok();
    let config = BudgetConfig::new(64 << 20)
        .with_pool(Pool::Transport, 64 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 64).expect("fits");
    let store = Arc::new(PooledStore::new(
        Rounds::new(Emulator::new(1 << 30, 1)),
        buffers,
    ));
    for (key, bytes) in blobs("", &spec) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let tmp = std::env::temp_dir().join(format!("prefetch-costs-{}", std::process::id()));
    let windows: [(&str, Option<usize>); 4] = [
        ("no disk", None),
        ("disk, 256K", Some(256 << 10)),
        ("disk, 1M", Some(1 << 20)),
        ("disk, 4M", Some(4 << 20)),
    ];
    for (name, body) in BODIES {
        if only.as_deref().is_some_and(|o| !name.contains(o)) {
            continue;
        }
        for (open_name, prefetch) in [
            ("on", OpenPrefetch::default()),
            ("off", OpenPrefetch::off()),
        ] {
            for (w_name, window) in windows {
                let cache = PageCache::new(PageCacheConfig {
                    disk_dir: window.map(|_| tmp.join(format!("{name}-{open_name}-{w_name}"))),
                    download_window: window,
                    ..PageCacheConfig::default()
                })
                .expect("page cache");
                let cache = Arc::new(cache);
                let rounds = store.store();
                rounds.reset(std::time::Duration::from_millis(20));
                let (r0, b0) = (rounds.meter().total(), rounds.meter().bytes_read());
                let (files, meta) =
                    ShardFiles::open_with_meta(&store, "", &spec.name, 0).expect("locates");
                let shard = open_located_with(
                    Arc::clone(&store),
                    Arc::clone(&cache),
                    "",
                    &spec.name,
                    0,
                    files,
                    meta,
                    &prefetch,
                )
                .expect("opens");
                let (r1, b1, d1) = (
                    rounds.meter().total(),
                    rounds.meter().bytes_read(),
                    rounds.depth(),
                );
                if std::env::var("DETAIL").is_ok() {
                    println!("{}", rounds.detail());
                }
                rounds.reset(std::time::Duration::from_millis(20));
                let source = parse_chunks([body.as_bytes()]).expect("parses");
                let started = std::time::Instant::now();
                search(&shard, "idx", &source, &Analyzer::standard(None)).expect("searches");
                let took = started.elapsed();
                let (r2, b2, d2) = (
                    rounds.meter().total(),
                    rounds.meter().bytes_read(),
                    rounds.depth(),
                );
                if std::env::var("DETAIL").is_ok() {
                    println!("search: {}", rounds.detail());
                }
                let stats = cache.stats();
                println!(
                    "{name:16} prefetch {open_name:3} {w_name:10}: open {:>3} req {:>9} B depth {d1:>2} | search {:>3} req {:>9} B depth {d2:>2} {took:>9.1?} | read ahead {:>4} pages",
                    r1 - r0,
                    b1 - b0,
                    r2 - r1,
                    b2 - b1,
                    stats.read_ahead_pages,
                );
            }
        }
    }
    let _ = std::fs::remove_dir_all(&tmp);
}
