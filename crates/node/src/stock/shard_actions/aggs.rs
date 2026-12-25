//! A query phase's aggregations: which the engines serve on a Rust-held
//! shard, and their shard-level results written as stock
//! `InternalAggregations`, which the Java coordinator reduces.
//!
//! The numeric metrics are served: `min`, `max`, `sum`, `avg`,
//! `value_count` and `stats`, each as the `Internal*` result a Java shard
//! answers. Every other aggregation, and pipeline aggregations, are refused
//! by name before the engines are asked.

use oss_reader::aggs::partial::{Format, Partial, Value};
use oss_stock_wire::DocValueFormat;
use oss_stock_wire::aggs::{
    AggResult, Avg, InternalAggregation, InternalAggregations, SingleValue, Stats,
};
use oss_transport::actions::search_shard::Source;
use oss_transport::actions::search_shard::aggs::{AggKind, AggRequest};
use oss_transport::exception::RemoteException;
use oss_transport::stream::Output;

use super::refuse;

/// The bytes a metric result takes besides its name: the writeable's
/// name, the metadata marker, a date format (about a hundred bytes) and
/// up to four numbers.
const RESULT_BYTES: usize = 256;

/// Refuses the aggregations of `source` the engines do not serve here.
pub(super) fn check(source: &Source) -> Result<(), RemoteException> {
    if !source.pipelines.is_empty() {
        return Err(not_served("pipeline aggregations"));
    }
    for agg in &source.aggregations {
        if !served(agg.kind) || !agg.subs.is_empty() {
            // ALLOC: one message per refused request.
            return Err(not_served(&format!(
                "a {} aggregation",
                agg.kind.name()
            )));
        }
    }
    Ok(())
}

fn not_served(what: &str) -> RemoteException {
    // ALLOC: one message per refused request.
    refuse::unsupported(format!("{what} on a shard a rust node holds is not served yet"))
}

const fn served(kind: AggKind) -> bool {
    matches!(
        kind,
        AggKind::Min
            | AggKind::Max
            | AggKind::Sum
            | AggKind::Avg
            | AggKind::ValueCount
            | AggKind::Stats
    )
}

/// `DateFieldMapper.DEFAULT_DATE_TIME_FORMATTER` in UTC, at millisecond
/// resolution: the format of a date field the engine renders by default.
fn default_date() -> DocValueFormat {
    DocValueFormat::DateTime {
        // ALLOC: three short names, once a date metric.
        pattern: "strict_date_time_no_millis||strict_date_optional_time||epoch_millis".to_owned(),
        print_pattern: Some("strict_date_optional_time".to_owned()),
        zone: "Z".to_owned(),
        resolution: 0,
    }
}

/// The stock format of a metric's field; `None` for the format of a
/// `terms` key, which no metric has.
fn format(format: Format) -> Option<DocValueFormat> {
    match format {
        Format::Date => Some(default_date()),
        Format::Boolean => Some(DocValueFormat::Boolean),
        Format::Raw => Some(DocValueFormat::Raw),
        Format::Double => None,
    }
}

fn wrong(asked: &AggRequest) -> RemoteException {
    // ALLOC: one message per failed query phase.
    refuse::illegal_state(format!(
        "the reader answered the {} aggregation [{}] with another result",
        asked.kind.name(),
        asked.name
    ))
}

fn count(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// One result as the Java shard writes it, if it answers `asked`.
fn result(asked: &AggRequest, part: &Partial) -> Result<AggResult, RemoteException> {
    if part.name != asked.name {
        return Err(wrong(asked));
    }
    let format = format(part.format).ok_or_else(|| wrong(asked))?;
    // ALLOC: a date format's names, once a result.
    let f = || format.clone();
    let single = |value: f64| SingleValue { format: f(), value };
    Ok(match (asked.kind, &part.value) {
        (AggKind::Min, Value::Min(v)) => AggResult::Min(single(*v)),
        (AggKind::Max, Value::Max(v)) => AggResult::Max(single(*v)),
        (AggKind::Sum, Value::Sum(v)) => AggResult::Sum(single(*v)),
        (AggKind::Avg, Value::Avg { sum, count: n }) => AggResult::Avg(Avg {
            format: f(),
            sum: *sum,
            count: count(*n),
        }),
        (AggKind::ValueCount, Value::ValueCount(n)) => AggResult::ValueCount(count(*n)),
        (
            AggKind::Stats,
            Value::Stats {
                count: n,
                sum,
                min,
                max,
            },
        ) => AggResult::Stats(Stats {
            format: f(),
            count: count(*n),
            min: *min,
            max: *max,
            sum: *sum,
        }),
        _ => return Err(wrong(asked)),
    })
}

/// The shard's results for `asked`, in request order, as the bytes a
/// `QuerySearchResult` carries; `None` when none were asked.
pub(super) fn write(
    asked: &[AggRequest],
    parts: &[Partial],
) -> Result<Option<Vec<u8>>, RemoteException> {
    if asked.is_empty() && parts.is_empty() {
        return Ok(None);
    }
    if asked.len() != parts.len() {
        // ALLOC: one message per failed query phase.
        return Err(refuse::illegal_state(format!(
            "the reader answered {} aggregations for {}",
            parts.len(),
            asked.len()
        )));
    }
    // ALLOC: one result an aggregation, at most the request's 64.
    let mut results = Vec::with_capacity(asked.len());
    for (a, p) in asked.iter().zip(parts) {
        // ALLOC: the name, once an aggregation.
        results.push(InternalAggregation::new(a.name.clone(), result(a, p)?));
    }
    let limit = asked
        .iter()
        .map(|a| a.name.len().saturating_add(RESULT_BYTES))
        .fold(RESULT_BYTES, usize::saturating_add);
    // ALLOC: the results' bytes, bounded by `limit`: the request's names
    // and a few hundred bytes for each of its at most 64 results.
    let mut bytes = Vec::new();
    InternalAggregations::new(results)
        .write(&mut Output::new(&mut bytes, limit))
        .map_err(|e| {
            // ALLOC: one message per failed query phase.
            refuse::illegal_state(format!("the aggregations were not written: {e}"))
        })?;
    Ok(Some(bytes))
}
