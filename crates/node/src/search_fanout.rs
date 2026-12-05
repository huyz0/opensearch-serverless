//! How many shards of one search are asked at once
//! (`serverless.search.fanout.shards`).
//!
//! A search over many shards asks them in waves of this size, one worker
//! each. A larger size shortens a wide index's search by fewer waves, and
//! multiplies the worker threads, the in-flight blob reads and the request
//! buffers one search holds. The number of requests a search makes does not
//! change with it.

use oss_blob::BlobStore;
use oss_types::settings::{IntSetting, Scope, Setting};

use super::SearchService;

/// `serverless.search.fanout.shards`: the most shards one search asks at
/// once. The default is 16, the size of the node's storage buffer pool: a
/// wide cold search roughly halves, and searches queued behind it finish
/// sooner too; past the pool a wider fan-out gains nothing. Dynamic.
pub const FANOUT_SHARDS: IntSetting = IntSetting::new(
    "serverless.search.fanout.shards",
    16,
    1,
    64,
    Scope::Node,
    "The most shards one search asks at the same time. A wider fan-out \
     shortens a search over many shards and uses more threads and memory \
     at once; the number of storage requests is the same.",
)
.dynamic();

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[FANOUT_SHARDS.setting()];

impl<S: BlobStore + 'static> SearchService<S> {
    /// The most shards one search asks at once, by the setting: the
    /// cluster register's, else the node's, else 16.
    pub(super) fn fanout_shards(&self) -> usize {
        usize::try_from(self.node_int(&FANOUT_SHARDS)).map_or(16, |n| n.clamp(1, 64))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use lucene_store::page_cache::{PageCache, PageCacheConfig};
    use oss_blob::{Emulator, PooledStore};
    use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
    use oss_types::settings::{Live, Snapshot};

    use super::*;

    #[test]
    fn the_default_width_is_sixteen_and_eight_is_still_available() {
        let config = BudgetConfig::new(4 << 20)
            .with_pool(Pool::Transport, 1 << 20)
            .expect("fits");
        let budget = MemoryBudget::new(&config);
        let buffers =
            BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 1).expect("one buffer");
        let store = Arc::new(PooledStore::new(Emulator::new(1 << 20, 1), buffers));
        let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("cache"));
        let service = SearchService::new(store, cache, "", "n", &budget);
        assert_eq!(service.fanout_shards(), 16);
        let live = Arc::new(Live::new());
        assert!(service.set_settings(Arc::clone(&live), BTreeMap::new()));
        assert_eq!(service.fanout_shards(), 16);
        for (generation, value, expected) in [(1, Some("8"), 8), (2, Some("16"), 16), (3, None, 16)]
        {
            live.replace(Snapshot {
                generation,
                values: value
                    .map(|v| (FANOUT_SHARDS.key().to_owned(), v.to_owned()))
                    .into_iter()
                    .collect(),
            });
            assert_eq!(service.fanout_shards(), expected);
        }
        assert_eq!(service.store.store().meter().total(), 0);
    }
}
