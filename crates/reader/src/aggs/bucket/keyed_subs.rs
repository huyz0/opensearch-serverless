//! The sub-aggregations of a `histogram` or `date_histogram` on one shard:
//! their engine nodes under the histogram's node, each bucket's values from
//! the engine's result, and the memory they hold. A sub-aggregation is a
//! single-value or stats metric, or a keyword `terms`.

use std::collections::HashMap;

use lucene_aggs::bucket_aggs::{AggNode, AggResult};
use lucene_aggs::metric_aggs::MetricState;
use lucene_search::global_ords::GlobalOrds;
use oss_blob::BlobStore;

use crate::OpenShard;
use crate::aggs::bucket::filters_collect::Queries;
use crate::aggs::bucket::query_ranges::QueryRanges;
use crate::aggs::bucket::sub_values::BucketSubs;
use crate::aggs::bucket::{BUCKET_LIMIT, fixed_subs, keyword_subs};
use crate::aggs::metric::collect::{value_from, value_of};
use crate::aggs::metric::{Metric, MetricAgg};
use crate::aggs::partial::Value;
use crate::search::ShardError;

/// Whether `agg` is a `histogram`, a `date_histogram` or a `terms` (of a
/// numeric field, where this runs it): buckets made by the data's keys.
pub fn is_keyed(agg: &MetricAgg) -> bool {
    matches!(
        agg.metric,
        Metric::Histogram
            | Metric::DateHistogram
            | Metric::Terms
            | Metric::GeohashGrid
            | Metric::GeotileGrid
            | Metric::GeohexGrid
    )
}

/// Puts the nodes of `agg`'s sub-aggregations under `node`, the engine's
/// node for `agg`, building the ordinals of every keyword field they read
/// into `ords`.
pub fn attach<S: BlobStore + 'static>(
    node: &mut AggNode,
    agg: &MetricAgg,
    shard: &OpenShard<S>,
    ords: &mut HashMap<String, std::sync::Arc<GlobalOrds>>,
    queries: &mut Queries<'_>,
) -> Result<(), ShardError> {
    if let AggNode::Histogram { subs, .. }
    | AggNode::DateHistogram { subs, .. }
    | AggNode::NumericTerms { subs, .. }
    | AggNode::SignificantTerms {
        subs,
        cells: Some(_),
        ..
    } = node
    {
        *subs = keyword_subs::sub_nodes(agg, shard, ords, queries, false)?;
    }
    Ok(())
}

/// The shard-level result of the `histogram` or `date_histogram` `agg` from
/// the engine's `result` (none for an unmapped field), with every bucket's
/// sub-aggregation values.
pub fn value<S: BlobStore + 'static>(
    agg: &MetricAgg,
    shard: &OpenShard<S>,
    result: Option<AggResult>,
) -> Result<Value, ShardError> {
    if super::geo_grid_collect::kind_of(agg.metric).is_some() {
        return super::geo_grid_collect::value(agg, shard, result);
    }
    let (own, subs, count) = match result {
        Some(AggResult::Histogram { buckets, subs }) => {
            let count = buckets.first().map_or(0, Vec::len);
            (
                Some(AggResult::Histogram {
                    buckets,
                    // ALLOC: empty.
                    subs: Vec::new(),
                }),
                subs,
                count,
            )
        }
        Some(AggResult::DateHistogram { buckets, subs }) => {
            let count = buckets.first().map_or(0, Vec::len);
            (
                Some(AggResult::DateHistogram {
                    buckets,
                    // ALLOC: empty.
                    subs: Vec::new(),
                }),
                subs,
                count,
            )
        }
        Some(AggResult::NumericTerms { buckets, subs }) => {
            let count = buckets.first().map_or(0, |b| b.1.len());
            (
                Some(AggResult::NumericTerms {
                    buckets,
                    // ALLOC: empty.
                    subs: Vec::new(),
                }),
                subs,
                count,
            )
        }
        // ALLOC: empty.
        other => (other, Vec::new(), 0),
    };
    let mut made = match own {
        Some(result) => value_from(agg, Some(result))?,
        None => value_of(agg, &MetricState::default()),
    };
    if agg.subs.is_empty() {
        return Ok(made);
    }
    let (meta, lists) = keyword_subs::sub_values(agg, shard, subs, count, false)?;
    let subs = BucketSubs {
        meta,
        empty: keyword_subs::empty_values(agg, shard)?,
        lists,
    };
    match &mut made {
        Value::Histogram(h) => h.subs = subs,
        Value::DateHistogram(h) => h.subs = subs,
        Value::Terms(t) => {
            t.subs = subs;
            // The minimum and the order by a sub-aggregation wait for the
            // sub-aggregations' values.
            t.apply_shard_min();
            // A script's string keys are ordered once they are written back.
            if agg.script_keys.is_none() {
                t.order_by_sub();
            }
        }
        _ => {}
    }
    Ok(made)
}

