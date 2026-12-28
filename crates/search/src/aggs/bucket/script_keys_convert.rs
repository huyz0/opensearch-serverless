//! A shard's answer to a `terms` over a script with string keys
//! ([`script_keys`](super::script_keys)): the engine kept every bucket by
//! the id of its key; the shard writes each key back, keeps the best
//! `shard_size` by the request's order (`BucketSelectionStrategy`) and
//! answers a keyword `terms`, as `MapStringTermsAggregator` builds
//! `StringTerms`.

use std::cmp::Ordering;

use lucene_aggs::bucket_aggs::TermsOrder;

use crate::aggs::bucket::keyword_terms::KeywordTermsResult;
use crate::aggs::bucket::script_keys::ScriptKeys;
use crate::aggs::bucket::terms::TermsResult;
use crate::aggs::metric::MetricAgg;
use crate::aggs::partial::{Format, Partial, Value};
use crate::failure::Failure;
use crate::search::ShardError;

/// Turns every such `terms` among `parts`, the shard's answers to `aggs`,
/// into its keyword answer, at any depth. Nothing is walked unless the
/// request has one.
pub fn convert(aggs: &[MetricAgg], parts: &mut [Partial]) -> Result<(), ShardError> {
    if !any(aggs) {
        return Ok(());
    }
    for (agg, part) in aggs.iter().zip(parts.iter_mut()) {
        if agg.script_keys.is_some() {
            part.format = Format::Raw;
        }
        value(agg, &mut part.value)?;
    }
    Ok(())
}

fn any(aggs: &[MetricAgg]) -> bool {
    aggs.iter().any(|a| a.script_keys.is_some() || any(&a.subs))
}

/// A bucket value's sub-aggregation names, its buckets' values and the values a
/// reduce fills in.
type Slots<'a> = (
    &'a mut [(String, Format)],
    &'a mut [Vec<Value>],
    &'a mut [Value],
);

/// Converts `value`, `agg`'s answer, and then the answers of its buckets'
/// sub-aggregations.
fn value(agg: &MetricAgg, value: &mut Value) -> Result<(), ShardError> {
    if let (Some(keys), Value::Terms(_)) = (agg.script_keys.as_deref(), &*value) {
        let Value::Terms(result) = std::mem::replace(value, Value::ValueCount(0)) else {
            return Ok(());
        };
        let made = keyword(keys, *result)?;
        // ALLOC: one box a converted `terms`, bounded by the request's.
        *value = Value::KeywordTerms(Box::new(made));
    }
    if !any(&agg.subs) {
        return Ok(());
    }
    let (meta, lists, empty): Slots<'_> = match value {
        Value::Terms(r) => (&mut r.subs.meta, &mut r.subs.lists, &mut r.subs.empty),
        Value::Composite(r) => (&mut r.subs.meta, &mut r.subs.lists, &mut r.subs.empty),
        Value::Histogram(r) => (&mut r.subs.meta, &mut r.subs.lists, &mut r.subs.empty),
        Value::DateHistogram(r) => (&mut r.subs.meta, &mut r.subs.lists, &mut r.subs.empty),
        Value::GeoGrid(r) => (&mut r.subs.meta, &mut r.subs.lists, &mut r.subs.empty),
        Value::KeywordTerms(r) => (&mut r.sub_meta, &mut r.subs, &mut []),
        Value::Range(r) => (&mut r.sub_meta, &mut r.subs, &mut []),
        Value::Filters(r) => (&mut r.sub_meta, &mut r.subs, &mut []),
        _ => return Ok(()),
    };
    for (at, (name, format)) in meta.iter_mut().enumerate() {
        let Some(sub) = agg.subs.iter().find(|s| s.name == *name) else {
            continue;
        };
        if sub.script_keys.is_some() {
            *format = Format::Raw;
        }
        for list in lists.iter_mut() {
            if let Some(v) = list.get_mut(at) {
                self::value(sub, v)?;
            }
        }
        // The value a reduce gives a bucket a shard did not send.
        if let Some(v) = empty.get_mut(at) {
            self::value(sub, v)?;
        }
    }
    Ok(())
}

/// The keyword answer of `result`, whose keys are ids in `keys`.
fn keyword(keys: &ScriptKeys, result: TermsResult) -> Result<KeywordTermsResult, ShardError> {
    let spec = result.spec;
    let mut other = result.other_doc_count;
    // ALLOC: one entry a bucket the engine kept, at most the bucket limit.
    let mut buckets: Vec<(String, u64, Vec<Value>)> = Vec::with_capacity(result.buckets.len());
    let mut lists = result.subs.lists.into_iter();
    for (id, count) in result.buckets {
        let key = keys.key(id).ok_or_else(|| ShardError {
            status: 500,
            failure: Failure::plain("illegal_state_exception", "a [terms] script key was lost"),
        })?;
        buckets.push((key, count, lists.next().unwrap_or_default()));
    }
    buckets.sort_by(|a, b| a.0.cmp(&b.0));
    if spec.sub_order.is_none() {
        let by = spec.order;
        // ALLOC: one index a bucket, as above.
        let mut rank: Vec<usize> = (0..buckets.len()).collect();
        rank.sort_by(|&a, &b| better(by, &buckets[a], &buckets[b]));
        let keep = spec.shard_size.min(rank.len());
        // ALLOC: one flag a bucket, as above.
        let mut kept = vec![false; buckets.len()];
        for &at in rank.iter().take(keep) {
            kept[at] = true;
        }
        let mut flags = kept.into_iter();
        buckets.retain(|b| {
            let keep = flags.next().unwrap_or(false);
            if !keep {
                other = other.saturating_add(b.1);
            }
            keep
        });
        if by == TermsOrder::KeyDesc {
            buckets.reverse();
        }
    }
    let mut made = KeywordTermsResult {
        spec,
        other_doc_count: other,
        doc_count_error: 0,
        // ALLOC: empty; a shard's bucket errors are 0.
        bucket_errors: Vec::new(),
        sub_meta: result.subs.meta,
        // ALLOC: the buckets, as above.
        buckets: Vec::with_capacity(buckets.len()),
        // ALLOC: as above.
        subs: Vec::with_capacity(buckets.len()),
    };
    let with_subs = !made.sub_meta.is_empty();
    for (key, count, subs) in buckets {
        made.buckets.push((key, count));
        if with_subs {
            made.subs.push(subs);
        }
    }
    made.order_by_sub();
    made.apply_shard_min();
    Ok(made)
}

/// `partiallyBuiltBucketComparator` over keys: `Less` when `a` is the better.
fn better(
    by: TermsOrder,
    a: &(String, u64, Vec<Value>),
    b: &(String, u64, Vec<Value>),
) -> Ordering {
    match by {
        TermsOrder::CountDesc => b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)),
        TermsOrder::CountAsc => a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)),
        TermsOrder::KeyAsc => a.0.cmp(&b.0),
        TermsOrder::KeyDesc => b.0.cmp(&a.0),
    }
}

#[cfg(test)]
#[path = "script_keys_convert_tests.rs"]
mod tests;
