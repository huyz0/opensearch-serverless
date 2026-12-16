//! Resolving an aggregation's field as `ValuesSourceConfig.resolve` and
//! `ValuesSourceRegistry.getAggregator` resolve it, at OpenSearch 3.10.0.

use crate::mapping_served::Served;
use oss_blob::BlobStore;

use crate::OpenShard;
use crate::aggs::bucket::composite_collect;
use crate::aggs::metric::{Metric, MetricAgg};
use crate::aggs::partial::Format;
use crate::failure::Failure;
use crate::mapping::FieldType;
use crate::search::ShardError;

/// What `ValuesSourceConfig` resolved an aggregation's field to.
pub(crate) enum Resolved {
    /// No such field: the aggregation sees no value.
    Unmapped,
    /// A numeric field's doc values, and how its values are shown.
    Numeric(Format),
    /// A keyword field's global ordinals, for a `terms`.
    Keyword,
    /// No field: a `filters` reads queries.
    Queries,
    /// No field: a `top_hits` reads the matches of its bucket.
    Hits,
    /// A `composite`: its sources read their own fields; whether it runs.
    Composite(bool),
    /// A `geo_point` field's doc values, for `geo_centroid` and `geo_bounds`.
    Geo,
    /// A `geo_point` field's doc values, for a grid.
    Grid,
}

/// The text of `Field [<name>] of type [<type>]`'s type.
pub(crate) fn type_name(ty: &FieldType) -> &str {
    match ty {
        FieldType::Text => "text",
        FieldType::Keyword => "keyword",
        FieldType::Int { name, .. } => name,
        FieldType::Long => "long",
        FieldType::Date => "date",
        FieldType::Float => "float",
        FieldType::Double => "double",
        FieldType::HalfFloat => "half_float",
        FieldType::Scaled(_) => "scaled_float",
        FieldType::GeoPoint => "geo_point",
        FieldType::Ip => "ip",
        FieldType::Boolean => "boolean",
        FieldType::Wildcard => "wildcard",
        FieldType::Unsupported(what) => what,
    }
}

pub(crate) fn bad_request(failure: Failure) -> ShardError {
    ShardError {
        status: 400,
        failure,
    }
}

/// `TextFieldMapper.TextFieldType.fielddataBuilder`'s refusal.
pub(crate) fn text_fielddata(name: &str) -> ShardError {
    bad_request(Failure::plain(
        "illegal_argument_exception",
        // ALLOC: error path; one message.
        format!(
            "Text fields are not optimised for operations that require per-document field data \
             like aggregations and sorting, so these operations are disabled by default. Please \
             use a keyword field instead. Alternatively, set fielddata=true on [{name}] in order \
             to load field data by uninverting the inverted index. Note that this can use \
             significant memory."
        ),
    ))
}

/// Whether `metric` aggregates a `float` or `double` field's values: the
/// metrics and the `histogram` and `range` buckets, which key by doubles, are served.
fn reads_decimal(metric: Metric) -> bool {
    matches!(
        metric,
        Metric::Min
            | Metric::Max
            | Metric::Sum
            | Metric::Avg
            | Metric::Stats
            | Metric::ExtendedStats
            | Metric::ValueCount
            | Metric::Cardinality
            | Metric::Percentiles
            | Metric::PercentileRanks
            | Metric::MedianAbsoluteDeviation
            | Metric::Histogram
            | Metric::Range
            | Metric::Terms
    )
}

/// `ip_range` reads an `ip` field's values (`CoreValuesSourceType.IP`); an
/// unmapped field counts nothing, as its range filters match nothing.
fn check_ip_range<S: BlobStore + 'static>(
    agg: &MetricAgg,
    shard: &OpenShard<S>,
) -> Result<(), ShardError> {
    match shard.meta.mapping.get(&agg.field) {
        None => Ok(()),
        Some(f) if f.ty == FieldType::Ip => Ok(()),
        Some(f) => Err(bad_request(Failure::plain(
            "illegal_argument_exception",
            // ALLOC: error path; one message.
            format!(
                "Field [{}] of type [{}] is not supported for aggregation [ip_range]",
                agg.field,
                type_name(&f.ty)
            ),
        ))),
    }
}

/// How the engine reads the values of `agg`'s field.
pub(crate) fn value_kind<S: BlobStore + 'static>(
    agg: &MetricAgg,
    shard: &OpenShard<S>,
) -> lucene_aggs::metric_aggs::ValueKind {
    use lucene_aggs::metric_aggs::ValueKind;
    if agg.script.is_some() || agg.scripted.is_some() || agg.metric == Metric::GeoDistance {
        return ValueKind::Double;
    }
    match shard.meta.mapping.get(&agg.field).map(|f| &f.ty) {
        Some(FieldType::Double) => ValueKind::Double,
        Some(FieldType::Float) => ValueKind::Float,
        Some(FieldType::HalfFloat) => ValueKind::HalfFloat,
        Some(FieldType::Scaled(bits)) => ValueKind::Scaled(*bits),
        _ => ValueKind::Long,
    }
}

