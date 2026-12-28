//! A numeric metric's `missing` (`CoreValuesSourceType.NUMERIC.replaceMissing`
//! and `MissingValues.replaceMissing` at OpenSearch 3.10.0): the text as
//! written, read by `Double.parseDouble`; a document without a value reads
//! that double (a `value_count` only counts it).
//!
//! Served on `min`, `max`, `sum`, `avg`, `stats`, `extended_stats`,
//! `value_count`, `median_absolute_deviation`, `percentiles` and
//! `percentile_ranks` of an integer, `long`,
//! `double` or `float` field. The engine takes the value in the column's
//! encoding, so an integer or `long` field takes one only when the double is
//! a long, and a `float` field only when it is a float.
//! The rest is refused by name: a keyword or `ip` field (stock takes its text
//! as a value of the field), a date (its text is a date), a `half_float`
//! or `scaled_float` (no exact encoding), an unmapped field (every document
//! would read the value), and a script.

use lucene_aggs::metric_aggs::ValueKind;
use lucene_util::numeric_utils::{double_to_sortable_long, float_to_sortable_int};

use crate::aggs::metric::percentiles::java_parse_double;
use crate::aggs::metric::resolve::{bad_request, type_name};
use crate::aggs::metric::{Metric, MetricAgg};
use crate::failure::Failure;
use crate::mapping::FieldType;
use crate::search::ShardError;

/// What an aggregation's values come from, for [`check`].
pub(crate) enum Over<'a> {
    /// A script: stock gives every document the value.
    Script,
    /// No mapped field: stock gives every document the value.
    Unmapped,
    /// A mapped field the aggregation reads, of this type.
    Field(&'a FieldType),
}

/// Whether `agg` may take `missing` over `over`; the shard failure when it
/// may not.
pub(crate) fn check(agg: &MetricAgg, over: Over<'_>) -> Result<(), ShardError> {
    let Some(text) = agg.missing.as_deref() else {
        return Ok(());
    };
    let refuse = |what: &str| {
        Err(bad_request(Failure::plain(
            "illegal_argument_exception",
            // ALLOC: error path; one message.
            format!(
                "the [missing] of a [{}] aggregation{what} is not supported by this node yet",
                agg.metric.name()
            ),
        )))
    };
    if !matches!(
        agg.metric,
        Metric::Min
            | Metric::Max
            | Metric::Sum
            | Metric::Avg
            | Metric::Stats
            | Metric::ExtendedStats
            | Metric::ValueCount
            | Metric::MedianAbsoluteDeviation
            | Metric::WeightedAvg
            | Metric::Percentiles
            | Metric::PercentileRanks
    ) {
        return refuse("");
    }
    // Stock parses a boolean field's as `true` or `false`.
    if let Over::Field(FieldType::Boolean) = over {
        return refuse(" over a boolean field");
    }
    // Stock takes a keyword's or an address's text as it is.
    if let Over::Field(ty @ (FieldType::Keyword | FieldType::Ip)) = over {
        // ALLOC: error path; one message.
        return refuse(&format!(
            " over the {} field [{}]",
            type_name(ty),
            agg.field
        ));
    }
    // Stock parses the value on every values source, an empty or a script
    // one too, so a value it cannot parse fails first.
    let Some(value) = java_parse_double(text) else {
        return Err(bad_request(Failure::plain(
            "number_format_exception",
            // ALLOC: error path; one message.
            format!("For input string: \"{text}\""),
        )));
    };
    let ty = match over {
        Over::Script => return refuse(" over a script"),
        Over::Unmapped => return refuse(" without a mapped field"),
        Over::Field(ty) => ty,
    };
    // ARITH: none; narrowings compared back to themselves.
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    match ty {
        FieldType::Double => Ok(()),
        // `value_count` reads `longValues` and only counts; the others read
        // `doubleValues`, which give the double itself, so the long column
        // takes it only when it is a long.
        FieldType::Int { .. } | FieldType::Long
            if agg.metric == Metric::ValueCount || (value as i64) as f64 == value =>
        {
            Ok(())
        }
        FieldType::Float if f64::from(value as f32) == value || value.is_nan() => Ok(()),
        // ALLOC: error path; one message.
        other => refuse(&format!(
            " over the {} field [{}]",
            type_name(other),
            agg.field
        )),
    }
}

/// `agg`'s `missing` in the encoding of a column of `kind`, once [`check`]
/// has passed; `None` when it has none.
pub(crate) fn encoded(agg: &MetricAgg, kind: ValueKind) -> Option<i64> {
    let value = java_parse_double(agg.missing.as_deref()?)?;
    // ARITH: none; [`check`] passed only a long for a long column, or any
    // value for a `value_count`, whose values are only counted.
    #[allow(clippy::cast_possible_truncation)]
    match kind {
        ValueKind::Long => Some(value as i64),
        ValueKind::Double => Some(double_to_sortable_long(value)),
        ValueKind::Float => Some(i64::from(float_to_sortable_int(value as f32))),
        ValueKind::HalfFloat | ValueKind::Scaled(_) => None,
    }
}
