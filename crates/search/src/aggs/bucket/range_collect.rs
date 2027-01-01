//! Running a `range` on one shard: the engine's `range` node
//! (`RangeAggregator`) and its result as `InternalRange` holds it.

use lucene_aggs::bucket_aggs::AggNode;
use lucene_aggs::metric_aggs::ValueKind;

use crate::aggs::bucket::BUCKET_LIMIT;
use crate::aggs::bucket::range::{RangeBucket, RangeResult, RangeSpec};
use crate::aggs::bucket::terms_collect::too_many_buckets;
use crate::aggs::metric::MetricAgg;
use crate::aggs::partial::Value;
use crate::search::ShardError;

/// `agg`'s `range` options (every `range` has them), date math left unread
/// (a search no caller gave an instant) read at this shard's clock.
fn spec_of(agg: &MetricAgg) -> RangeSpec {
    let mut spec = agg.range.as_deref().cloned().unwrap_or_default();
    if spec.pending() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
        spec.resolve_now(now);
    }
    spec
}

/// The engine's node for a `range` of the number field `agg` reads, read as `values`.
pub fn node(agg: &MetricAgg, values: ValueKind) -> AggNode {
    let spec = spec_of(agg);
    AggNode::Range {
        // ALLOC: one field name an aggregation, bounded by the request's.
        field: agg.field.clone(),
        missing: None,
        script: spec
            .geo
            .map(|geo| crate::aggs::bucket::geo_distance_values::source(&agg.field, &geo)),
        kind: values,
        // ALLOC: one pair a range, which the shard bounds before it runs.
        ranges: spec.ranges.iter().map(|r| (r.from, r.to)).collect(),
        // ALLOC: empty; sub-aggregations are refused.
        subs: Vec::new(),
    }
}

/// `MultiBucketConsumerService`: more ranges than the bucket limit fail the
/// shard.
pub fn check_limit(agg: &MetricAgg) -> Result<(), ShardError> {
    match agg.range.as_deref() {
        Some(spec) if spec.ranges.len() > BUCKET_LIMIT => {
            Err(too_many_buckets(spec.ranges.len(), BUCKET_LIMIT))
        }
        _ => Ok(()),
    }
}

/// A `geo_distance` with no ranges fails the shard, as `RangeAggregatorFactory`
/// does when it builds the aggregator.
pub fn check_geo_ranges(agg: &MetricAgg) -> Result<(), ShardError> {
    match agg.range.as_deref() {
        Some(spec) if spec.geo.is_some() && spec.ranges.is_empty() => Err(ShardError {
            status: 400,
            failure: crate::failure::Failure::plain(
                "illegal_argument_exception",
                // ALLOC: error path; one message.
                format!("No [ranges] specified for the [{}] aggregation", agg.name),
            ),
        }),
        _ => Ok(()),
    }
}

/// `agg`'s result with the document count of range `i` taken from `docs[i]`.
pub fn value(agg: &MetricAgg, docs: &[u64]) -> Value {
    // ALLOC: one box a `range`, bounded by the request's.
    Value::Range(Box::new(from_counts(&spec_of(agg), docs)))
}

/// The result with the document count of range `i` taken from `docs[i]`,
/// none counted where `docs` is short: the engine's result, or no document
/// at all (an unmapped field, or no match).
pub fn from_counts(spec: &RangeSpec, docs: &[u64]) -> RangeResult {
    RangeResult {
        keyed: spec.keyed,
        format: spec.format.clone(),
        zone: spec.zone,
        geo: spec.geo.is_some(),
        date: spec.date,
        // ALLOC: one bucket a range, which the shard bounds before it runs.
        buckets: spec
            .ranges
            .iter()
            .enumerate()
            .map(|(i, r)| RangeBucket {
                // ALLOC: one key a range, bounded by the request's.
                key: r.key.clone(),
                from: r.from,
                to: r.to,
                doc_count: docs.get(i).copied().unwrap_or(0),
            })
            // ALLOC: as above.
            .collect(),
        ..RangeResult::default()
    }
}
