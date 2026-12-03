//! `resolve` on a `geo_point` field: only counting aggregations read it.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use std::sync::Arc;

use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_testkit::index::{Spec, blobs};

use super::resolve::{Resolved, resolve};
use crate::dsl::parse_chunks;
use crate::{OpenShard, SharedMapping, open_shard};

fn shard() -> OpenShard<Emulator> {
    let config = BudgetConfig::new(4 << 20)
        .with_pool(Pool::Transport, 4 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
    let store = PooledStore::new(Emulator::new(64 << 20, 1), buffers);
    let spec = Spec::new("gr", 10).segments_of(10);
    for (key, bytes) in blobs("", &spec) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("page cache"));
    open_shard(Arc::new(store), cache, "", "gr", 0).expect("opens")
}

fn resolved(agg: &str) -> Result<Resolved, String> {
    resolved_in(
        r#"{"properties":{"loc":{"type":"geo_point"},"tag":{"type":"keyword"}}}"#,
        agg,
    )
}

/// `resolve` of the aggregation `agg` on a shard of `mapping`; the failure's reason.
pub(super) fn resolved_in(mapping: &str, agg: &str) -> Result<Resolved, String> {
    let mut shard = shard();
    shard.meta.mapping = Arc::new(SharedMapping::from_json(mapping).expect("mapping"));
    let body = format!(r#"{{"aggs":{{"a":{agg}}}}}"#);
    let aggs = parse_chunks([body.as_bytes()]).expect("parses").aggs;
    resolve(&aggs[0], &shard).map_err(|e| e.failure.reason)
}

#[test]
fn a_geo_point_is_counted_but_no_other_metric_reads_it() {
    for agg in [
        r#"{"value_count":{"field":"loc"}}"#,
        r#"{"cardinality":{"field":"loc"}}"#,
    ] {
        assert!(matches!(resolved(agg), Ok(Resolved::Numeric(_))), "{agg}");
    }
    assert_eq!(
        resolved(r#"{"sum":{"field":"loc"}}"#).err().as_deref(),
        Some("Field [loc] of type [geo_point] is not supported for aggregation [sum]")
    );
    assert_eq!(
        resolved(r#"{"terms":{"field":"loc"}}"#).err().as_deref(),
        Some("Field [loc] of type [geo_point] is not supported for aggregation [terms]")
    );
}
