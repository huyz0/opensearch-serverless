//! The sub-aggregations of a keyword `terms` on one shard: their engine
//! nodes under the `terms` node, their per-bucket values from the engine's
//! result, and the memory they hold. A sub-aggregation is a single-value or
//! stats metric, or a keyword `terms` with sub-aggregations of its own.

use std::collections::HashMap;

use lucene_aggs::bucket_aggs::{AggNode, AggResult};
use lucene_aggs::metric_aggs::MetricState;
use lucene_search::global_ords::GlobalOrds;
use oss_blob::BlobStore;

use crate::OpenShard;
use crate::aggs::bucket::filters_collect::{self, Queries};
use crate::aggs::bucket::keyword_collect::{self, Parent};
use crate::aggs::bucket::keyword_terms::KeywordTermsResult;
use crate::aggs::bucket::query_ranges::QueryRanges;
use crate::aggs::bucket::sub_order;
use crate::aggs::bucket::sub_values::SubValues;
use crate::aggs::bucket::terms::TermsSpec;
use crate::aggs::bucket::{nested_subs, with_subs};
use crate::aggs::metric::collect::{Resolved, node as metric_node, resolve, value_of};
use crate::aggs::metric::{
    DEFAULT_PRECISION, Metric, MetricAgg, keyword_cardinality, top_hits_sub,
};
use crate::aggs::partial::{Format, Value};
use crate::failure::Failure;
use crate::search::ShardError;

/// `agg`'s `terms` options (every `terms` has them).
fn spec_of(agg: &MetricAgg) -> TermsSpec {
    agg.terms.as_deref().cloned().unwrap_or_default()
}

/// Resolves each sub-aggregation of `agg` as a top-level one is resolved, so
/// an unreadable field fails the shard. Under a keyword `terms`
/// (`keyword_parent`) a numeric `terms` and a bucket aggregation are refused.
fn resolved<S: BlobStore + 'static>(
    agg: &MetricAgg,
    shard: &OpenShard<S>,
    keyword_parent: bool,
) -> Result<Vec<Resolved>, ShardError> {
    // ALLOC: one entry a sub-aggregation, bounded by the request's.
    let mut out = Vec::with_capacity(agg.subs.len());
    for sub in &agg.subs {
        check_order(sub)?;
        let r = resolve(sub, shard)?;
        if keyword_parent && deferred_kind(sub, &r) {
            return Err(ShardError {
                status: 400,
                failure: Failure::plain(
                    "illegal_argument_exception",
                    // ALLOC: error path; one message.
                    format!(
                        "a [{}] sub-aggregation of a keyword [terms] is not supported by this \
                         node yet",
                        sub.metric.name()
                    ),
                ),
            });
        }
        out.push(r);
    }
    Ok(out)
}

/// Whether `sub`, resolved as `r`, is a bucket aggregation a keyword `terms`
/// serves only at the top of a request, in two passes
/// ([`keyword_two_pass`](super::keyword_two_pass)): a numeric `terms`, or a
/// bucket aggregation other than a `nested` or `reverse_nested`.
fn deferred_kind(sub: &MetricAgg, r: &Resolved) -> bool {
    let numeric_terms = sub.metric == Metric::Terms && matches!(r, Resolved::Numeric(_));
    numeric_terms || (nested_subs::is_nested(sub) && !is_join(sub))
}

/// Whether `sub`, resolved on `shard`, is a numeric `terms` or a bucket
/// aggregation other than a `nested` or `reverse_nested`; a sub-aggregation that
/// does not resolve is not.
pub fn deferred<S: BlobStore + 'static>(sub: &MetricAgg, shard: &OpenShard<S>) -> bool {
    resolve(sub, shard).is_ok_and(|r| deferred_kind(sub, &r))
}

/// Whether `agg` is a `nested` or `reverse_nested`, one bucket an owner.
fn is_join(agg: &MetricAgg) -> bool {
    matches!(agg.metric, Metric::Nested | Metric::ReverseNested)
}

fn engine_error(reason: &str) -> ShardError {
    ShardError {
        status: 500,
        // ALLOC: error path; one message.
        failure: Failure::opensearch("exception", reason.to_owned()),
    }
}

