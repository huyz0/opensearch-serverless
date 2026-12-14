//! `_termvectors` on a shard of the reader: an artificial document's vectors come back with the
//! mapping's analyzer, and a missing id is none.

use std::sync::Arc;

use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_reader::termvectors_api::{Doc, Want, shard_term_vectors};
use oss_reader::{OpenShard, open_shard};
use oss_testkit::index::{Spec, blobs};

fn shard() -> OpenShard<Emulator> {
    let spec = Spec::new("tv", 10).segments_of(5);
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

#[test]
fn a_given_document_has_its_terms_and_an_unknown_id_has_none() {
    let shard = shard();
    let given = shard_term_vectors(
        &shard,
        "tv",
        (Doc::Given(br#"{"x0":"alpha beta alpha"}"#), None),
        None,
        Want::default(),
        None,
    )
    .expect("answers")
    .expect("an artificial document is always found");
    let terms: Vec<_> = given
        .fields
        .iter()
        .flat_map(|f| f.vector.terms.iter().map(|t| t.term.clone()))
        .collect();
    assert!(!terms.is_empty());
    let none = shard_term_vectors(
        &shard,
        "tv",
        (Doc::Id("no-such-id"), None),
        None,
        Want::default(),
        None,
    )
    .expect("answers");
    assert!(none.is_none());
}
