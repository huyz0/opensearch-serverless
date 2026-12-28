//! The shard-level result of one aggregation, and its reduce across shards.
//!
//! Each [`Value`] holds what OpenSearch's `Internal*` aggregation for it
//! holds, so shard results reduce to what OpenSearch's coordinator computes
//! from them. Metric values reduce in [`crate::aggs::metric::partial`],
//! bucket values in [`crate::aggs::bucket`]; [`reduce`] picks by kind.

use crate::aggs::bucket::composite::{self, CompositeResult};
use crate::aggs::bucket::date_histogram::{self, DateHistogramResult};
use crate::aggs::bucket::filters::{self, FiltersResult};
use crate::aggs::bucket::histogram::{self, HistogramResult};
use crate::aggs::bucket::keyword_terms::{self, KeywordTermsResult};
use crate::aggs::bucket::range::{self, RangeResult};
use crate::aggs::bucket::terms::{self, TermsResult};
use crate::aggs::metric::hll::Hll;
use crate::aggs::metric::partial::{reduce_cardinality, reduce_percentiles, reduce_scalar};
use crate::aggs::metric::tdigest::Digest;
use crate::aggs::metric::top_hits::TopHitsResult;

/// How a value is shown beside its number (`DocValueFormat`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// `DocValueFormat.RAW`: the number alone.
    Raw,
    /// `DocValueFormat.DateTime` in the default date format: each value also
    /// as `strict_date_optional_time` text.
    Date,
    /// A `double` or `float` field's `terms`: each key is the sortable long
    /// the engine counts by, written as the double it encodes.
    Double,
    /// `DocValueFormat.BOOLEAN`: each value also as `true` when it is not 0,
    /// `false` when it is.
    Boolean,
}

/// What one shard computed for one aggregation.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// `InternalMin.min`: positive infinity when there was no value.
    Min(f64),
    /// `InternalMax.max`: negative infinity when there was no value.
    Max(f64),
    /// `InternalSum.sum`: the compensated sum's value.
    Sum(f64),
    /// `InternalAvg`'s sum and count.
    Avg {
        /// The compensated sum's value.
        sum: f64,
        /// How many values.
        count: u64,
    },
    /// `InternalStats`.
    Stats {
        /// How many values.
        count: u64,
        /// The compensated sum's value.
        sum: f64,
        /// The smallest value; positive infinity for none.
        min: f64,
        /// The largest value; negative infinity for none.
        max: f64,
    },
    /// `InternalExtendedStats`: `Stats` with the sum of squares and `sigma`.
    ExtendedStats {
        /// How many values.
        count: u64,
        /// The compensated sum's value.
        sum: f64,
        /// The smallest value; positive infinity for none.
        min: f64,
        /// The largest value; negative infinity for none.
        max: f64,
        /// The compensated sum of the squares' value.
        sum_of_squares: f64,
        /// How many standard deviations the bounds lie from the mean.
        sigma: f64,
    },
    /// `InternalValueCount.value`.
    ValueCount(u64),
    /// `InternalCardinality.counts`: `None` when no value was seen.
    Cardinality(Option<Hll>),
    /// `AbstractInternalTDigestPercentiles`: the keys asked for, how they
    /// are written, and the digest, settled.
    Percentiles {
        /// `percentile_ranks` rather than `percentiles`.
        ranks: bool,
        /// The percents or the values ranked, sorted.
        keys: Vec<f64>,
        /// Written as an object rather than an array.
        keyed: bool,
        /// The compression asked for: what a reduce's digest is made with.
        compression: f64,
        /// `None` when no document matched.
        digest: Option<Digest>,
    },
    /// `InternalMedianAbsoluteDeviation`: the values' digest, settled.
    MedianAbsoluteDeviation {
        /// The compression asked for: what a reduce's digest is made with.
        compression: f64,
        /// `None` when no document matched.
        digest: Option<Digest>,
    },
    /// `InternalWeightedAvg`: the values' weighted sum and the weights' sum.
    WeightedAvg {
        /// Each value times its document's weight, summed.
        sum: f64,
        /// The weights, one a value, summed.
        weight: f64,
    },
    /// `InternalGeoCentroid`: the centroid and how many points made it;
    /// `lat` and `lon` mean nothing at a count of 0.
    GeoCentroid {
        /// How many points.
        count: u64,
        /// The centroid's latitude.
        lat: f64,
        /// The centroid's longitude.
        lon: f64,
    },
    /// `InternalGeoBounds`: the six extremes `GeoBounds` is resolved from.
    GeoBounds {
        /// The largest latitude; negative infinity for none.
        top: f64,
        /// The smallest latitude; positive infinity for none.
        bottom: f64,
        /// The smallest longitude at or above 0.
        pos_left: f64,
        /// The largest longitude at or above 0.
        pos_right: f64,
        /// The smallest longitude below 0.
        neg_left: f64,
        /// The largest longitude below 0.
        neg_right: f64,
        /// `wrap_longitude`.
        wrap: bool,
    },
    /// `InternalTopHits`: the shard's top hits, which a coordinator merges
    /// by their sort once it has fetched them.
    TopHits(Box<TopHitsResult>),
    /// A bucket's `top_hits` as each shard that holds the bucket answered
    /// it, kept until the coordinator merges them with the shards known.
    TopHitsParts(Vec<TopHitsResult>),
    /// A `top_hits` already written: the `"hits":{..}` body.
    Rendered(Vec<u8>),
    /// `LongTerms`: a numeric `terms`' buckets.
    Terms(Box<TermsResult>),
    /// `InternalHistogram`: a numeric `histogram`'s buckets.
    Histogram(Box<HistogramResult>),
    /// `InternalDateHistogram`: a `date_histogram`'s buckets.
    DateHistogram(Box<DateHistogramResult>),
    /// `InternalAutoDateHistogram`: an `auto_date_histogram`'s buckets.
    AutoDateHistogram(Box<crate::aggs::bucket::auto_date::AutoDateResult>),
    /// `StringTerms`: a keyword `terms`' buckets.
    KeywordTerms(Box<KeywordTermsResult>),
    /// `SignificantStringTerms`: a `significant_terms`' buckets.
    Significant(Box<crate::aggs::bucket::significant::SignificantResult>),
    /// `StringRareTerms`: a `rare_terms`' buckets.
    Rare(Box<crate::aggs::bucket::rare::RareResult>),
    /// `InternalGeoGrid`: a grid's buckets.
    GeoGrid(Box<crate::aggs::bucket::geo_grid::GeoGridResult>),
    /// `InternalRange`: a `range`'s buckets.
    Range(Box<RangeResult>),
    /// `InternalFilters`: a `filters`' buckets.
    Filters(Box<FiltersResult>),
    /// `InternalComposite`: a `composite`'s buckets.
    Composite(Box<CompositeResult>),
    /// `InternalMultiTerms`: a `multi_terms`' buckets.
    Multi(Box<crate::aggs::bucket::multi::MultiResult>),
    /// `InternalScriptedMetric`: the combined value of each shard, kept until
    /// the reduce script runs.
    Scripted(Box<crate::aggs::metric::scripted_metric::ScriptedMetricResult>),
}

