//! The aggregations of a forwarded search: `AggregatorFactories.Builder` as
//! the Java shell writes it, for the single-value metrics a Rust node runs
//! (`min`, `max`, `sum`, `avg`, `value_count`, `stats` over one field), and the
//! shard's `InternalAggregations` answering them.
//!
//! Anything past that (metadata, a
//! script, a format, a `missing` value, a time zone, another type) is
//! refused by name.

use super::Refusal;
pub use super::aggs_answer::write_answers;
pub(super) use super::aggs_answer::write_one;
use super::aggs_geo::{self, GeoDistanceRequest};
use super::aggs_histogram::{self, DateHistogramAnswer, DateHistogramRequest};
use super::aggs_multi::{self, MultiAnswer, MultiRequest};
use super::aggs_percentiles::{self, PercentilesRequest};
use super::aggs_pipeline::{self, MAX_PIPELINES, PipelinePlace};
use super::aggs_range::{self, RangeAnswer, RangesRequest};
use super::aggs_rare::{self, RareAnswer, RareRequest};
use super::aggs_terms::{self, TermsAnswer, TermsRequest};
use crate::error::WireError;
use crate::stream::{Input, Output};

/// The most aggregations one request may carry.
pub const MAX_AGGREGATIONS: usize = 64;

pub use super::aggs_kind::AggKind;

/// One aggregation asked for.
#[derive(Debug, Clone, PartialEq)]
pub struct AggRequest {
    /// The aggregation's name.
    pub name: String,
    /// What it computes.
    pub kind: AggKind,
    /// The field it reads.
    pub field: String,
    /// A `cardinality`'s `precision_threshold`.
    pub precision_threshold: Option<i64>,
    /// A `percentiles`' or `percentile_ranks`' keys and options.
    pub percentiles: Option<PercentilesRequest>,
    /// A `terms`' options.
    pub terms: Option<TermsRequest>,
    /// A `date_histogram`'s options.
    pub histogram: Option<DateHistogramRequest>,
    /// A `range`'s or `date_range`'s ranges.
    pub ranges: Option<RangesRequest>,
    /// A `geo_distance`'s origin, distance type and unit; its ranges are in `ranges`.
    pub geo: Option<GeoDistanceRequest>,
    /// A `rare_terms`' options.
    pub rare: Option<RareRequest>,
    /// A `multi_terms`' terms and options.
    pub multi: Option<MultiRequest>,
    /// A `geo_bounds`' `wrap_longitude`; true for every other aggregation.
    pub wrap_longitude: bool,
    /// The sub-aggregations of a bucket aggregation, in request order.
    pub subs: Vec<AggRequest>,
}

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

/// A result with the name of its aggregation.
#[derive(Debug, Clone, PartialEq)]
pub struct AggAnswer<'a> {
    /// The aggregation's name.
    pub name: &'a str,
    /// Its value.
    pub value: AggValue,
    /// Whether the field is a date, which the answer's format says
    /// (`DocValueFormat.DateTime` of the default date format) in place of
    /// `raw`.
    pub date: bool,
}

/// `out.writeNamedWriteable(format)` of `DocValueFormat.RAW`, or of the
/// `DocValueFormat.DateTime` a date field of the default format, in UTC and
/// in milliseconds, has.
pub(super) fn write_format(out: &mut Output<'_>, date: bool) -> Result<(), WireError> {
    if !date {
        return out.string("raw"); // writes nothing more
    }
    out.string("date_time")?;
    out.string("strict_date_time_no_millis||strict_date_optional_time||epoch_millis")?;
    out.optional_string(Some("strict_date_optional_time"))?;
    out.string("Z")?; // UTC
    out.vint(0) // `Resolution.MILLISECONDS`
}

/// A generic value that is null (`writeGenericValue(null)` is the byte -1).
fn null_generic(input: &mut Input<'_>, what: &'static str) -> Result<(), Refusal> {
    match input.byte(what)? {
        0xFF => Ok(()),
        _ => Err(Refusal::Unsupported(what)),
    }
}

fn none(input: &mut Input<'_>, what: &'static str) -> Result<(), Refusal> {
    if input.bool(what)? {
        return Err(Refusal::Unsupported(what));
    }
    Ok(())
}

/// An empty `AggregatorFactories.Builder`: no aggregation, no pipeline.
fn empty_builder(input: &mut Input<'_>, what: &'static str) -> Result<(), Refusal> {
    if input.vint(what)? != 0 || input.vint(what)? != 0 {
        return Err(Refusal::Unsupported(what));
    }
    Ok(())
}

/// How deep sub-aggregations may nest.
const MAX_DEPTH: usize = 3;

