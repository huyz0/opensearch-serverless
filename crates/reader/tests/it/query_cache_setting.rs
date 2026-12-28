//! A descriptor opting out of filter caching still returns the same hits.

use std::sync::Arc;

use lucene_analysis::Analyzer;
use lucene_search::query_cache_budget::node_stats;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_reader::dsl::parse_chunks;
use oss_reader::search::search;
use oss_reader::{OpenShard, open_shard};
use oss_testkit::index::{Spec, blobs};

fn shard(settings: &str) -> OpenShard<Emulator> {
    let config = BudgetConfig::new(4 << 20)
        .with_pool(Pool::Transport, 4 << 20)
        .expect("budget");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("buffers");
    let store = PooledStore::new(Emulator::new(64 << 20, 1), buffers);
    let spec = Spec::new("cache", 12_000)
        .segments_of(12_000)
        .with_settings(settings);
    for (key, bytes) in blobs("", &spec) {
        store
            .put(&key, &mut SliceSource::new(&bytes))
            .expect("fixture");
    }
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("cache"));
    open_shard(Arc::new(store), cache, "", "cache", 0).expect("opened")
}

#[test]
fn an_index_can_disable_its_segment_query_cache_without_changing_hits() {
    let query = br#"{"query":{"bool":{"filter":[{"terms":{"tag":["t0","t1"]}}]}}}"#;
    let source = parse_chunks([query.as_slice()]).expect("parses");
    let analyzer = Analyzer::standard(None);
    let repeated = |shard: &OpenShard<Emulator>| {
        let mut hits = None;
        for _ in 0..6 {
            let response = search(shard, "cache", &source, &analyzer).expect("search");
            hits = Some((
                response.total,
                response.hits.iter().map(|hit| hit.doc).collect::<Vec<_>>(),
            ));
        }
        hits.expect("searched")
    };

    let disabled = shard(r#"{"index":{"queries":{"cache":{"enabled":false}}}}"#);
    let before = node_stats().0;
    let without = repeated(&disabled);
    assert_eq!(
        node_stats().0,
        before,
        "opted-out searches insert no query results"
    );

    let default = shard("{}");
    let with = repeated(&default);
    assert_eq!(with, without);
    assert!(
        node_stats().0 > before,
        "default still caches a repeated filter"
    );
}
