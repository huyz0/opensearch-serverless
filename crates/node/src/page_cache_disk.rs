//! The node's page cache, with a disk tier when one is configured.
//!
//! The tier keeps the pages a read fetched, so a later read of them makes no
//! request, and counts reads per page. Its page records live in memory:
//! one for every page its budget could hold, charged to `open_indexes` at
//! start and held for the node's life.

use std::sync::Arc;

use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_mem::{MemoryBudget, Pool, Reservation};

use crate::assemble::{AssembleError, Config};

/// Bytes a page record costs in memory, rounded up from what the tier
/// reports (`PageCache::stats().disk_metadata_bytes` per page held).
const RECORD_BYTES: u64 = 32;

/// The memory the records of a tier of `bytes` take at `page_size`: one for
/// every page it could hold.
fn record_bytes(bytes: u64, page_size: usize) -> usize {
    let pages = bytes
        .checked_div(u64::try_from(page_size).unwrap_or(u64::MAX))
        .unwrap_or(0);
    usize::try_from(pages.saturating_add(1).saturating_mul(RECORD_BYTES)).unwrap_or(usize::MAX)
}

/// The page cache `config` asks for and the reservation its records hold.
///
/// # Errors
///
/// [`AssembleError::Memory`] when the tier's directory cannot be set up or
/// `open_indexes` cannot hold its records.
pub(crate) fn build(
    config: &Config,
    budget: &MemoryBudget,
) -> Result<(Arc<PageCache>, Option<Reservation>), AssembleError> {
    let mut settings = PageCacheConfig::default();
    let mut records = None;
    if let Some((dir, bytes)) = &config.page_cache_disk {
        let needed = record_bytes(*bytes, settings.page_size);
        records = Some(budget.try_reserve(Pool::OpenIndexes, needed).map_err(|e| {
            AssembleError::Memory(format!(
                "the page cache's disk tier needs {needed} B of records: {e:?}"
            ))
        })?);
        settings.disk_dir = Some(dir.clone());
        settings.disk_keep.clone_from(&config.page_cache_keep);
        settings.disk_budget = *bytes;
        settings.local_input_budget = config.disk_hnsw_spill_bytes;
        settings.eviction_chances = config.page_cache_eviction_chances;
    }
    let limits = config.page_cache_limits;
    settings.demand_paging = limits.demand_paging;
    if limits.heap_bytes != 0 {
        settings.heap_budget = limits.heap_bytes;
    }
    if limits.spill_bytes != 0 {
        settings.spill_budget = limits.spill_bytes;
    }
    if limits.max_inflight_bytes != 0 {
        // The register is shared and cannot refuse a start: a bound under one
        // request is raised to it, one over the pool is held to the pool, and
        // a pool under one request leaves the engine's default.
        let pool = budget.limit(Pool::PageCache);
        let bound = usize::try_from(limits.max_inflight_bytes)
            .unwrap_or(usize::MAX)
            .max(settings.max_request)
            .min(pool);
        if bound >= settings.max_request {
            settings.max_inflight_bytes = bound;
        }
    }
    set_resident_bound(config.resident_page_bytes, budget)?;
    let cache = PageCache::new(settings).map_err(|e| AssembleError::Memory(e.to_string()))?;
    #[cfg(target_os = "linux")]
    let cache = {
        let mut cache = cache;
        let budget = budget.clone();
        cache.set_local_heap_admission(move |bytes| {
            let bytes = usize::try_from(bytes)
                .map_err(|e| lucene_store::Error::Io(std::io::Error::other(e)))?;
            let hold = budget.try_reserve(Pool::OpenIndexes, bytes).map_err(|e| {
                // ALLOC: one circuit-breaker message for the refused slice.
                lucene_store::Error::local_input_shortfall(
                    format!("exact scoring local input needs {bytes} B: {e:?}"),
                    u64::try_from(e.in_use).unwrap_or(u64::MAX),
                    u64::try_from(e.requested).unwrap_or(u64::MAX),
                    u64::try_from(e.limit).unwrap_or(u64::MAX),
                )
            })?;
            // ALLOC: a reservation guard for the local slice.
            Ok(Box::new(hold))
        });
        cache
    };
    Ok((Arc::new(cache), records))
}