/// How many values `field` holds across `shard`'s segments, from their
/// metadata: a document with several values lands in a bucket for each.
pub(super) fn values<S: BlobStore + 'static>(shard: &OpenShard<S>, field: &str) -> usize {
    let mut total = 0usize;
    for segment in shard.reader.segment_readers() {
        let Some(info) = segment
            .field_infos()
            .fields
            .iter()
            .find(|i| i.name == field)
        else {
            continue;
        };
        let Some((meta, _)) = segment.doc_values_for_field(info.number) else {
            continue;
        };
        let entry = meta
            .numeric_entry(info.number)
            .or_else(|| meta.sorted_numeric_entry(info.number).map(|e| &e.numeric));
        if let Some(entry) = entry {
            total = total.saturating_add(usize::try_from(entry.num_values).unwrap_or(0));
        }
    }
    total
}

/// The most bytes the sub-aggregations of every `histogram` and
/// `date_histogram` in `aggs` hold on `shard`, for at most `buckets`
/// buckets each.
pub fn reserved<S: BlobStore + 'static>(
    shard: &OpenShard<S>,
    aggs: &[MetricAgg],
    ranges: QueryRanges<'_>,
) -> usize {
    aggs.iter()
        .filter(|a| is_keyed(a) && !a.subs.is_empty())
        .fold(0usize, |total, agg| {
            // A keyword field holds no numeric value: its `terms` reserves
            // in `keyword_subs`.
            match buckets(shard, agg, ranges) {
                0 => total,
                buckets => {
                    total.saturating_add(fixed_subs::subs_bytes(shard, agg, buckets, 1, ranges))
                }
            }
        })
}

/// The most buckets `agg` can make on `shard`, from the segments' metadata
/// alone: a bucket holds a value of its field at least, so no more than the
/// field's values; for a `histogram` or `date_histogram` of an integer,
/// `long` or `date` field, no more than the intervals the field's span
/// crosses; and no more than the bucket limit.
pub(super) fn buckets<S: BlobStore + 'static>(
    shard: &OpenShard<S>,
    agg: &MetricAgg,
    ranges: QueryRanges<'_>,
) -> usize {
    // A script with string keys keeps every key until they are written back.
    if agg.script_keys.is_some() {
        return crate::aggs::bucket::script_keys::buckets(shard, agg);
    }
    let held = values(shard, &agg.field).min(BUCKET_LIMIT);
    span_buckets(shard, agg, ranges).map_or(held, |n| held.min(n))
}

/// The most buckets the intervals of the `histogram` or `date_histogram`
/// `agg` make across its field's span on `shard`, under one parent bucket;
/// `None` when the metadata or the interval does not bound them.
pub(super) fn span_buckets<S: BlobStore + 'static>(
    shard: &OpenShard<S>,
    agg: &MetricAgg,
    ranges: QueryRanges<'_>,
) -> Option<usize> {
    let step = shortest_step(shard, agg)?;
    let ty = &shard.meta.mapping.get(&agg.field)?.ty;
    // The values the segments hold, and those the query lets match. A query
    // matches a document by any of its values, and the histogram buckets all
    // of them: the query bounds the values only of a single-valued field.
    let asked = ranges
        .of_field(&agg.field, ty)
        .filter(|_| single_valued(shard, &agg.field));
    let (min, max) = match (span(shard, &agg.field), asked) {
        (Some((a, b)), Some((c, d))) => (a.max(c), b.min(d)),
        (Some(held), None) => held,
        (None, Some(asked)) => asked,
        (None, None) => return None,
    };
    if min > max {
        return Some(0);
    }
    // ARITH: an i128 difference of two i64s, divided by a positive step.
    #[allow(clippy::arithmetic_side_effects)]
    let crossed = (i128::from(max) - i128::from(min)) / i128::from(step);
    // The first and last intervals are partly outside the span; keys past
    // 2^53 are rounded as doubles, which can widen it by one more.
    let exact = 1_i64 << 53;
    let ends =
        if min.unsigned_abs() > exact.unsigned_abs() || max.unsigned_abs() > exact.unsigned_abs() {
            3
        } else {
            2
        };
    usize::try_from(crossed.saturating_add(ends)).ok()
}

