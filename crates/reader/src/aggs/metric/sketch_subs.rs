//! The metrics that keep a sketch for each bucket -- `cardinality`,
//! `percentiles`, `percentile_ranks` and `median_absolute_deviation` --
//! read from the engine's result, one value an owning bucket, as
//! `CardinalityAggregator.buildAggregation(owningBucketOrd)` and
//! `AbstractTDigestPercentilesAggregator.buildAggregation` build them at
//! OpenSearch 3.10.0.

use lucene_aggs::bucket_aggs::AggResult;

use crate::aggs::metric::hll::Hll;
use crate::aggs::metric::tdigest::Digest;
use crate::aggs::metric::{Metric, MetricAgg};
use crate::aggs::partial::Value;
use crate::failure::Failure;
use crate::search::ShardError;

/// Whether `metric` keeps a sketch for each bucket.
pub(crate) fn is_sketch(metric: Metric) -> bool {
    matches!(
        metric,
        Metric::Cardinality
            | Metric::Percentiles
            | Metric::PercentileRanks
            | Metric::MedianAbsoluteDeviation
    )
}

/// The most bytes `sub` holds for one bucket it sits under on `shard`,
/// beyond what every sub-aggregation's bucket holds: the engine's sketch, the
/// shard's and its written form, and a reduce's copy; a keyword
/// `cardinality` also keeps a bit a term of its field for each bucket, and a
/// geo metric the part of its state past a scalar metric's. 0 for any other.
pub(crate) fn bucket_bytes<S: oss_blob::BlobStore + 'static>(
    shard: &crate::OpenShard<S>,
    sub: &MetricAgg,
) -> usize {
    use crate::aggs::metric::hll;
    let digest = bucket_digest_bytes(sub.percentiles.compression);
    match sub.metric {
        Metric::Cardinality => {
            let p = sub
                .cardinality
                .precision()
                .unwrap_or(crate::aggs::metric::DEFAULT_PRECISION);
            let (terms, _, _) = crate::aggs::bucket::keyword_collect::dictionary(shard, &sub.field);
            hll::sketch_bytes(p)
                .saturating_add(1usize << p.min(18))
                .saturating_add(terms.div_ceil(8))
        }
        Metric::Percentiles | Metric::PercentileRanks => digest.saturating_add(
            sub.percentiles
                .keys
                .len()
                .saturating_mul(std::mem::size_of::<[f64; 2]>()),
        ),
        // The deviations' digest is made one bucket at a time, as the
        // response is written: `state_bytes` holds room for one.
        Metric::MedianAbsoluteDeviation => digest,
        // A geo metric's engine state is larger than a scalar one's.
        Metric::GeoCentroid | Metric::GeoBounds => {
            std::mem::size_of::<lucene_aggs::geo_aggs::GeoState>()
                .saturating_sub(std::mem::size_of::<lucene_aggs::metric_aggs::MetricState>())
        }
        _ => 0,
    }
}

/// What one bucket's digest at `compression` holds while it lives: the
/// engine's `MergingDigest` (centroids and buffer, a mean and a weight a
/// slot, and the buffer's `u32` order), which the shard's value takes over,
/// and a reduce's digest, made with full buffers. The sort keys a merge uses
/// are made one digest at a time, and `tdigest::digest_bytes`, which
/// `state_bytes` holds once for the sub-aggregation, counts them.
fn bucket_digest_bytes(compression: f64) -> usize {
    // `MergingDigest`'s sizes, as `tdigest::digest_bytes` reads them.
    let compression = compression.max(10.0);
    let fudge = if compression < 30.0 { 30.0 } else { 10.0 };
    let exact = 2.0 * compression + fudge;
    let (size, buffer) = (exact.ceil(), 5.0 * exact.floor());
    // ARITH: none; f64 throughout, and `as` saturates.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let bytes = ((size + buffer) * 16.0 * 2.0 + buffer * 4.0) as usize;
    bytes
}

/// [`bucket_bytes`] of each of `subs`, together.
pub(crate) fn subs_bucket_bytes<S: oss_blob::BlobStore + 'static>(
    shard: &crate::OpenShard<S>,
    subs: &[MetricAgg],
) -> usize {
    subs.iter().fold(0usize, |total, sub| {
        total.saturating_add(bucket_bytes(shard, sub))
    })
}

fn engine_error(what: &str) -> ShardError {
    ShardError {
        status: 500,
        // ALLOC: error path; one message.
        failure: Failure::opensearch("exception", what.to_owned()),
    }
}

/// `agg`'s value in each of `owners` owning buckets from the engine's
/// `result`: an owning bucket the engine holds no sketch for has the empty
/// value, as `buildEmptyAggregation` gives it.
pub(crate) fn values(
    agg: &MetricAgg,
    result: Option<AggResult>,
    owners: usize,
) -> Result<Vec<Value>, ShardError> {
    // ALLOC: one value an owning bucket, bounded by the kept buckets.
    let mut out = Vec::with_capacity(owners);
    match result {
        None => out.resize_with(owners, || empty(agg)),
        Some(AggResult::CardinalitySketch(sketches)) => {
            let mut sketches = sketches.into_iter();
            for _ in 0..owners {
                out.push(match sketches.next().as_deref() {
                    None | Some([]) => Value::Cardinality(None),
                    Some(bytes) => Value::Cardinality(Some(
                        Hll::read(bytes)
                            .ok_or_else(|| engine_error("an unreadable cardinality sketch"))?,
                    )),
                });
            }
        }
        // A number field never holds a NaN, which a digest refuses.
        Some(AggResult::Digests {
            digests,
            nan: false,
        }) => {
            let mut digests = digests.into_iter();
            for _ in 0..owners {
                let digest = digests.next().flatten().map(Digest::from_engine);
                out.push(percentiles_of(agg, digest));
            }
        }
        Some(_) => return Err(engine_error("a sub-aggregation result of another kind")),
    }
    Ok(out)
}

/// `agg`'s value in a bucket that saw no document.
fn empty(agg: &MetricAgg) -> Value {
    if agg.metric == Metric::Cardinality {
        Value::Cardinality(None)
    } else {
        percentiles_of(agg, None)
    }
}

/// `agg`'s percentiles over `digest`, settled here once so the response
/// and a reduce read it without changing it.
pub(crate) fn percentiles_of(agg: &MetricAgg, digest: Option<Digest>) -> Value {
    if agg.metric == Metric::MedianAbsoluteDeviation {
        return Value::MedianAbsoluteDeviation {
            compression: agg.percentiles.compression,
            digest: digest.map(|mut d| {
                d.settle();
                d
            }),
        };
    }
    Value::Percentiles {
        ranks: agg.metric == Metric::PercentileRanks,
        // ALLOC: one key an asked-for percent, bounded by the request's.
        keys: agg.percentiles.keys.clone(),
        keyed: agg.percentiles.keyed,
        compression: agg.percentiles.compression,
        digest: digest.map(|mut d| {
            d.settle();
            d
        }),
    }
}