/// The engine's node for the keyword `terms` `agg` with its
/// sub-aggregations beneath, building the ordinals of every keyword field it
/// reads into `ords`. An unmapped field's sub-aggregation has no node, and
/// its buckets read the empty result.
pub fn node<S: BlobStore + 'static>(
    agg: &MetricAgg,
    shard: &OpenShard<S>,
    ords: &mut HashMap<String, std::sync::Arc<GlobalOrds>>,
    queries: &mut Queries<'_>,
) -> Result<AggNode, ShardError> {
    if agg.metric == Metric::Cardinality {
        return keyword_cardinality::node(agg, shard, ords);
    }
    if agg.metric == Metric::SignificantTerms {
        return super::significant_collect::node(agg, shard, ords);
    }
    if agg.metric == Metric::RareTerms {
        return super::rare_collect::node(agg, shard, ords);
    }
    terms_node(agg, shard, ords, queries, None, true)
}

/// The engine's node for the keyword `terms` `agg`, counting the terms
/// `restrict` accepts in place of its `include` and `exclude`'s when given;
/// `refuse` refuses its bucket sub-aggregations.
pub fn terms_node<S: BlobStore + 'static>(
    agg: &MetricAgg,
    shard: &OpenShard<S>,
    ords: &mut HashMap<String, std::sync::Arc<GlobalOrds>>,
    queries: &mut Queries<'_>,
    restrict: Option<lucene_aggs::bucket_aggs::AcceptedOrds>,
    refuse: bool,
) -> Result<AggNode, ShardError> {
    if !ords.contains_key(&agg.field) {
        let built = shard
            .reader
            .global_ords(&agg.field)
            // ALLOC: error path; one message.
            .map_err(|e| engine_error(&e.to_string()))?;
        // ALLOC: one field name a keyword field, bounded by the request's.
        ords.insert(agg.field.clone(), built);
    }
    let spec = spec_of(agg);
    let accepted = match (restrict, ords.get(&agg.field)) {
        (Some(r), _) => Some(r),
        (None, Some(g)) => keyword_collect::accepted_ords(shard, &agg.field, g, &spec)?,
        (None, None) => None,
    };
    let mut engine = keyword_collect::node(&agg.field, &spec, accepted);
    if let AggNode::Terms { subs, .. } = &mut engine {
        *subs = sub_nodes(agg, shard, ords, queries, refuse)?;
    }
    Ok(engine)
}

/// The engine's node for each sub-aggregation of `agg`, in request order;
/// an unmapped field's has none. `keyword_parent` is whether `agg` is a
/// keyword `terms`.
pub fn sub_nodes<S: BlobStore + 'static>(
    agg: &MetricAgg,
    shard: &OpenShard<S>,
    ords: &mut HashMap<String, std::sync::Arc<GlobalOrds>>,
    queries: &mut Queries<'_>,
    keyword_parent: bool,
) -> Result<Vec<AggNode>, ShardError> {
    // ALLOC: one node a sub-aggregation, bounded by the request's.
    let mut subs = Vec::with_capacity(agg.subs.len());
    for (sub, r) in agg.subs.iter().zip(resolved(agg, shard, keyword_parent)?) {
        match r {
            Resolved::Numeric(_) => {
                let mut made = if sub.metric == Metric::WeightedAvg {
                    crate::aggs::metric::weighted::node(sub, shard)
                } else {
                    metric_node(
                        sub,
                        DEFAULT_PRECISION,
                        crate::aggs::metric::collect::value_kind(sub, shard),
                    )
                };
                crate::aggs::metric::script_values::fill(&mut made, sub, &shard.meta.mapping)?;
                // A bucket aggregation carries its own sub-aggregations.
                with_subs::attach(&mut made, sub, shard, ords, queries)?;
                subs.push(made);
            }
            Resolved::Keyword => subs.push(node(sub, shard, ords, queries)?),
            Resolved::Queries => {
                let mut made = filters_collect::node(sub, queries.take_own(sub));
                with_subs::attach(&mut made, sub, shard, ords, queries)?;
                subs.push(made);
            }
            Resolved::Hits => subs.push(top_hits_sub::sub_node(sub, shard)?),
            // The parser refuses a `composite` under another aggregation.
            Resolved::Unmapped | Resolved::Composite(_) => queries.skip_tree(sub),
            Resolved::Geo => subs.push(AggNode::GeoPoints {
                // ALLOC: one field name a sub-aggregation, bounded by the request's.
                field: sub.field.clone(),
            }),
            // Under a top-level single-bucket aggregation only (the parser's rule).
            Resolved::Grid => subs.push(crate::aggs::bucket::geo_grid_collect::sub_node(
                sub, shard, ords, queries,
            )?),
        }
    }
    Ok(subs)
}

