//! A query phase's aggregations: which the engines serve on a Rust-held
//! shard, and their shard-level results written as stock
//! `InternalAggregations`, which the Java coordinator reduces.
//!
//! The numeric metrics (`min`, `max`, `sum`, `avg`, `value_count`,
//! `stats`) are built here, each as the `Internal*` result a Java shard
//! answers, over any field format the reader gives. Every other aggregation
//! the source reader reads (buckets with their sub-aggregations, sketches,
//! geo metrics) is written by the serverless node's own forwarded-search
//! answer, which the Java serverless shell already reduces as stock results,
//! then read back as stock `InternalAggregations` and held against the
//! request at every depth ([`super::aggs_tree`]), so a result the stock
//! reader would not read, or one another request would get, fails the
//! shard rather than reaching the coordinator. Pipeline aggregations need nothing from a shard: the
//! coordinator runs them over the reduced results, as it does for a Java
//! shard's.

use oss_reader::aggs::partial::{Format, Partial, Value};
use oss_stock_wire::DocValueFormat;
use oss_stock_wire::aggs::{
    AggResult, Avg, InternalAggregation, InternalAggregations, SingleValue, Stats,
};
use oss_transport::actions::search_shard::MAX_BYTES;
use oss_transport::actions::search_shard::aggs::{AggKind, AggRequest, write_answers};
use oss_transport::exception::RemoteException;
use oss_transport::stream::{Input, Output};

use super::refuse;

/// Whether this module builds `kind`'s result itself.
const fn metric(kind: AggKind) -> bool {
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
pub(crate) fn default_date() -> DocValueFormat {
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

pub(super) fn wrong(asked: &AggRequest) -> RemoteException {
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
        if p.name != a.name {
            return Err(wrong(a));
        }
        if metric(a.kind) {
            // ALLOC: the name, once an aggregation.
            results.push(InternalAggregation::new(a.name.clone(), result(a, p)?));
        } else {
            results.push(shared(a, asked, p)?);
        }
    }
    // ALLOC: the results' bytes, bounded by a forwarded answer's limit.
    let mut bytes = Vec::new();
    InternalAggregations::new(results)
        .write(&mut Output::new(&mut bytes, MAX_BYTES))
        .map_err(|e| {
            // ALLOC: one message per failed query phase.
            refuse::illegal_state(format!("the aggregations were not written: {e}"))
        })?;
    Ok(Some(bytes))
}

/// `part`, the result of `asked`, as the serverless forwarded answer writes
/// it, read back as the stock result it must be.
fn shared(
    asked: &AggRequest,
    all: &[AggRequest],
    part: &Partial,
) -> Result<InternalAggregation, RemoteException> {
    let answers = crate::search_shard_action::answers(std::slice::from_ref(part), all)?;
    // ALLOC: one result's bytes, bounded by a forwarded answer's limit.
    let mut bytes = Vec::new();
    write_answers(&answers, &mut Output::new(&mut bytes, MAX_BYTES)).map_err(|e| {
        // ALLOC: one message per failed query phase.
        refuse::illegal_state(format!(
            "the aggregation [{}] was not written: {e}",
            asked.name
        ))
    })?;
    let mut input = Input::new(&bytes);
    let read = InternalAggregations::read(&mut input).and_then(|r| {
        input
            .finish("an aggregation result")
            .map(|()| r)
            .map_err(Into::into)
    });
    let mut read = read.map_err(|e| {
        // ALLOC: one message per failed query phase.
        refuse::illegal_state(format!(
            "the {} aggregation [{}] is not a stock result: {e}",
            asked.kind.name(),
            asked.name
        ))
    })?;
    match (read.aggregations.pop(), read.aggregations.is_empty()) {
        (Some(mut one), true) => {
            super::aggs_tree::hold(asked, &mut one)?;
            Ok(one)
        }
        _ => Err(wrong(asked)),
    }
}
