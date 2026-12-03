//! The blocks a commit push carries: pages of the commit's new files, stored
//! in the page cache before the reader's next open so it finds them.
//!
//! A block's key is `<file cache key>#<page number>`; one that does not parse
//! is dropped. The cache itself keeps a page already held, drops one too large
//! for a slot, and stores nothing without a disk tier.

use oss_blob::BlobStore;

use crate::search::SearchService;

impl<S: BlobStore + 'static> SearchService<S> {
    /// Stores each of `blocks` as a page of the page cache; gives how many
    /// bytes were offered for a key that parsed.
    pub fn take_blocks(&self, blocks: &[(String, Vec<u8>)]) -> u64 {
        let cache = self.block_cache();
        let mut offered = 0u64;
        for (key, bytes) in blocks {
            let Some((file, page)) = key.rsplit_once('#') else {
                continue;
            };
            let Ok(page) = page.parse::<u64>() else {
                continue;
            };
            if file.is_empty() {
                continue;
            }
            cache.insert_page(file, page, bytes);
            offered = offered.saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
        }
        offered
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use lucene_store::page_cache::{PageCache, PageCacheConfig};
    use oss_blob::{Emulator, PooledStore};
    use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};

    use crate::search::SearchService;

    fn service(dir: Option<&std::path::Path>) -> (SearchService<Emulator>, Arc<PageCache>) {
        let config = BudgetConfig::new(64 << 20)
            .with_pool(Pool::Transport, 4 << 20)
            .expect("fits")
            .with_pool(Pool::OpenIndexes, 32 << 20)
            .expect("fits");
        let budget = MemoryBudget::new(&config);
        let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
        let store = PooledStore::new(Emulator::new(64 << 20, 1), buffers);
        let cache = Arc::new(
            PageCache::new(PageCacheConfig {
                disk_dir: dir.map(std::path::Path::to_path_buf),
                disk_budget: 64 << 20,
                ..PageCacheConfig::default()
            })
            .expect("page cache"),
        );
        let service = SearchService::new(Arc::new(store), Arc::clone(&cache), "", "n1", &budget);
        (service, cache)
    }

    // docs/specs/commit-push-inline-blocks AC-4
    #[test]
    fn a_block_is_stored_as_a_page_and_a_held_page_is_not_replaced() {
        let dir = oss_testkit::TempDir::new("push-blocks");
        let (service, cache) = service(Some(dir.path()));
        let offered = service.take_blocks(&[("/i/0/t=1/f.cfs-100#3".to_owned(), vec![7; 40])]);
        assert_eq!(offered, 40);
        assert_eq!(
            cache.peek_page("/i/0/t=1/f.cfs-100", 3).as_deref(),
            Some(&[7u8; 40][..])
        );
        service.take_blocks(&[("/i/0/t=1/f.cfs-100#3".to_owned(), vec![9; 40])]);
        assert_eq!(
            cache.peek_page("/i/0/t=1/f.cfs-100", 3).as_deref(),
            Some(&[7u8; 40][..])
        );
    }

    // docs/specs/commit-push-inline-blocks AC-4
    #[test]
    fn a_block_with_an_unreadable_key_is_dropped_without_error() {
        let dir = oss_testkit::TempDir::new("push-blocks-bad");
        let (service, cache) = service(Some(dir.path()));
        let blocks = [
            ("no-page-number".to_owned(), vec![1; 8]),
            ("f#x".to_owned(), vec![1; 8]),
            ("#4".to_owned(), vec![1; 8]),
        ];
        assert_eq!(service.take_blocks(&blocks), 0);
        assert!(cache.peek_page("f", 0).is_none());
    }

    #[test]
    fn a_node_without_a_disk_tier_stores_nothing_and_does_not_fail() {
        let (service, cache) = service(None);
        service.take_blocks(&[("f#0".to_owned(), vec![1; 8])]);
        assert!(cache.peek_page("f", 0).is_none());
    }
}
