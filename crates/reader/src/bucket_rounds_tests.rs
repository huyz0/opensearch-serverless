//! What the search code costs over a shard read from the bucket: the rounds
//! of requests fetching a response's hits, and the requests a two-pass
//! keyword `terms` makes. They belong to the reader because only a bucket
//! shard makes requests; the answers themselves are tested in oss-search.
//!
//! Tests; compiled only under `#[cfg(test)]` from the crate root.

// ARITH: test sizes are small constants; an overflow panics the test, which
// fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;

use lucene_analysis::Analyzer;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{BlobStore, Emulator, PooledStore, Rounds, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_testkit::index::{Spec, blobs, doc_source};

use crate::dsl::parse_chunks;
use crate::prefetch::OpenPrefetch;
use crate::response::write_response;
use crate::search::search;
use crate::shard_files::ShardFiles;
use crate::{open_located_with, open_shard};

#[test]
fn the_hits_of_a_cold_shard_are_fetched_in_one_round() {
    let spec = Spec::new("wide", 4000).segments_of(4000).padded(2000);
    let config = BudgetConfig::new(4 << 20)
        .with_pool(Pool::Transport, 4 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
    let store = Arc::new(PooledStore::new(
        Rounds::new(Emulator::new(64 << 20, 1)),
        buffers,
    ));
    for (key, bytes) in blobs("", &spec) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let cache = Arc::new(
        PageCache::new(PageCacheConfig {
            page_size: 4096,
            download_window: Some(4096),
            ..PageCacheConfig::default()
        })
        .expect("page cache"),
    );
    let shard = open_shard(store.clone(), cache, "", "wide", 0).expect("opens");
    let source =
        parse_chunks([br#"{"size":30,"query":{"term":{"tag":"t0"}}}"#.as_slice()]).expect("parses");
    let hits = search(&shard, "idx", &source, &Analyzer::standard(None)).expect("searches");
    store.store().reset(std::time::Duration::from_millis(20));
    let mut out = Vec::new();
    write_response(&mut out, &shard, "idx", "node", &hits, 0, &mut |_| Ok(())).expect("writes");
    let rounds = store.store();
    assert!(rounds.depth() <= 1, "{}", rounds.detail());
}

#[test]
fn the_hits_of_each_segment_are_fetched_in_the_segments_own_round() {
    let spec = Spec::new("wide", 4000).segments_of(2000).padded(2000);
    let config = BudgetConfig::new(4 << 20)
        .with_pool(Pool::Transport, 4 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
    let store = Arc::new(PooledStore::new(
        Rounds::new(Emulator::new(64 << 20, 1)),
        buffers,
    ));
    for (key, bytes) in blobs("", &spec) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let available = lucene_store::page_cache::demand_paging_available();
    assert!(
        available || std::env::var_os("OSS_TEST_REQUIRE_DEMAND_PAGING").is_none(),
        "OSS_TEST_REQUIRE_DEMAND_PAGING requires a host that permits userfaultfd"
    );
    for demand in [false, true].into_iter().filter(|on| !on || available) {
        let cache = Arc::new(
            PageCache::new(PageCacheConfig {
                page_size: 4096,
                download_window: Some(4096),
                demand_paging: demand,
                ..PageCacheConfig::default()
            })
            .expect("page cache"),
        );
        let shard = open_shard(store.clone(), cache, "", "wide", 0).expect("opens");
        let source = parse_chunks([br#"{"size":300,"query":{"term":{"tag":"t0"}}}"#.as_slice()])
            .expect("parses");
        let hits = search(&shard, "idx", &source, &Analyzer::standard(None)).expect("searches");
        assert_eq!(hits.hits.len(), 250);
        store.store().reset(std::time::Duration::from_millis(20));
        let mut out = Vec::new();
        write_response(&mut out, &shard, "idx", "node", &hits, 0, &mut |_| Ok(())).expect("writes");
        let body = String::from_utf8(out).expect("JSON");
        let mut ids = Vec::new();
        for hit in body.split("\"_id\":\"doc.").skip(1) {
            let (id, rest) = hit.split_once('"').expect("hit ID");
            let doc: usize = id.parse().expect("numeric ID");
            assert!(rest.contains(&format!("\"_source\":{}", doc_source(&spec, doc))));
            ids.push(doc);
        }
        ids.sort_unstable();
        assert_eq!(ids, (0..4000).step_by(16).collect::<Vec<_>>());
        let rounds = store.store();
        if demand {
            // Three merged reads across the two segments, all announced.
            assert_eq!(rounds.calls().len(), 3, "{}", rounds.detail());
            assert_eq!(rounds.depth(), 3, "{}", rounds.detail());
        } else {
            // The open fetched the files eagerly; response fetching needs no call.
            assert_eq!(rounds.calls().len(), 0, "{}", rounds.detail());
            assert_eq!(rounds.depth(), 0, "{}", rounds.detail());
        }
    }
}

#[test]
fn the_hits_of_the_response_and_its_top_hits_are_fetched_in_one_round() {
    let spec = Spec::new("wide", 4000).segments_of(4000).padded(2000);
    let config = BudgetConfig::new(4 << 20)
        .with_pool(Pool::Transport, 4 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
    let store = Arc::new(PooledStore::new(
        Rounds::new(Emulator::new(64 << 20, 1)),
        buffers,
    ));
    for (key, bytes) in blobs("", &spec) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let cache = Arc::new(
        PageCache::new(PageCacheConfig {
            page_size: 4096,
            download_window: Some(4096),
            ..PageCacheConfig::default()
        })
        .expect("page cache"),
    );
    let shard = open_shard(store.clone(), cache, "", "wide", 0).expect("opens");
    let source = parse_chunks([br#"{"size":20,"query":{"term":{"tag":"t0"}},
        "aggs":{"a":{"top_hits":{"size":20,"sort":[{"n":"desc"}]}},
                "b":{"top_hits":{"size":20,"from":20}}}}"#
        .as_slice()])
    .expect("parses");
    let hits = search(&shard, "idx", &source, &Analyzer::standard(None)).expect("searches");
    store.store().reset(std::time::Duration::from_millis(20));
    let mut out = Vec::new();
    write_response(&mut out, &shard, "idx", "node", &hits, 0, &mut |_| Ok(())).expect("writes");
    let rounds = store.store();
    // Three lists of 20 hits, announced together: still one round.
    assert!(rounds.depth() <= 1, "{}", rounds.detail());
    let together = rounds.calls().len();
    // The same hits listed twice cost no more requests than listed once.
    let again = parse_chunks([br#"{"size":20,"query":{"term":{"tag":"t0"}},
        "aggs":{"a":{"top_hits":{"size":20}},"b":{"top_hits":{"size":20}}}}"#
        .as_slice()])
    .expect("parses");
    let hits = search(&shard, "idx", &again, &Analyzer::standard(None)).expect("searches");
    store.store().reset(std::time::Duration::from_millis(20));
    let mut out = Vec::new();
    write_response(&mut out, &shard, "idx", "node", &hits, 0, &mut |_| Ok(())).expect("writes");
    let rounds = store.store();
    assert!(rounds.depth() <= 1, "{}", rounds.detail());
    assert!(rounds.calls().len() <= together, "{}", rounds.detail());
}

const DOCS: usize = 200;

fn body(terms: &str, subs: &str) -> String {
    format!(
        r#"{{"size":0,"aggs":{{"t":{{"terms":{{"field":"tag",{terms}}},"aggs":{{{subs}}}}}}}}}"#
    )
}

const HISTOGRAM: &str = r#""h":{"histogram":{"field":"n","interval":50}}"#;

/// The requests opening a cold shard with no prefetch and searching `body`
/// make: each file is fetched when first opened, and held while the shard is.
fn cold_search_requests(name: &str, body: &str) -> u64 {
    let config = BudgetConfig::new(4 << 20)
        .with_pool(Pool::Transport, 4 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 32).expect("fits");
    let store = Arc::new(PooledStore::new(
        Rounds::new(Emulator::new(64 << 20, 1)),
        buffers,
    ));
    let spec = Spec::new(name, DOCS)
        .segments_of(50)
        .with_texts(1)
        .with_keywords(1);
    for (key, bytes) in blobs("", &spec) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let before = store.store().meter().total();
    let (files, meta) = ShardFiles::open_with_meta(&store, "", name, 0).expect("locates");
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("page cache"));
    let shard = open_located_with(
        store.clone(),
        cache,
        "",
        name,
        0,
        files,
        meta,
        &OpenPrefetch::off(),
    )
    .expect("opens");
    let source = crate::dsl::parse_chunks([body.as_bytes()]).expect("parses");
    crate::search::search(
        &shard,
        "idx",
        &source,
        &lucene_analysis::Analyzer::standard(None),
    )
    .expect("searches");
    store.store().meter().total() - before
}

// AC-7
#[test]
fn the_second_pass_makes_no_request() {
    let one = body(r#""size":2,"shard_size":16"#, HISTOGRAM);
    let two = body(r#""size":2,"shard_size":15"#, HISTOGRAM);
    let one = cold_search_requests("two-pass-cost-1", &one);
    let two = cold_search_requests("two-pass-cost-2", &two);
    assert!(one > 0);
    assert_eq!(two, one);
}
