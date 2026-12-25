//! The ported results, one variant a writeable name, and the dispatch from
//! a name to its reader.
//!
//! Names are those `SearchModule.registerAggregations` registers with
//! `addResultReader` at 3.10.0 (and the geo module's `geo_bounds`).

use oss_transport::stream::{Input, Output};

use super::buckets::{Filters, SingleBucket};
use super::composite::Composite;
use super::histogram::{DateHistogram, Histogram};
use super::metrics::{Avg, ExtendedStats, GeoBounds, GeoCentroid, SingleValue, Stats, WeightedAvg};
use super::range::Range;
use super::sketch::{Cardinality, MedianAbsoluteDeviation, Percentiles};
use super::terms::Terms;
use super::top_hits::TopHits;
use super::wire::read_count;
use crate::Error;

/// Every writeable name this module reads and writes. Any other name is
/// refused by name.
pub const PORTED: &[&str] = &[
    "min",
    "max",
    "sum",
    "avg",
    "value_count",
    "stats",
    "extended_stats",
    "weighted_avg",
    "cardinality",
    "tdigest_percentiles",
    "tdigest_percentile_ranks",
    "median_absolute_deviation",
    "geo_centroid",
    "geo_bounds",
    "filter",
    "global",
    "missing",
    "nested",
    "reverse_nested",
    "mapped_sampler",
    "unmapped_sampler",
    "filters",
    "sterms",
    "lterms",
    "dterms",
    "ulterms",
    "umterms",
    "histogram",
    "date_histogram",
    "range",
    "date_range",
    "geo_distance",
    "composite",
    "top_hits",
];

/// One aggregation result; its variant names the writeable.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum AggResult {
    /// `min`.
    Min(SingleValue),
    /// `max`.
    Max(SingleValue),
    /// `sum`.
    Sum(SingleValue),
    /// `avg`.
    Avg(Avg),
    /// `value_count`: the count.
    ValueCount(i64),
    /// `stats`.
    Stats(Stats),
    /// `extended_stats`.
    ExtendedStats(ExtendedStats),
    /// `weighted_avg`.
    WeightedAvg(WeightedAvg),
    /// `cardinality`.
    Cardinality(Cardinality),
    /// `tdigest_percentiles`.
    Percentiles(Percentiles),
    /// `tdigest_percentile_ranks`.
    PercentileRanks(Percentiles),
    /// `median_absolute_deviation`.
    MedianAbsoluteDeviation(MedianAbsoluteDeviation),
    /// `geo_centroid`.
    GeoCentroid(GeoCentroid),
    /// `geo_bounds`.
    GeoBounds(GeoBounds),
    /// `filter`.
    Filter(SingleBucket),
    /// `global`.
    Global(SingleBucket),
    /// `missing`.
    Missing(SingleBucket),
    /// `nested`.
    Nested(SingleBucket),
    /// `reverse_nested`.
    ReverseNested(SingleBucket),
    /// `mapped_sampler`, the result of `sampler` and `diversified_sampler`.
    Sampler(SingleBucket),
    /// `unmapped_sampler`.
    UnmappedSampler(SingleBucket),
    /// `filters`.
    Filters(Filters),
    /// `sterms`, `lterms`, `dterms`, `ulterms` or `umterms`.
    Terms(Terms),
    /// `histogram`.
    Histogram(Histogram),
    /// `date_histogram`.
    DateHistogram(DateHistogram),
    /// `range`.
    Range(Range),
    /// `date_range`.
    DateRange(Range),
    /// `geo_distance`.
    GeoDistance(Range),
    /// `composite`.
    Composite(Composite),
    /// `top_hits`.
    TopHits(Box<TopHits>),
}

