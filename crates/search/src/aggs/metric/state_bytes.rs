//! The memory an aggregation request holds beyond the hits, which the
//! search reserves before it runs.

use crate::aggs::metric::{Metric, MetricAgg, Partial, hll, tdigest};

/// What one bucket of a `histogram` holds while collecting: its key, its
/// count and the engine's hash entry and ordinal.
const HISTOGRAM_BUCKET_BYTES: usize = 64;

/// The most bytes aggregating `aggs` holds beyond the hits: each
/// aggregation's result with its name, the engine's request and state for
/// it, a `cardinality`'s sketch, and a `percentiles`' digest and keys (held
/// by the request and by the result). What the caller reserves before
/// searching.
pub fn state_bytes(aggs: &[MetricAgg]) -> usize {
    let per_agg = std::mem::size_of::<Partial>()
        .saturating_add(std::mem::size_of::<lucene_aggs::bucket_aggs::AggNode>())
        .saturating_add(std::mem::size_of::<lucene_aggs::bucket_aggs::AggResult>())
        .saturating_add(std::mem::size_of::<lucene_aggs::metric_aggs::MetricState>())
        .saturating_add(std::mem::size_of::<usize>());
    aggs.iter().fold(0usize, |total, agg| {
        let sketch = match agg.metric {
            Metric::Cardinality => agg.cardinality.precision().map_or(0, hll::sketch_bytes),
            // A script's string keys: every key, as `MapStringTermsAggregator` keeps.
            Metric::Terms if agg.script_keys.is_some() => {
                crate::aggs::bucket::script_keys::state_bytes(agg)
            }
            Metric::Terms => agg.terms.as_ref().map_or(0, |t| {
                t.shard_size
                    .min(crate::aggs::bucket::BUCKET_LIMIT)
                    .saturating_mul(std::mem::size_of::<(i64, u64)>())
            }),
            // The engine counts every key against the bucket limit, so a
            // shard holds at most that many.
            Metric::Histogram | Metric::DateHistogram | Metric::AutoDateHistogram => {
                crate::aggs::bucket::BUCKET_LIMIT.saturating_mul(HISTOGRAM_BUCKET_BYTES)
            }
            // A bucket, the engine's bounds and count, and each key, kept
            // by the request and by the result.
            Metric::Range | Metric::DateRange | Metric::GeoDistance => {
                agg.range.as_ref().map_or(0, |r| {
                    let per_range = std::mem::size_of::<crate::aggs::bucket::range::RangeBucket>()
                        .saturating_add(std::mem::size_of::<[f64; 2]>())
                        .saturating_add(std::mem::size_of::<u64>());
                    let keys = r.ranges.iter().fold(0usize, |n, d| {
                        n.saturating_add(d.key.as_ref().map_or(0, String::len).saturating_mul(2))
                    });
                    r.ranges
                        .len()
                        .min(crate::aggs::bucket::BUCKET_LIMIT)
                        .saturating_mul(per_range)
                        .saturating_add(keys)
                })
            }
            Metric::Composite => agg.composite.as_deref().map_or(0, |spec| {
                crate::aggs::bucket::composite_collect::state_bytes(spec, agg.subs.len())
            }),
            // Reserved by its fields' values on the shard, in
            // `composite_collect::reserved`.
            Metric::MultiTerms => 0,
            Metric::Filters
            | Metric::Filter
            | Metric::Missing
            | Metric::IpRange
            | Metric::Sampler
            | Metric::Global
            | Metric::AdjacencyMatrix => agg
                .filters
                .as_deref()
                .map_or(0, crate::aggs::bucket::filters_collect::state_bytes),
            Metric::Nested | Metric::ReverseNested => {
                crate::aggs::bucket::nested_agg::state_bytes()
            }
            Metric::MedianAbsoluteDeviation => {
                // The values' digest, its compressed copy and the deviations'
                // digest made from it.
                tdigest::digest_bytes(agg.percentiles.compression).saturating_mul(3)
            }
            Metric::Percentiles | Metric::PercentileRanks => {
                tdigest::digest_bytes(agg.percentiles.compression).saturating_add(
                    agg.percentiles
                        .keys
                        .len()
                        .saturating_mul(std::mem::size_of::<[f64; 2]>()),
                )
            }
            Metric::SignificantTerms => agg.significant.as_deref().map_or(0, |s| {
                s.size
                    .min(crate::aggs::bucket::BUCKET_LIMIT)
                    .saturating_mul(std::mem::size_of::<
                        crate::aggs::bucket::significant::SigBucket,
                    >())
            }),
            Metric::RareTerms => crate::aggs::bucket::BUCKET_LIMIT
                .saturating_mul(std::mem::size_of::<(String, u64)>()),
            Metric::GeohashGrid | Metric::GeotileGrid | Metric::GeohexGrid => agg
                .geo_grid
                .as_deref()
                .map_or(0, |g| g.shard_size.min(crate::aggs::bucket::BUCKET_LIMIT))
                .saturating_mul(std::mem::size_of::<(i64, u64)>()),
            _ => 0,
        };
        total
            .saturating_add(per_agg)
            .saturating_add(sketch)
            .saturating_add(agg.name.len())
            .saturating_add(agg.field.len())
            .saturating_add(state_bytes(&agg.subs))
    })
}
