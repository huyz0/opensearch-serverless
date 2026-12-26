//! One shard-level result of a forwarded search's aggregation, as the
//! answer writes it.

use super::aggs_histogram::DateHistogramAnswer;
use super::aggs_multi::MultiAnswer;
use super::aggs_num_histogram::HistogramAnswer;
use super::aggs_range::RangeAnswer;
use super::aggs_rare::RareAnswer;
use super::aggs_terms::TermsAnswer;

/// One shard-level result.
#[derive(Debug, Clone, PartialEq)]
pub enum AggValue {
    /// `InternalMin`'s value; positive infinity when nothing matched.
    Min(f64),
    /// `InternalMax`'s value; negative infinity when nothing matched.
    Max(f64),
    /// `InternalSum`'s value.
    Sum(f64),
    /// `InternalAvg`'s sum and count.
    Avg {
        /// The sum.
        sum: f64,
        /// How many values.
        count: i64,
    },
    /// `InternalValueCount`'s value.
    ValueCount(i64),
    /// `InternalCardinality`: the sketch as `AbstractHyperLogLogPlusPlus`
    /// writes it, or none when no value was seen.
    Cardinality(Option<Vec<u8>>),
    /// `StringTerms` or `LongTerms`.
    Terms(TermsAnswer),
    /// `InternalDateHistogram`.
    DateHistogram(DateHistogramAnswer),
    /// `InternalHistogram`.
    Histogram(HistogramAnswer),
    /// `InternalRange` or `InternalDateRange`.
    Range(RangeAnswer),
    /// `StringRareTerms` or `LongRareTerms`.
    Rare(RareAnswer),
    /// `InternalMultiTerms`.
    Multi(MultiAnswer),
    /// `InternalTDigestPercentiles` or `InternalTDigestPercentileRanks`.
    Percentiles {
        /// Ranks rather than percentiles.
        ranks: bool,
        /// The percents or the values ranked.
        keys: Vec<f64>,
        /// The digest as `TDigestState.write` writes it.
        digest: Vec<u8>,
        /// `keyed`.
        keyed: bool,
    },
    /// `InternalGeoCentroid`: the centroid and its point count.
    GeoCentroid {
        /// How many points; 0 for none, which has no centroid.
        count: i64,
        /// The centroid's latitude.
        lat: f64,
        /// The centroid's longitude.
        lon: f64,
    },
    /// `InternalGeoBounds`: the six extremes and `wrap_longitude`.
    GeoBounds {
        /// The largest latitude.
        top: f64,
        /// The smallest latitude.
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
    /// `InternalStats`.
    Stats {
        /// How many values.
        count: i64,
        /// The smallest; positive infinity for none.
        min: f64,
        /// The largest; negative infinity for none.
        max: f64,
        /// The sum.
        sum: f64,
    },
}
