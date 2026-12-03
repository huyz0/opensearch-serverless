//! `sampler` parsed, and run on a real index of four segments.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

// ARITH: test sizes are small constants; an overflow panics the test, which
// fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;

use lucene_analysis::Analyzer;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_testkit::index::{Spec, blobs};

use crate::aggs::bucket::filters::{FilterKind, FiltersResult};
use crate::aggs::metric::Metric;
use crate::aggs::partial::{Partial, Value};
use crate::dsl::parse_chunks;
use crate::search::{ShardError, search};
use crate::{OpenShard, open_shard};

fn shard(name: &str, docs: usize) -> OpenShard<Emulator> {
    let config = BudgetConfig::new(4 << 20)
        .with_pool(Pool::Transport, 4 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
    let store = PooledStore::new(Emulator::new(64 << 20, 1), buffers);
    for (key, bytes) in blobs("", &Spec::new(name, docs).segments_of(50)) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("page cache"));
    open_shard(Arc::new(store), cache, "", name, 0).expect("opens")
}

fn run(shard: &OpenShard<Emulator>, body: &str) -> Result<Vec<Partial>, ShardError> {
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    search(shard, "idx", &source, &Analyzer::standard(None)).map(|h| h.aggregations)
}

fn sampled(shard: &OpenShard<Emulator>, body: &str) -> FiltersResult {
    let mut parts = run(shard, body).expect("searches");
    match parts.remove(0).value {
        Value::Filters(r) => *r,
        other => panic!("not a sampler: {other:?}"),
    }
}

fn number(v: &Value) -> f64 {
    match v {
        Value::Min(x) | Value::Max(x) => *x,
        other => panic!("not a min or max: {other:?}"),
    }
}

fn reason(body: &str) -> String {
    parse_chunks([body.as_bytes()])
        .expect_err("refused")
        .into_failure()
        .reason
}

/// Each document scores its own `n`, 0 to 199, so the sample is the highest.
const SCORED_BY_N: &str =
    r#""query":{"function_score":{"field_value_factor":{"field":"n"},"boost_mode":"replace"}}"#;

// AC-1
#[test]
fn a_sampler_body_takes_a_shard_size_and_defaults_to_a_hundred() {
    let agg = parse_chunks([br#"{"aggs":{"s":{"sampler":{"shard_size":7}}}}"#.as_slice()])
        .expect("parses")
        .aggs
        .remove(0);
    assert_eq!(agg.metric, Metric::Sampler);
    assert_eq!(Metric::from_name("sampler"), Some(Metric::Sampler));
    let spec = agg.filters.expect("a filter");
    assert!(spec.single);
    assert_eq!(spec.sample, Some(7));
    let agg = parse_chunks([br#"{"aggs":{"s":{"sampler":{}}}}"#.as_slice()])
        .expect("parses")
        .aggs
        .remove(0);
    assert_eq!(agg.filters.and_then(|s| s.sample), Some(100));
    for (body, want) in [
        (
            r#"{"sampler":{"field":"n"}}"#,
            r#"Unsupported property "field" for aggregation "s"#,
        ),
        (
            r#"{"sampler":{"size":3}}"#,
            r#"Unsupported property "size" for aggregation "s"#,
        ),
        (
            r#"{"sampler":{"shard_size":0}}"#,
            "numHits must be > 0; please use TotalHitCountCollector if you just need the total hit count",
        ),
    ] {
        let got = reason(&format!(r#"{{"aggs":{{"s":{body}}}}}"#));
        assert!(got.ends_with(want), "{body}: {got}");
    }
}

// AC-2
#[test]
fn the_sub_aggregations_see_only_the_top_scored_documents() {
    let shard = shard("sampler-top", 200);
    let result = sampled(
        &shard,
        &format!(
            r#"{{"size":0,{SCORED_BY_N},"aggs":{{"s":{{"sampler":{{"shard_size":10}},"aggs":{{"lo":{{"min":{{"field":"n"}}}},"hi":{{"max":{{"field":"n"}}}}}}}}}}}}"#
        ),
    );
    assert_eq!(result.kind, FilterKind::Sampler);
    assert_eq!(result.kind.type_name(), "sampler");
    assert!(result.single);
    assert_eq!(result.buckets[0].1, 10);
    let subs = &result.subs[0];
    assert_eq!((number(&subs[0]), number(&subs[1])), (190.0, 199.0));
    // The sample is cut from the query's matches, ties going to the lower document.
    let result = sampled(
        &shard,
        r#"{"size":0,"query":{"range":{"n":{"lt":30}}},"aggs":{"s":{"sampler":{"shard_size":5},"aggs":{"hi":{"max":{"field":"n"}}}}}}"#,
    );
    assert_eq!(result.buckets[0].1, 5);
    assert_eq!(number(&result.subs[0][0]), 4.0);
    // A sample larger than the matches holds them all.
    let result = sampled(
        &shard,
        r#"{"size":0,"query":{"range":{"n":{"lt":30}}},"aggs":{"s":{"sampler":{"shard_size":1000}}}}"#,
    );
    assert_eq!(result.buckets[0].1, 30);
}

// AC-3
#[test]
fn a_sampler_beneath_another_aggregation_is_refused() {
    let shard = shard("sampler-nested", 50);
    let e = run(
        &shard,
        r#"{"size":0,"aggs":{"t":{"terms":{"field":"tag"},"aggs":{"s":{"sampler":{}}}}}}"#,
    )
    .expect_err("refused");
    assert!(
        format!("{e:?}").contains("beneath another aggregation is not supported"),
        "{e:?}"
    );
}
