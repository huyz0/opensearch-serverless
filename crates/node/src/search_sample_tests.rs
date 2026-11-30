//! A shard's vectors drawn into a reservoir.

use std::sync::Arc;

use lucene_codecs::field_infos::VectorSimilarityFunction;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_reader::knn::sample::Reservoir;
use oss_testkit::index::{Spec, blobs, doc_vector};

use super::SearchService;

fn service() -> SearchService<Emulator> {
    let config = BudgetConfig::new(64 << 20)
        .with_pool(Pool::Transport, 4 << 20)
        .expect("fits")
        .with_pool(Pool::OpenIndexes, 32 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
    let store = PooledStore::new(Emulator::new(64 << 20, 1), buffers);
    let spec = Spec::new("idx-a", 200).with_vectors(VectorSimilarityFunction::Euclidean);
    for (key, bytes) in blobs("", &spec) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("page cache"));
    SearchService::new(Arc::new(store), cache, "", "n1", &budget)
}

// docs/specs/knn-plugin-api AC-21
#[test]
fn every_live_vector_of_a_shard_is_offered() {
    let service = service();
    let mut reservoir = Reservoir::new(3, 1000, 7);
    service
        .sample_vectors("idx-a", 0, "v", &mut reservoir)
        .expect("sampled");
    let expected = (0..200).filter(|i| doc_vector(*i).is_some()).count();
    assert_eq!(reservoir.seen(), expected as u64);
    assert_eq!(reservoir.into_sample().len(), expected * 3);
}

// docs/specs/knn-plugin-api AC-21
#[test]
fn a_missing_index_and_a_wrong_dimension_are_refused() {
    let service = service();
    let mut reservoir = Reservoir::new(3, 10, 7);
    assert!(
        service
            .sample_vectors("nope", 0, "v", &mut reservoir)
            .is_err()
    );
    let mut wrong = Reservoir::new(4, 10, 7);
    assert!(service.sample_vectors("idx-a", 0, "v", &mut wrong).is_err());
    assert!(service.sample_vectors("idx-a", 9, "v", &mut wrong).is_err());
}