/// The shortest interval, in the field's units, a bucket of `agg` covers:
/// `None` for anything but a `histogram` or `date_histogram` of an integer,
/// `long` or `date` field (a decimal's doc values are encoded, not its value).
fn shortest_step<S: BlobStore + 'static>(shard: &OpenShard<S>, agg: &MetricAgg) -> Option<i64> {
    use crate::mapping::FieldType;
    use lucene_aggs::bucket_aggs::{DateUnit, RoundingKind};
    const HOUR: i64 = 3_600_000;
    let ty = &shard.meta.mapping.get(&agg.field)?.ty;
    if !matches!(
        ty,
        FieldType::Int { .. } | FieldType::Long | FieldType::Date
    ) {
        return None;
    }
    let step = match agg.metric {
        Metric::Histogram => {
            let interval = agg.histogram.as_ref()?.interval;
            // ARITH: none; `as` saturates, and a fractional interval of an
            // integer field still crosses one integer at most per unit.
            #[allow(clippy::cast_possible_truncation)]
            let whole = interval.floor() as i64;
            whole.max(1)
        }
        // A region zone's daylight saving can shorten an hour to half of one
        // and a day by an hour, and a zone that skipped a whole day (Samoa
        // in 2011) shortens a week, month, quarter or year by one: the
        // calendar units take their shortest.
        Metric::DateHistogram => match agg.date_histogram.as_ref()?.rounding {
            // A region zone rounds a fixed interval in local time, so a
            // daylight-saving gap shortens a bucket: no bound.
            r if r.region.is_some() && matches!(r.kind, RoundingKind::Interval(_)) => return None,
            r => match r.kind {
                RoundingKind::Interval(ms) => ms.max(1),
                RoundingKind::Unit(DateUnit::Second) => 1_000,
                RoundingKind::Unit(DateUnit::Minute) => 60_000,
                RoundingKind::Unit(DateUnit::Hour) => HOUR / 2,
                RoundingKind::Unit(DateUnit::Day) => 23 * HOUR,
                RoundingKind::Unit(DateUnit::Week) => 6 * 24 * HOUR - HOUR,
                RoundingKind::Unit(DateUnit::Month) => 27 * 24 * HOUR - HOUR,
                RoundingKind::Unit(DateUnit::Quarter) => 88 * 24 * HOUR - HOUR,
                RoundingKind::Unit(DateUnit::Year) => 364 * 24 * HOUR - HOUR,
            },
        },
        _ => return None,
    };
    Some(step)
}

/// The least and greatest value `field` holds on `shard`, from each
/// segment's doc-values metadata (`min + gcd * (2^bits - 1)`, or a table's
/// entries); `None` when a segment's encoding does not state them, or no
/// segment holds the field.
/// Whether no document of `shard` holds more than one value of `field`: a
/// segment's sorted-numeric doc values hold as many values as documents
/// (Lucene's singleton case).
fn single_valued<S: BlobStore + 'static>(shard: &OpenShard<S>, field: &str) -> bool {
    shard.reader.segment_readers().iter().all(|segment| {
        let Some(info) = segment
            .field_infos()
            .fields
            .iter()
            .find(|i| i.name == field)
        else {
            return true;
        };
        let Some((meta, _)) = segment.doc_values_for_field(info.number) else {
            return true;
        };
        if meta.numeric_entry(info.number).is_some() {
            return true;
        }
        meta.sorted_numeric_entry(info.number)
            .is_none_or(|e| e.numeric.num_values == i64::from(e.num_docs_with_field))
    })
}

fn span<S: BlobStore + 'static>(shard: &OpenShard<S>, field: &str) -> Option<(i64, i64)> {
    let mut out: Option<(i64, i64)> = None;
    for segment in shard.reader.segment_readers() {
        let Some(info) = segment
            .field_infos()
            .fields
            .iter()
            .find(|i| i.name == field)
        else {
            continue;
        };
        let Some((meta, _)) = segment.doc_values_for_field(info.number) else {
            continue;
        };
        let Some(entry) = meta
            .numeric_entry(info.number)
            .or_else(|| meta.sorted_numeric_entry(info.number).map(|e| &e.numeric))
        else {
            continue;
        };
        if entry.num_values == 0 {
            continue;
        }
        if entry.adaptive.is_some() || entry.block_shift.is_some() {
            return None;
        }
        let (lo, hi) = match &entry.table {
            Some(table) => (*table.iter().min()?, *table.iter().max()?),
            None => {
                let bits = u32::from(entry.bits_per_value);
                let top = 1_i64
                    .checked_shl(bits)
                    .filter(|_| bits < 63)?
                    .checked_sub(1)?;
                (
                    entry.min_value,
                    entry.min_value.checked_add(entry.gcd.checked_mul(top)?)?,
                )
            }
        };
        out = Some(out.map_or((lo, hi), |(a, b)| (a.min(lo), b.max(hi))));
    }
    out
}
