//! The sub-aggregations of a `histogram` or `date_histogram` on one shard:
//! their engine nodes under the histogram's node, each bucket's values from
//! the engine's result, and the memory they hold. A sub-aggregation is a
//! single-value or stats metric, or a keyword `terms`.

use std::collections::HashMap;

use lucene_aggs::bucket_aggs::{AggNode, AggResult};
use lucene_aggs::metric_aggs::MetricState;
use lucene_search::global_ords::GlobalOrds;
use oss_blob::BlobStore;

use crate::OpenShard;
use crate::aggs::bucket::filters_collect::Queries;
use crate::aggs::bucket::sub_values::BucketSubs;
use crate::aggs::bucket::{BUCKET_LIMIT, fixed_subs, keyword_subs};
use crate::aggs::metric::collect::{value_from, value_of};
use crate::aggs::metric::{Metric, MetricAgg};
use crate::aggs::partial::Value;
use crate::search::ShardError;

/// Whether `agg` is a `histogram`, a `date_histogram` or a `terms` (of a
/// numeric field, where this runs it): buckets made by the data's keys.
pub fn is_keyed(agg: &MetricAgg) -> bool {
    matches!(
        agg.metric,
        Metric::Histogram
            | Metric::DateHistogram
            | Metric::Terms
            | Metric::GeohashGrid
            | Metric::GeotileGrid
            | Metric::GeohexGrid
    )
}

/// Puts the nodes of `agg`'s sub-aggregations under `node`, the engine's
/// node for `agg`, building the ordinals of every keyword field they read
/// into `ords`.
pub fn attach<S: BlobStore + 'static>(
    node: &mut AggNode,
    agg: &MetricAgg,
    shard: &OpenShard<S>,
    ords: &mut HashMap<String, std::sync::Arc<GlobalOrds>>,
    queries: &mut Queries<'_>,
) -> Result<(), ShardError> {
    if let AggNode::Histogram { subs, .. }
    | AggNode::DateHistogram { subs, .. }
    | AggNode::NumericTerms { subs, .. }
    | AggNode::SignificantTerms {
        subs,
        cells: Some(_),
        ..
    } = node
    {
        *subs = keyword_subs::sub_nodes(agg, shard, ords, queries, false)?;
    }
    Ok(())
}

/// The shard-level result of the `histogram` or `date_histogram` `agg` from
/// the engine's `result` (none for an unmapped field), with every bucket's
/// sub-aggregation values.
pub fn value<S: BlobStore + 'static>(
    agg: &MetricAgg,
    shard: &OpenShard<S>,
    result: Option<AggResult>,
) -> Result<Value, ShardError> {
    if super::geo_grid_collect::kind_of(agg.metric).is_some() {
        return super::geo_grid_collect::value(agg, shard, result);
    }
    let (own, subs, count) = match result {
        Some(AggResult::Histogram { buckets, subs }) => {
            let count = buckets.first().map_or(0, Vec::len);
            (
                Some(AggResult::Histogram {
                    buckets,
                    // ALLOC: empty.
                    subs: Vec::new(),
                }),
                subs,
                count,
            )
        }
        Some(AggResult::DateHistogram { buckets, subs }) => {
            let count = buckets.first().map_or(0, Vec::len);
            (
                Some(AggResult::DateHistogram {
                    buckets,
                    // ALLOC: empty.
                    subs: Vec::new(),
                }),
                subs,
                count,
            )
        }
        Some(AggResult::NumericTerms { buckets, subs }) => {
            let count = buckets.first().map_or(0, |b| b.1.len());
            (
                Some(AggResult::NumericTerms {
                    buckets,
                    // ALLOC: empty.
                    subs: Vec::new(),
                }),
                subs,
                count,
            )
        }
        // ALLOC: empty.
        other => (other, Vec::new(), 0),
    };
    let mut made = match own {
        Some(result) => value_from(agg, Some(result))?,
        None => value_of(agg, &MetricState::default()),
    };
    if agg.subs.is_empty() {
        return Ok(made);
    }
    let (meta, lists) = keyword_subs::sub_values(agg, shard, subs, count, false)?;
    let subs = BucketSubs {
        meta,
        empty: keyword_subs::empty_values(agg, shard)?,
        lists,
    };
    match &mut made {
        Value::Histogram(h) => h.subs = subs,
        Value::DateHistogram(h) => h.subs = subs,
        Value::Terms(t) => {
            t.subs = subs;
            // The minimum and the order by a sub-aggregation wait for the
            // sub-aggregations' values.
            t.apply_shard_min();
            t.order_by_sub();
        }
        _ => {}
    }
    Ok(made)
}

/// How many values `field` holds across `shard`'s segments, from their
/// metadata: a document with several values lands in a bucket for each.
pub(super) fn values<S: BlobStore + 'static>(shard: &OpenShard<S>, field: &str) -> usize {
    let mut total = 0usize;
    for segment in shard.reader.segment_readers() {
        let Some(info) = segment
            .field_infos()
            .fields
            .iter()
            .find(|i| i.name == field)
        else {
            continue;
        };
        let Some((meta, _)) = segment.doc_values_for_field(info.number) else {
            continue;
        };
        let entry = meta
            .numeric_entry(info.number)
            .or_else(|| meta.sorted_numeric_entry(info.number).map(|e| &e.numeric));
        if let Some(entry) = entry {
            total = total.saturating_add(usize::try_from(entry.num_values).unwrap_or(0));
        }
    }
    total
}

/// The most bytes the sub-aggregations of every `histogram` and
/// `date_histogram` in `aggs` hold on `shard`: a bucket holds a value of its
/// field at least, so there are at most as many buckets as the field's values
/// (the segments state how many), and no more than the bucket limit.
pub fn reserved<S: BlobStore + 'static>(shard: &OpenShard<S>, aggs: &[MetricAgg]) -> usize {
    aggs.iter()
        .filter(|a| is_keyed(a) && !a.subs.is_empty())
        .fold(0usize, |total, agg| {
            // A keyword field holds no numeric value: its `terms` reserves
            // in `keyword_subs`.
            match values(shard, &agg.field).min(BUCKET_LIMIT) {
                0 => total,
                buckets => total.saturating_add(fixed_subs::subs_bytes(shard, agg, buckets, 1)),
            }
        })
}