/// Reads the `AggregatorFactories.Builder` after its presence flag was read
/// as true, with its pipeline aggregations.
///
/// # Errors
///
/// [`Refusal`] for malformed bytes or an aggregation this node does not run.
pub fn read_with_pipelines(
    input: &mut Input<'_>,
) -> Result<(Vec<AggRequest>, Vec<PipelinePlace>), Refusal> {
    let mut budget = MAX_AGGREGATIONS;
    let mut pipelines = MAX_PIPELINES;
    // ALLOC: empty.
    let mut places = Vec::new();
    let aggs = read_builder(
        input,
        &mut Walk {
            depth: 0,
            budget: &mut budget,
            pipelines: &mut pipelines,
            // ALLOC: empty.
            hosts: Vec::new(),
            places: &mut places,
        },
    )?;
    Ok((aggs, places))
}

/// [`read_with_pipelines`] for a builder that holds no pipeline aggregation.
///
/// # Errors
///
/// As it, and [`Refusal::Unsupported`] for a pipeline aggregation.
pub fn read(input: &mut Input<'_>) -> Result<Vec<AggRequest>, Refusal> {
    let (aggs, places) = read_with_pipelines(input)?;
    if !places.is_empty() {
        return Err(Refusal::Unsupported("pipeline aggregations"));
    }
    Ok(aggs)
}

/// Where a read of the nested builders stands.
struct Walk<'a> {
    depth: usize,
    /// How many aggregations the whole request may still hold.
    budget: &'a mut usize,
    /// How many pipeline aggregations the whole request may still hold.
    pipelines: &'a mut usize,
    /// The names of the aggregations holding the builder being read.
    hosts: Vec<String>,
    /// The pipeline aggregations read so far.
    places: &'a mut Vec<PipelinePlace>,
}

/// One `AggregatorFactories.Builder`: the aggregations, then the pipeline
/// aggregations.
fn read_builder(input: &mut Input<'_>, walk: &mut Walk<'_>) -> Result<Vec<AggRequest>, Refusal> {
    let count = input.vint("aggregations")?;
    let count = usize::try_from(count)
        .ok()
        .filter(|n| *n <= *walk.budget)
        .ok_or(Refusal::TooLarge("aggregations"))?;
    *walk.budget = walk.budget.saturating_sub(count);
    // ALLOC: one entry an aggregation, within the request's budget.
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(read_one(input, walk)?);
    }
    aggs_pipeline::read_list(input, &walk.hosts, walk.pipelines, walk.places)?;
    Ok(out)
}

fn read_one(input: &mut Input<'_>, walk: &mut Walk<'_>) -> Result<AggRequest, Refusal> {
    let kind_name = input.string("aggregation type")?;
    let Some(kind) = AggKind::from_name(&kind_name) else {
        return Err(Refusal::Unsupported("an aggregation of another type"));
    };
    let name = input.string("aggregation name")?;
    let subs = if walk.depth >= MAX_DEPTH {
        empty_builder(input, "sub-aggregations nested so deep")?;
        // ALLOC: empty.
        Vec::new()
    } else {
        let mut inner = Walk {
            depth: walk.depth.saturating_add(1),
            budget: &mut *walk.budget,
            pipelines: &mut *walk.pipelines,
            // ALLOC: the host names, at most the nesting depth.
            hosts: walk.hosts.iter().cloned().chain([name.clone()]).collect(),
            places: &mut *walk.places,
        };
        read_builder(input, &mut inner)?
    };
    if !subs.is_empty()
        && !matches!(
            kind,
            AggKind::Terms
                | AggKind::DateHistogram
                | AggKind::Range
                | AggKind::DateRange
                | AggKind::GeoDistance
        )
    {
        return Err(Refusal::Unsupported("sub-aggregations"));
    }
    null_generic(input, "aggregation metadata")?;
    if kind == AggKind::MultiTerms {
        let multi = aggs_multi::read(input)?;
        return Ok(AggRequest {
            name,
            kind,
            // ALLOC: one field name, bounded by the request's.
            field: multi.fields.first().cloned().unwrap_or_default(),
            precision_threshold: None,
            percentiles: None,
            terms: None,
            histogram: None,
            ranges: None,
            geo: None,
            rare: None,
            multi: Some(multi),
            wrap_longitude: true,
            subs,
        });
    }
    if matches!(
        kind,
        AggKind::ValueCount | AggKind::Cardinality | AggKind::Terms | AggKind::RareTerms
    ) {
        // `serializeTargetValueType`: a null writeable.
        none(input, "a value type target")?;
    }
    let field = input
        .optional_string("aggregation field")?
        .ok_or(Refusal::Unsupported("an aggregation without a field"))?;
    none(input, "an aggregation script")?;
    none(input, "an aggregation value type")?;
    if input.optional_string("aggregation format")?.is_some() {
        return Err(Refusal::Unsupported("an aggregation format"));
    }
    null_generic(input, "an aggregation missing value")?;
    none(input, "an aggregation time zone")?;
    let mut precision_threshold = None;
    if kind == AggKind::Cardinality {
        if input.bool("a precision threshold flag")? {
            precision_threshold = Some(input.long("a precision threshold")?);
        }
        if input.optional_string("an execution hint")?.is_some() {
            return Err(Refusal::Unsupported("an execution hint"));
        }
    }
    // `GeoBoundsAggregationBuilder.innerWriteTo`.
    let wrap_longitude = if kind == AggKind::GeoBounds {
        input.bool("wrap_longitude")?
    } else {
        true
    };
    let mut percentiles = None;
    if matches!(kind, AggKind::Percentiles | AggKind::PercentileRanks) {
        percentiles = Some(aggs_percentiles::read(input)?);
    }
    let terms = if kind == AggKind::Terms {
        Some(aggs_terms::read(input)?)
    } else {
        None
    };
    let histogram = if kind == AggKind::DateHistogram {
        Some(aggs_histogram::read(input)?)
    } else {
        None
    };
    let mut geo = None;
    let ranges = if matches!(kind, AggKind::Range | AggKind::DateRange) {
        Some(aggs_range::read(input)?)
    } else if kind == AggKind::GeoDistance {
        let (g, r) = aggs_geo::read(input)?;
        geo = Some(g);
        Some(r)
    } else {
        None
    };
    let rare = if kind == AggKind::RareTerms {
        Some(aggs_rare::read(input)?)
    } else {
        None
    };
    Ok(AggRequest {
        name,
        kind,
        field,
        precision_threshold,
        percentiles,
        terms,
        histogram,
        ranges,
        geo,
        rare,
        multi: None,
        wrap_longitude,
        subs,
    })
}

