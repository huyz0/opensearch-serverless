//! `collapse` over a shard of several segments: the first hit of each value, in order,
//! for a keyword and a number, for a document without a value, and while the window
//! grows to find enough groups.

use std::sync::Arc;

use lucene_analysis::Analyzer;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_reader::dsl::parse_chunks;
use oss_reader::search::{Hits, search};
use oss_reader::{OpenShard, open_shard};
use oss_testkit::index::{Spec, TAGS, blobs};

const DOCS: usize = 100;

fn shard() -> OpenShard<Emulator> {
    // Several segments, so a hit's segment is found by its document base.
    let spec = Spec::new("collapse", DOCS)
        .segments_of(7)
        .with_empty_keyword();
    let config = BudgetConfig::new(4 << 20)
        .with_pool(Pool::Transport, 4 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
    let store = Arc::new(PooledStore::new(Emulator::new(64 << 20, 1), buffers));
    for (key, bytes) in blobs("", &spec) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("page cache"));
    open_shard(store, cache, "", &spec.name, 0).expect("opens")
}

fn run(shard: &OpenShard<Emulator>, extra: &str) -> Result<Hits, String> {
    let body = format!(r#"{{"query":{{"match_all":{{}}}},{extra}}}"#);
    let source = parse_chunks([body.as_bytes()]).map_err(|e| e.into_failure().reason)?;
    search(shard, "idx", &source, &Analyzer::standard(None)).map_err(|e| format!("{:?}", e.failure))
}

fn docs(h: &Hits) -> Vec<i32> {
    h.hits.iter().map(|hit| hit.doc).collect()
}

#[test]
fn a_keyword_gives_the_first_hit_of_each_value() {
    let shard = shard();
    let got = run(&shard, r#""size":50,"collapse":{"field":"tag"}"#).expect("collapses");
    // Every document scores the same, so each tag's first hit is its lowest document.
    assert_eq!(docs(&got), (0..TAGS as i32).collect::<Vec<_>>());
    let page = run(&shard, r#""size":4,"from":2,"collapse":{"field":"tag"}"#).expect("page");
    assert_eq!(docs(&page), [2, 3, 4, 5]);
}

#[test]
fn a_number_gives_one_hit_a_value() {
    let shard = shard();
    let got = run(&shard, r#""size":9,"collapse":{"field":"n"}"#).expect("collapses");
    assert_eq!(docs(&got), (0..9).collect::<Vec<_>>());
}

#[test]
fn documents_without_a_value_are_one_group() {
    let shard = shard();
    let got = run(&shard, r#""size":9,"collapse":{"field":"e"}"#).expect("collapses");
    assert_eq!(docs(&got), [0]);
}

#[test]
fn the_window_grows_until_it_holds_enough_groups() {
    let shard = shard();
    // Sorted by tag, the first dozen hits are all of two tags; a window of three groups
    // needs more of them than four times its size.
    let got = run(
        &shard,
        r#""size":3,"sort":[{"tag":"asc"},{"n":"asc"}],"collapse":{"field":"tag"}"#,
    )
    .expect("collapses");
    // t0, t1 and t10 are the three least tags, each led by its lowest document.
    assert_eq!(docs(&got), [0, 1, 10]);
}

#[test]
fn collapse_refuses_what_it_cannot_group_by() {
    let shard = shard();
    for (field, want) in [
        (
            "nope",
            "no mapping found for `nope` in order to collapse on",
        ),
        ("x0", "no mapping found for `x0`"),
    ] {
        let said =
            run(&shard, &format!(r#""collapse":{{"field":"{field}"}}"#)).expect_err("refused");
        assert!(said.contains(want), "{field}: {said}");
    }
}