impl AggResult {
    /// The writeable name `writeNamedWriteable` writes.
    pub const fn writeable_name(&self) -> &'static str {
        match self {
            Self::Min(_) => "min",
            Self::Max(_) => "max",
            Self::Sum(_) => "sum",
            Self::Avg(_) => "avg",
            Self::ValueCount(_) => "value_count",
            Self::Stats(_) => "stats",
            Self::ExtendedStats(_) => "extended_stats",
            Self::WeightedAvg(_) => "weighted_avg",
            Self::Cardinality(_) => "cardinality",
            Self::Percentiles(_) => "tdigest_percentiles",
            Self::PercentileRanks(_) => "tdigest_percentile_ranks",
            Self::MedianAbsoluteDeviation(_) => "median_absolute_deviation",
            Self::GeoCentroid(_) => "geo_centroid",
            Self::GeoBounds(_) => "geo_bounds",
            Self::Filter(_) => "filter",
            Self::Global(_) => "global",
            Self::Missing(_) => "missing",
            Self::Nested(_) => "nested",
            Self::ReverseNested(_) => "reverse_nested",
            Self::Sampler(_) => "mapped_sampler",
            Self::UnmappedSampler(_) => "unmapped_sampler",
            Self::Filters(_) => "filters",
            Self::Terms(t) => t.name(),
            Self::Histogram(_) => "histogram",
            Self::DateHistogram(_) => "date_histogram",
            Self::Range(_) => "range",
            Self::DateRange(_) => "date_range",
            Self::GeoDistance(_) => "geo_distance",
            Self::Composite(_) => "composite",
            Self::TopHits(_) => "top_hits",
        }
    }

    /// Reads the result a writeable `name` names, after its name and
    /// metadata. `depth` is the nesting of the result read.
    pub(super) fn read(name: &str, input: &mut Input<'_>, depth: usize) -> Result<Self, Error> {
        Ok(match name {
            "min" => Self::Min(SingleValue::read(input)?),
            "max" => Self::Max(SingleValue::read(input)?),
            "sum" => Self::Sum(SingleValue::read(input)?),
            "avg" => Self::Avg(Avg::read(input)?),
            "value_count" => Self::ValueCount(read_count(input, "a value count result")?),
            "stats" => Self::Stats(Stats::read(input)?),
            "extended_stats" => Self::ExtendedStats(ExtendedStats::read(input)?),
            "weighted_avg" => Self::WeightedAvg(WeightedAvg::read(input)?),
            "cardinality" => Self::Cardinality(Cardinality::read(input)?),
            "tdigest_percentiles" => Self::Percentiles(Percentiles::read(input)?),
            "tdigest_percentile_ranks" => Self::PercentileRanks(Percentiles::read(input)?),
            "median_absolute_deviation" => {
                Self::MedianAbsoluteDeviation(MedianAbsoluteDeviation::read(input)?)
            }
            "geo_centroid" => Self::GeoCentroid(GeoCentroid::read(input)?),
            "geo_bounds" => Self::GeoBounds(GeoBounds::read(input)?),
            "filter" => Self::Filter(SingleBucket::read(input, depth)?),
            "global" => Self::Global(SingleBucket::read(input, depth)?),
            "missing" => Self::Missing(SingleBucket::read(input, depth)?),
            "nested" => Self::Nested(SingleBucket::read(input, depth)?),
            "reverse_nested" => Self::ReverseNested(SingleBucket::read(input, depth)?),
            "mapped_sampler" => Self::Sampler(SingleBucket::read(input, depth)?),
            "unmapped_sampler" => Self::UnmappedSampler(SingleBucket::read(input, depth)?),
            "filters" => Self::Filters(Filters::read(input, depth)?),
            "sterms" | "lterms" | "dterms" | "ulterms" | "umterms" => {
                Self::Terms(Terms::read(name, input, depth)?)
            }
            "histogram" => Self::Histogram(Histogram::read(input, depth)?),
            "date_histogram" => Self::DateHistogram(DateHistogram::read(input, depth)?),
            "range" => Self::Range(Range::read(input, depth)?),
            "date_range" => Self::DateRange(Range::read(input, depth)?),
            "geo_distance" => Self::GeoDistance(Range::read(input, depth)?),
            "composite" => Self::Composite(Composite::read(input, depth)?),
            "top_hits" => Self::TopHits(Box::new(TopHits::read(input, depth)?)),
            other => return Err(Error::unsupported("an aggregation result", other)),
        })
    }

    /// Writes the result's own fields (`doWriteTo`).
    pub(super) fn write(&self, out: &mut Output<'_>, depth: usize) -> Result<(), Error> {
        match self {
            Self::Min(v) | Self::Max(v) | Self::Sum(v) => v.write(out),
            Self::Avg(v) => v.write(out),
            Self::ValueCount(n) => Ok(out.vlong(*n)?),
            Self::Stats(v) => v.write(out),
            Self::ExtendedStats(v) => v.write(out),
            Self::WeightedAvg(v) => v.write(out),
            Self::Cardinality(v) => v.write(out),
            Self::Percentiles(v) | Self::PercentileRanks(v) => v.write(out),
            Self::MedianAbsoluteDeviation(v) => v.write(out),
            Self::GeoCentroid(v) => v.write(out),
            Self::GeoBounds(v) => v.write(out),
            Self::Filter(b)
            | Self::Global(b)
            | Self::Missing(b)
            | Self::Nested(b)
            | Self::ReverseNested(b)
            | Self::Sampler(b)
            | Self::UnmappedSampler(b) => b.write(out, depth),
            Self::Filters(v) => v.write(out, depth),
            Self::Terms(v) => v.write(out, depth),
            Self::Histogram(v) => v.write(out, depth),
            Self::DateHistogram(v) => v.write(out, depth),
            Self::Range(v) | Self::DateRange(v) | Self::GeoDistance(v) => v.write(out, depth),
            Self::Composite(v) => v.write(out, depth),
            Self::TopHits(v) => v.write(out),
        }
    }
}