/// Writes `aggs` and their pipeline aggregations as
/// `AggregatorFactories.Builder.writeTo` does.
///
/// # Errors
///
/// [`WireError::TooLarge`] past the writer's limit.
pub fn write_with_pipelines(
    aggs: &[AggRequest],
    places: &[PipelinePlace],
    out: &mut Output<'_>,
) -> Result<(), WireError> {
    write_builder(aggs, places, &[], out)
}

/// [`write_with_pipelines`] with no pipeline aggregation.
///
/// # Errors
///
/// [`WireError::TooLarge`] past the writer's limit.
pub fn write(aggs: &[AggRequest], out: &mut Output<'_>) -> Result<(), WireError> {
    write_with_pipelines(aggs, &[], out)
}

fn write_builder(
    aggs: &[AggRequest],
    places: &[PipelinePlace],
    hosts: &[String],
    out: &mut Output<'_>,
) -> Result<(), WireError> {
    out.count(aggs.len())?;
    for agg in aggs {
        out.string(agg.kind.name())?;
        out.string(&agg.name)?;
        // ALLOC: the host names, at most the nesting depth.
        let inner: Vec<String> = hosts.iter().cloned().chain([agg.name.clone()]).collect();
        write_builder(&agg.subs, places, &inner, out)?; // sub-aggregations and their pipelines
        out.byte(0xFF)?; // metadata: null
        if let Some(m) = &agg.multi {
            aggs_multi::write(m, out)?;
            continue;
        }
        if matches!(
            agg.kind,
            AggKind::ValueCount | AggKind::Cardinality | AggKind::Terms | AggKind::RareTerms
        ) {
            out.bool(false)?; // target value type
        }
        out.optional_string(Some(&agg.field))?;
        out.bool(false)?; // script
        out.bool(false)?; // value type
        out.optional_string(None)?; // format
        out.byte(0xFF)?; // missing: null
        out.bool(false)?; // time zone
        if agg.kind == AggKind::Cardinality {
            out.bool(agg.precision_threshold.is_some())?;
            if let Some(t) = agg.precision_threshold {
                out.long(t)?;
            }
            out.optional_string(None)?; // execution hint
        }
        if let Some(t) = &agg.terms {
            aggs_terms::write(t, out)?;
        }
        if let Some(h) = &agg.histogram {
            aggs_histogram::write(h, out)?;
        }
        match (&agg.geo, &agg.ranges) {
            (Some(g), Some(r)) => aggs_geo::write(g, r, out)?,
            (None, Some(r)) => aggs_range::write(r, out)?,
            _ => {}
        }
        if let Some(r) = &agg.rare {
            aggs_rare::write(r, out)?;
        }
        if agg.kind == AggKind::GeoBounds {
            out.bool(agg.wrap_longitude)?;
        }
        if let Some(p) = &agg.percentiles {
            out.count(p.keys.len())?;
            for k in &p.keys {
                out.bytes(&k.to_bits().to_be_bytes())?;
            }
            out.bool(p.keyed)?;
            out.bool(p.compression.is_some())?;
            if let Some(c) = p.compression {
                out.byte(0)?; // the t-digest
                out.bytes(&c.to_bits().to_be_bytes())?;
            }
        }
    }
    aggs_pipeline::write_list(places, hosts, out)
}

#[cfg(test)]
#[path = "aggs_tests.rs"]
mod tests;