/// The most bytes the keyword `terms` `agg` holds on `shard` counting under
/// `parent`, with every sub-aggregation: its own
/// ([`keyword_collect::reserved_bytes`]), and a nested `terms`' under this
/// one's cells and kept buckets.
pub fn reserved<S: BlobStore + 'static>(
    shard: &OpenShard<S>,
    agg: &MetricAgg,
    parent: Parent,
    ranges: QueryRanges<'_>,
) -> usize {
    let spec = spec_of(agg);
    let later = agg.subs.iter().filter(|s| deferred(s, shard));
    let nested = agg
        .subs
        .iter()
        .filter(|s| s.metric == Metric::Terms && !deferred(s, shard));
    let joins = agg.subs.iter().filter(|s| is_join(s));
    let scalars = agg
        .subs
        .len()
        .saturating_sub(nested.clone().count())
        .saturating_sub(joins.clone().count())
        .saturating_sub(later.clone().count());
    let own = keyword_collect::reserved_bytes(shard, &agg.field, &spec, scalars, parent);
    let (terms, _, _) = keyword_collect::dictionary(shard, &agg.field);
    // A sketch for every (owner, term) cell the engine sees.
    let own = own.saturating_add(parent.cells(terms).saturating_mul(
        crate::aggs::metric::sketch_subs::subs_bucket_bytes(shard, &agg.subs),
    ));
    let under = Parent {
        cells: parent.cells(terms),
        kept: parent
            .kept
            .saturating_mul(keyword_collect::keeps(&spec, terms))
            .min(crate::aggs::bucket::BUCKET_LIMIT),
    };
    let total = nested.fold(own, |total, sub| {
        total.saturating_add(reserved(shard, sub, under, ranges))
    });
    // A document can be in every bucket a multi-valued field gives it.
    let total = joins.fold(total, |total, sub| {
        total.saturating_add(nested_subs::reserved(
            shard, sub, under.kept, under.kept, ranges,
        ))
    });
    // Served at the top only: a second pass holds the terms again, and the
    // bucket sub-aggregations under the `shard_size` terms it keeps.
    if later.clone().next().is_none() || parent.cells > 1 || parent.kept > 1 {
        return total;
    }
    // A `missing` term no segment holds is one more, as the plan counts it.
    let with_missing = terms.saturating_add(usize::from(spec.keyword.missing.is_some()));
    let kept = spec.shard_size.min(with_missing).max(1);
    later.fold(total.saturating_add(own), |total, sub| {
        total.saturating_add(nested_subs::reserved(shard, sub, kept, kept, ranges))
    })
}

/// Each sub-aggregation of `agg` over its `total` owning buckets, from the
/// engine's `subs` (one result a sub-aggregation with an engine node):
/// their names and formats, and one list of values an owning bucket.
pub fn sub_values<S: BlobStore + 'static>(
    agg: &MetricAgg,
    shard: &OpenShard<S>,
    subs: Vec<AggResult>,
    total: usize,
    keyword_parent: bool,
) -> Result<SubValues, ShardError> {
    let mut engine = subs.into_iter();
    // ALLOC: one list a kept bucket, bounded by the buckets.
    let mut values: Vec<Vec<Value>> = vec![Vec::new(); total];
    // ALLOC: one entry a sub-aggregation, bounded by the request's.
    let mut meta = Vec::with_capacity(agg.subs.len());
    for (sub, r) in agg.subs.iter().zip(resolved(agg, shard, keyword_parent)?) {
        let numeric_terms = sub.metric == Metric::Terms && matches!(r, Resolved::Numeric(_));
        let (format, result) = match r {
            Resolved::Numeric(format) => (format, engine.next()),
            Resolved::Keyword => (Format::Raw, engine.next()),
            Resolved::Queries | Resolved::Hits => (Format::Raw, engine.next()),
            Resolved::Unmapped | Resolved::Composite(_) => (Format::Raw, None),
            Resolved::Geo | Resolved::Grid => (Format::Raw, engine.next()),
        };
        let made = if numeric_terms {
            nested_subs::numeric_terms(sub, shard, result, total)?
        } else {
            build(sub, shard, result, total, true)?
        };
        for (list, value) in values.iter_mut().zip(made) {
            list.push(value);
        }
        // ALLOC: one name a sub-aggregation, bounded by the request's.
        meta.push((sub.name.clone(), format));
    }
    Ok((meta, values))
}