/// Gives the process's pager `bytes` as the most it keeps resident; 0
/// leaves its default. Where the pager is unavailable files are read whole
/// and there is nothing to bound.
///
/// # Errors
///
/// [`AssembleError::Memory`] when `bytes` is more than the `page_cache` pool.
fn set_resident_bound(bytes: u64, budget: &MemoryBudget) -> Result<(), AssembleError> {
    if bytes == 0 {
        return Ok(());
    }
    let pool = budget.limit(Pool::PageCache);
    if usize::try_from(bytes).map_or(true, |b| b > pool) {
        return Err(AssembleError::Memory(format!(
            "OSS_RESIDENT_PAGE_BYTES [{bytes}] is more than the page_cache pool [{pool}]"
        )));
    }
    #[cfg(target_os = "linux")]
    if let Some(pager) = lucene_store::paged_input::Pager::global() {
        pager.set_budget(bytes);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_mem::BudgetConfig;

    fn budget(open_indexes: usize) -> MemoryBudget {
        MemoryBudget::new(
            &BudgetConfig::new(1 << 30)
                .with_pool(Pool::OpenIndexes, open_indexes)
                .and_then(|c| c.with_pool(Pool::PageCache, 256 << 20))
                .expect("fits"),
        )
    }

    fn config(dir: &std::path::Path, bytes: u64) -> Config {
        let mut c = Config::new("", "n1", [0; 6]);
        c.page_cache_disk = Some((dir.to_path_buf(), bytes));
        c
    }

    // AC-3
    #[test]
    fn the_tiers_records_are_charged_to_open_indexes_and_refused_when_they_do_not_fit() {
        let dir = oss_testkit::TempDir::new("page-cache-disk-records");
        let fits = budget(1 << 20);
        let (cache, held) = build(&config(&dir.path().join("t"), 64 << 20), &fits).expect("built");
        assert!(cache.has_disk());
        assert_eq!(
            fits.in_use(Pool::OpenIndexes),
            record_bytes(64 << 20, 256 << 10)
        );
        drop(held);
        assert_eq!(fits.in_use(Pool::OpenIndexes), 0, "released with the node");
        let tight = budget(4096);
        let refused = build(&config(&dir.path().join("u"), 64 << 20), &tight).err();
        assert!(
            matches!(refused, Some(AssembleError::Memory(_))),
            "{refused:?}"
        );
        let (none, held) = build(&Config::new("", "n1", [0; 6]), &tight).expect("built");
        assert!(!none.has_disk() && held.is_none());
    }

    // docs/specs/disk-tier-eviction-chances AC-2
    #[test]
    fn the_eviction_chances_reach_the_page_cache_and_default_to_the_plain_clock() {
        let dir = oss_testkit::TempDir::new("page-cache-disk-chances");
        let b = budget(1 << 20);
        let mut c = config(&dir.path().join("t"), 64 << 20);
        let (plain, _held) = build(&c, &b).expect("built");
        assert_eq!(plain.config().eviction_chances, 1);
        c.page_cache_eviction_chances = 4;
        let (more, _held) = build(&c, &b).expect("built");
        assert_eq!(more.config().eviction_chances, 4);
    }

    // docs/specs/page-cache-file-limits AC-2
    #[test]
    fn the_file_limits_reach_the_page_cache_and_default_to_the_engines() {
        let dir = oss_testkit::TempDir::new("page-cache-limits");
        let b = budget(1 << 20);
        let mut c = config(&dir.path().join("t"), 64 << 20);
        let (plain, _held) = build(&c, &b).expect("built");
        let engine = PageCacheConfig::default();
        assert_eq!(plain.config().heap_budget, engine.heap_budget);
        assert_eq!(plain.config().spill_budget, engine.spill_budget);
        assert!(plain.config().demand_paging);
        assert_eq!(plain.config().max_inflight_bytes, engine.max_inflight_bytes);
        c.page_cache_limits = crate::assemble_config::FileLimits {
            heap_bytes: 32 << 20,
            spill_bytes: 128 << 20,
            demand_paging: false,
            max_inflight_bytes: 64 << 20,
        };
        let (set, _held) = build(&c, &b).expect("built");
        assert_eq!(set.config().heap_budget, 32 << 20);
        assert_eq!(set.config().spill_budget, 128 << 20);
        assert_eq!(set.config().max_inflight_bytes, 64 << 20);
        assert!(!set.config().demand_paging);
    }

    // docs/specs/page-cache-file-limits AC-6
    #[test]
    fn a_heap_bound_refuses_a_whole_file_open_before_it_fetches_a_byte() {
        use lucene_store::{CachedBlobDirectory, DataOutput, Directory, InMemoryBlobStore};
        let dir = oss_testkit::TempDir::new("page-cache-heap-refusal");
        let b = budget(1 << 20);
        let mut c = config(&dir.path().join("t"), 64 << 20);
        c.page_cache_limits = crate::assemble_config::FileLimits {
            heap_bytes: 300_000,
            spill_bytes: 0,
            demand_paging: false,
            max_inflight_bytes: 0,
        };
        let (cache, _held) = build(&c, &b).expect("built");
        let d = CachedBlobDirectory::new(InMemoryBlobStore::default(), cache, "idx");
        for name in ["_0.doc", "_1.doc"] {
            let mut out = d.create_output(name).expect("output");
            out.write_bytes(&vec![7u8; 200_000]);
            out.close().expect("closed");
        }
        let first = d.open("_0.doc").expect("fits");
        assert_eq!(d.cache().stats().heap_open_bytes, 200_000);
        let Err(refused) = d.open("_1.doc") else {
            panic!("the open past the bound was refused");
        };
        let refused = refused.to_string();
        assert!(refused.contains("heap budget"), "{refused}");
        drop(first);
        assert!(d.open("_1.doc").is_ok(), "the bound is returned on drop");
    }

    // docs/specs/page-cache-file-limits AC-7
    #[test]
    fn the_inflight_bound_is_raised_to_one_request_and_held_under_the_page_cache_pool() {
        let pool = budget(1 << 20).limit(Pool::PageCache);
        let engine = PageCacheConfig::default();
        for (asked, want) in [
            (0, engine.max_inflight_bytes),
            (1, engine.max_request),
            (u64::MAX, pool),
        ] {
            let b = budget(1 << 20);
            let mut c = Config::new("", "n1", [0; 6]);
            c.page_cache_limits.max_inflight_bytes = asked;
            let (cache, _held) = build(&c, &b).expect("built");
            assert_eq!(cache.config().max_inflight_bytes, want, "asked {asked}");
        }
        // A pool under one request cannot honour the floor: the engine default stays.
        let tiny = oss_mem::MemoryBudget::new(
            &BudgetConfig::new(1 << 30)
                .with_pool(Pool::PageCache, 4 << 20)
                .expect("fits"),
        );
        let mut c = Config::new("", "n1", [0; 6]);
        c.page_cache_limits.max_inflight_bytes = 2 << 20;
        let (cache, _held) = build(&c, &tiny).expect("built");
        assert_eq!(cache.config().max_inflight_bytes, engine.max_inflight_bytes);
    }

    // AC-1
    #[test]
    fn a_resident_bound_over_the_page_cache_pool_is_refused() {
        let b = budget(1 << 20);
        let pool = b.limit(Pool::PageCache);
        assert!(set_resident_bound(0, &b).is_ok(), "0 leaves the default");
        let err = set_resident_bound(u64::try_from(pool).expect("fits") + 1, &b).err();
        assert!(matches!(err, Some(AssembleError::Memory(_))), "{err:?}");
        let tight = oss_mem::MemoryBudget::new(
            &BudgetConfig::new(1 << 30)
                .with_pool(Pool::PageCache, 5)
                .expect("fits"),
        );
        let err = set_resident_bound(1 << 20, &tight).err();
        assert!(matches!(err, Some(AssembleError::Memory(_))), "{err:?}");
    }

    #[test]
    fn a_record_for_every_page_the_tier_could_hold() {
        assert_eq!(record_bytes(0, 256 << 10), 32);
        assert_eq!(record_bytes(1 << 30, 256 << 10), (4096 + 1) * 32);
        assert_eq!(record_bytes(u64::MAX, 1), usize::MAX);
    }
}