/// One aggregation's shard-level result.
#[derive(Clone, Debug, PartialEq)]
pub struct Partial {
    /// The aggregation's name.
    pub name: String,
    /// The format of its field.
    pub format: Format,
    /// What was computed.
    pub value: Value,
}

/// The reduce of the shard results `parts`, all of one aggregation: `None`
/// when there are none, they are not all the same kind, or two sketches'
/// precisions differ (which OpenSearch refuses).
pub fn reduce(parts: &[Value]) -> Option<Value> {
    // The reduce of one value; `reduce_total` is the entry that counts a tree.
    reduce_one(parts)
}

/// The reduce of the shard results `parts` of one aggregation with a running
/// bucket total over its whole tree: `Err` holds the bucket count reached when
/// a level passed `search.max_buckets`, `Ok(None)` is what [`reduce`] answers
/// `None` for.
pub fn reduce_total(parts: &[Value]) -> Result<Option<Value>, usize> {
    let (reduced, over) = super::bucket::running::scoped(|| reduce_one(parts));
    over.map_or(Ok(reduced), Err)
}

fn reduce_one(parts: &[Value]) -> Option<Value> {
    match parts.first()? {
        Value::Cardinality(_) => reduce_cardinality(parts),
        Value::Percentiles { .. } => reduce_percentiles(parts),
        Value::MedianAbsoluteDeviation { .. } => crate::aggs::metric::partial::reduce_mad(parts),
        Value::GeoCentroid { .. } => crate::aggs::metric::geo::reduce_centroid(parts),
        Value::GeoBounds { .. } => crate::aggs::metric::geo::reduce_bounds(parts),
        Value::Terms(_) => terms::reduce(parts),
        Value::Histogram(_) => histogram::reduce(parts),
        Value::DateHistogram(_) => date_histogram::reduce(parts),
        Value::AutoDateHistogram(_) => crate::aggs::bucket::auto_date::reduce(parts),
        Value::KeywordTerms(_) => keyword_terms::reduce(parts),
        Value::Significant(_) => super::bucket::significant::reduce(parts),
        Value::Rare(_) => super::bucket::rare::reduce(parts),
        Value::GeoGrid(_) => super::bucket::geo_grid::reduce(parts),
        Value::Range(_) => range::reduce(parts),
        Value::Filters(_) => filters::reduce(parts),
        Value::Composite(_) => composite::reduce(parts),
        Value::Multi(_) => super::bucket::multi::reduce(parts),
        Value::Scripted(_) => crate::aggs::metric::scripted_metric::reduce(parts),
        // A `top_hits` has no reduce here: merging hits needs them fetched
        // and their shard known, so `reduce_scalar` answers `None` for it.
        _ => reduce_scalar(parts),
    }
}