/// One value an owning bucket for `agg` from the engine's `result`, which
/// holds `owners` owning buckets: the keyword `terms` of each, or the
/// metric of each. An unmapped field has the empty value in each.
fn build<S: BlobStore + 'static>(
    agg: &MetricAgg,
    shard: &OpenShard<S>,
    result: Option<AggResult>,
    owners: usize,
    refuse: bool,
) -> Result<Vec<Value>, ShardError> {
    if nested_subs::is_nested(agg) {
        return nested_subs::build(agg, shard, result, owners);
    }
    if agg.top_hits.is_some() {
        return top_hits_sub::sub_values(agg, shard, result, owners);
    }
    if crate::aggs::bucket::geo_grid_collect::kind_of(agg.metric).is_some() {
        return crate::aggs::bucket::geo_grid_collect::owned(agg, shard, result, owners);
    }
    if matches!(agg.metric, Metric::GeoCentroid | Metric::GeoBounds) {
        let states = match result {
            Some(AggResult::Geo(states)) => states,
            // ALLOC: empty.
            None => Vec::new(),
            Some(_) => return Err(engine_error("a sub-aggregation result of another kind")),
        };
        let empty = lucene_aggs::geo_aggs::GeoState::default();
        // ALLOC: one value an owning bucket, bounded by the kept buckets.
        return Ok((0..owners)
            .map(|at| {
                let state = states.get(at).unwrap_or(&empty);
                if agg.metric == Metric::GeoBounds {
                    crate::aggs::metric::geo::bounds_of(state, agg.wrap_longitude)
                } else {
                    crate::aggs::metric::geo::centroid_of(state)
                }
            })
            // ALLOC: one value an owning bucket, bounded by the kept buckets.
            .collect());
    }
    if crate::aggs::metric::sketch_subs::is_sketch(agg.metric) {
        return crate::aggs::metric::sketch_subs::values(agg, result, owners);
    }
    if agg.metric == Metric::SignificantTerms {
        return super::significant_collect::owned(agg, shard, result, owners);
    }
    if agg.metric == Metric::WeightedAvg {
        let sums = match result {
            Some(AggResult::Weighted(sums)) => sums,
            // ALLOC: empty.
            None => Vec::new(),
            Some(_) => return Err(engine_error("a sub-aggregation result of another kind")),
        };
        // ALLOC: one value an owning bucket, bounded by the kept buckets.
        return Ok((0..owners)
            .map(|at| crate::aggs::metric::weighted::value_of(sums.get(at)))
            .collect());
    }
    if agg.metric != Metric::Terms {
        let states = match result {
            Some(AggResult::Metric(states)) => states,
            // ALLOC: empty.
            None => Vec::new(),
            Some(_) => return Err(engine_error("a sub-aggregation result of another kind")),
        };
        let empty = MetricState::default();
        // ALLOC: one value an owning bucket, bounded by the kept buckets.
        return Ok((0..owners)
            .map(|at| value_of(agg, states.get(at).unwrap_or(&empty)))
            .collect());
    }
    let spec = spec_of(agg);
    let (mut buckets, subs) = match result {
        Some(AggResult::Terms { buckets, subs }) => (buckets, subs),
        // ALLOC: empty.
        None => (Vec::new(), Vec::new()),
        Some(_) => return Err(engine_error("an aggregation result of another kind")),
    };
    buckets.resize_with(owners, Default::default);
    // ALLOC: one result an owning bucket, bounded by the kept buckets.
    let mut results: Vec<KeywordTermsResult> = buckets
        .into_iter()
        .map(|(other, kept)| keyword_collect::from_engine(&spec, other, kept))
        // ALLOC: as above.
        .collect();
    let total: usize = results.iter().map(|r| r.buckets.len()).sum();
    let (meta, values) = sub_values(agg, shard, subs, total, refuse)?;
    for r in &mut results {
        // ALLOC: one entry a sub-aggregation, bounded by the request's.
        r.sub_meta.clone_from(&meta);
    }
    let mut lists = values.into_iter();
    for r in &mut results {
        // ALLOC: one list a kept bucket, as above.
        r.subs = lists.by_ref().take(r.buckets.len()).collect();
        // The minimum applies before the cut, as `BucketSelectionStrategy`.
        r.apply_shard_min();
        r.order_by_sub();
    }
    // ALLOC: one box an owning bucket, bounded as above.
    Ok(results
        .into_iter()
        .map(|r| Value::KeywordTerms(Box::new(r)))
        // ALLOC: one box an owning bucket, as above.
        .collect())
}