/// The read of a field a keyword with a normalizer is served to, for the
/// aggregations that read its normalised doc values.
pub(super) fn served_read(metric: Metric) -> Option<Served> {
    match metric {
        Metric::Terms => Some(Served::TermsAgg),
        Metric::Cardinality => Some(Served::CardinalityAgg),
        Metric::ValueCount => Some(Served::ValueCountAgg),
        Metric::RareTerms => Some(Served::RareTerms),
        Metric::SignificantTerms => Some(Served::SignificantTerms),
        _ => None,
    }
}

/// Resolves `agg`'s field in `shard`'s mapping.
pub(crate) fn resolve<S: BlobStore + 'static>(
    agg: &MetricAgg,
    shard: &OpenShard<S>,
) -> Result<Resolved, ShardError> {
    if agg.metric == Metric::IpRange {
        check_ip_range(agg, shard)?;
    }
    if crate::aggs::bucket::filters_collect::counts_by_query(agg) {
        return Ok(Resolved::Queries);
    }
    if agg.top_hits.is_some() {
        return Ok(Resolved::Hits);
    }
    if agg.composite.is_some() {
        crate::aggs::bucket::multi_collect::check(agg, shard)?;
        return Ok(Resolved::Composite(composite_collect::runs(agg, shard)?));
    }
    if agg.metric == Metric::WeightedAvg {
        return super::weighted::resolve(agg, shard);
    }
    if agg.script.is_some() || agg.scripted.is_some() {
        super::missing::check(agg, super::missing::Over::Script)?;
        // A script's `terms` is `DoubleTerms`, its keys written as doubles.
        return Ok(Resolved::Numeric(if agg.metric == Metric::Terms {
            Format::Double
        } else {
            Format::Raw
        }));
    }
    let Some(field) = shard.meta.mapping.get(&agg.field) else {
        super::missing::check(agg, super::missing::Over::Unmapped)?;
        return Ok(Resolved::Unmapped);
    };
    let grid = crate::aggs::bucket::geo_grid_collect::kind_of(agg.metric).is_some();
    if matches!(
        agg.metric,
        Metric::GeoCentroid | Metric::GeoBounds | Metric::GeoDistance
    ) || grid
    {
        if field.ty != FieldType::GeoPoint {
            return Err(bad_request(Failure::plain(
                "illegal_argument_exception",
                // ALLOC: error path; one message.
                format!(
                    "Field [{}] of type [{}] is not supported for aggregation [{}]",
                    agg.field,
                    type_name(&field.ty),
                    agg.metric.name()
                ),
            )));
        }
        if !field.doc_values {
            return Err(bad_request(Failure::plain(
                "illegal_argument_exception",
                // ALLOC: error path; one message.
                format!(
                    "Can't load fielddata on [{}] because fielddata is unsupported on fields of \
                     type [geo_point]. Use doc values instead.",
                    agg.field
                ),
            )));
        }
        // A `geo_distance` counts distances as a `range` counts a double field's values.
        return Ok(if agg.metric == Metric::GeoDistance {
            Resolved::Numeric(Format::Raw)
        } else if grid {
            Resolved::Grid
        } else {
            Resolved::Geo
        });
    }
    let served = served_read(agg.metric);
    let ty = served.map_or(&field.ty, |read| field.read_ty(read));
    let format = match ty {
        FieldType::Int { .. } | FieldType::Long | FieldType::Date
            if agg.metric == Metric::SignificantTerms
                || (agg.metric == Metric::RareTerms && *ty == FieldType::Date) =>
        {
            return Err(bad_request(Failure::plain(
                "illegal_argument_exception",
                // ALLOC: error path; one message.
                format!(
                    "[{}] of the {} field [{}] is not supported by this node yet",
                    agg.metric.name(),
                    type_name(ty),
                    agg.field
                ),
            )));
        }
        FieldType::Float | FieldType::Double | FieldType::HalfFloat | FieldType::Scaled(_)
            if agg.metric == Metric::Terms =>
        {
            Format::Double
        }
        FieldType::Float | FieldType::Double | FieldType::HalfFloat | FieldType::Scaled(_)
            if reads_decimal(agg.metric) =>
        {
            Format::Raw
        }
        FieldType::Float | FieldType::Double | FieldType::HalfFloat | FieldType::Scaled(_)
            if matches!(agg.metric, Metric::DateHistogram | Metric::DateRange) =>
        {
            return Err(bad_request(Failure::plain(
                "illegal_argument_exception",
                // ALLOC: error path; one message.
                format!(
                    "Field [{}] of type [{}] is not supported for aggregation [{}]",
                    agg.field,
                    type_name(ty),
                    agg.metric.name()
                ),
            )));
        }
        FieldType::Float | FieldType::Double | FieldType::HalfFloat | FieldType::Scaled(_) => {
            return Err(bad_request(Failure::plain(
                "illegal_argument_exception",
                // ALLOC: error path; one message.
                format!(
                    "[{}] of the {} field [{}] is not supported by this node yet",
                    agg.metric.name(),
                    type_name(ty),
                    agg.field
                ),
            )));
        }
        // `median_absolute_deviation` registers numbers alone.
        FieldType::Date if agg.metric == Metric::MedianAbsoluteDeviation => {
            return Err(bad_request(Failure::plain(
                "illegal_argument_exception",
                // ALLOC: error path; one message.
                format!(
                    "Field [{}] of type [date] is not supported for aggregation [{}]",
                    agg.field,
                    agg.metric.name()
                ),
            )));
        }
        FieldType::Int { .. } | FieldType::Long => Format::Raw,
        FieldType::Date => Format::Date,
        FieldType::Text => return Err(text_fielddata(&agg.field)),
        FieldType::Keyword
            if matches!(
                agg.metric,
                Metric::Terms | Metric::Cardinality | Metric::SignificantTerms | Metric::RareTerms
            ) =>
        {
            Format::Raw
        }
        // Counted by the field's ordinals (`ordinal_values`).
        FieldType::Keyword | FieldType::Ip if agg.metric == Metric::ValueCount => Format::Raw,
        FieldType::Keyword | FieldType::Wildcard => {
            return Err(bad_request(Failure::plain(
                "illegal_argument_exception",
                // ALLOC: error path; one message.
                format!(
                    "Field [{}] of type [{}] is not supported for aggregation [{}]",
                    agg.field,
                    type_name(ty),
                    agg.metric.name()
                ),
            )));
        }
        FieldType::GeoPoint if matches!(agg.metric, Metric::ValueCount | Metric::Cardinality) => {
            Format::Raw
        }
        FieldType::GeoPoint => {
            return Err(bad_request(Failure::plain(
                "illegal_argument_exception",
                // ALLOC: error path; one message.
                format!(
                    "Field [{}] of type [geo_point] is not supported for aggregation [{}]",
                    agg.field,
                    agg.metric.name()
                ),
            )));
        }
        // `terms` and `cardinality` read an address's bytes as a keyword's.
        FieldType::Ip if matches!(agg.metric, Metric::Terms | Metric::Cardinality) => {
            if let Some(option) = agg.terms.as_ref().and_then(|t| t.keyword.first_set()) {
                return Err(bad_request(Failure::plain(
                    "illegal_argument_exception",
                    // ALLOC: error path; one message.
                    format!(
                        "[{option}] of the ip field [{}] is not supported by this node yet",
                        agg.field
                    ),
                )));
            }
            Format::Raw
        }
        FieldType::Ip if !matches!(agg.metric, Metric::SignificantTerms | Metric::RareTerms) => {
            return Err(bad_request(Failure::plain(
                "illegal_argument_exception",
                // ALLOC: error path; one message.
                format!(
                    "Field [{}] of type [ip] is not supported for aggregation [{}]",
                    agg.field,
                    agg.metric.name()
                ),
            )));
        }
        // `BooleanFieldType.docValueFormat`: the doc values 1 and 0, also as
        // `true` and `false`.
        FieldType::Boolean
            if matches!(
                agg.metric,
                Metric::Terms
                    | Metric::Min
                    | Metric::Max
                    | Metric::Sum
                    | Metric::Avg
                    | Metric::Stats
                    | Metric::ValueCount
                    | Metric::Cardinality
                    | Metric::Histogram
            ) =>
        {
            Format::Boolean
        }
        other @ (FieldType::Unsupported(_) | FieldType::Ip | FieldType::Boolean) => {
            let what = other.refusal_name();
            return Err(bad_request(Failure::plain(
                "illegal_argument_exception",
                // ALLOC: error path; one message.
                format!(
                    "aggregating {what} [{}] is not supported by this node yet",
                    agg.field
                ),
            )));
        }
    };
    if !field.doc_values {
        return Err(bad_request(Failure::plain(
            "illegal_argument_exception",
            // ALLOC: error path; one message.
            format!(
                "Can't load fielddata on [{}] because fielddata is unsupported on fields of type \
                 [{}]. Use doc values instead.",
                agg.field,
                type_name(ty)
            ),
        )));
    }
    // Once the field is one the aggregation reads, as Java replaces missing
    // values after resolving the values source.
    super::missing::check(agg, super::missing::Over::Field(ty))?;
    if (matches!(ty, FieldType::Keyword | FieldType::Ip) && agg.metric != Metric::ValueCount)
        || agg.metric == Metric::RareTerms
    {
        return Ok(Resolved::Keyword);
    }
    if let Some(option) = agg.terms.as_ref().and_then(|t| t.keyword.first_set()) {
        return Err(bad_request(Failure::plain(
            "illegal_argument_exception",
            // ALLOC: error path; one message.
            format!(
                "[{option}] of the numeric field [{}] is not supported by this node yet",
                agg.field
            ),
        )));
    }
    Ok(Resolved::Numeric(format))
}