/// Checks the order of the `terms`, `histogram` or `date_histogram` `agg` by a
/// sub-aggregation, if it has one, as the shard does when it builds the aggregator, whatever its
/// field: an `AggregationExecutionException`.
pub fn check_order(agg: &MetricAgg) -> Result<(), ShardError> {
    let order = agg
        .terms
        .as_deref()
        .and_then(|t| t.sub_order.as_ref())
        .or_else(|| agg.histogram.as_deref().and_then(|h| h.sub_order.as_ref()))
        .or_else(|| {
            agg.date_histogram
                .as_deref()
                .and_then(|h| h.sub_order.as_ref())
        });
    let Some(order) = order else {
        return Ok(());
    };
    sub_order::validate(order, &agg.subs).map_err(|refusal| {
        let failure = Failure::opensearch("aggregation_execution_exception", refusal.message);
        ShardError {
            status: 500,
            failure: match refusal.cause {
                Some(reason) => {
                    failure.caused_by(Failure::plain("illegal_argument_exception", reason))
                }
                None => failure,
            },
        }
    })
}

/// What each sub-aggregation of `agg` holds for a bucket with no document.
pub fn empty_values<S: BlobStore + 'static>(
    agg: &MetricAgg,
    shard: &OpenShard<S>,
) -> Result<Vec<Value>, ShardError> {
    // ALLOC: one value a sub-aggregation, bounded by the request's.
    let mut out = Vec::with_capacity(agg.subs.len());
    for sub in &agg.subs {
        let made = if sub.metric == Metric::Terms
            && matches!(resolve(sub, shard)?, Resolved::Numeric(_))
        {
            nested_subs::numeric_terms(sub, shard, None, 1)?
        } else {
            build(sub, shard, None, 1, true)?
        };
        out.push(made.into_iter().next().unwrap_or(Value::ValueCount(0)));
    }
    Ok(out)
}

/// The shard-level result of the keyword `terms` `agg` from the engine's
/// `result`, with every kept bucket's sub-aggregation values.
pub fn value<S: BlobStore + 'static>(
    agg: &MetricAgg,
    shard: &OpenShard<S>,
    result: Option<AggResult>,
) -> Result<Value, ShardError> {
    if agg.metric == Metric::Cardinality {
        return crate::aggs::metric::collect::value_from(agg, result);
    }
    if agg.metric == Metric::SignificantTerms {
        return super::significant_collect::value(agg, shard, result);
    }
    if agg.metric == Metric::RareTerms {
        return super::rare_collect::value(agg, shard, result);
    }
    if agg.subs.is_empty() {
        return keyword_collect::value(&spec_of(agg), result);
    }
    one_value(agg, shard, result, true)
}

/// [`value`] of a keyword `terms` whose bucket sub-aggregations are served
/// ([`terms_node`] with `refuse` false).
pub fn served_value<S: BlobStore + 'static>(
    agg: &MetricAgg,
    shard: &OpenShard<S>,
    result: Option<AggResult>,
) -> Result<Value, ShardError> {
    one_value(agg, shard, result, false)
}

fn one_value<S: BlobStore + 'static>(
    agg: &MetricAgg,
    shard: &OpenShard<S>,
    result: Option<AggResult>,
    refuse: bool,
) -> Result<Value, ShardError> {
    build(agg, shard, result, 1, refuse)?
        .into_iter()
        .next()
        .ok_or_else(|| engine_error("an aggregation result of another kind"))
}
