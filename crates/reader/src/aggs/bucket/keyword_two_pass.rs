//! A keyword `terms` at the top of a request with bucket sub-aggregations
//! (`histogram`, `date_histogram`, `range`, `filters`, a numeric `terms` and
//! the like), served in two passes over the shard as OpenSearch's
//! `breadth_first` collect mode defers them (`BestBucketsDeferringCollector`
//! at 3.10.0): the first pass counts the terms with their other
//! sub-aggregations and keeps the shard's best `shard_size`, and the second
//! reruns the `terms` restricted to the kept terms with every
//! sub-aggregation. The engine then holds, and its bucket limit counts, the
//! kept terms times their sub-aggregation's buckets, as `search.max_buckets`
//! counts buckets once they are pruned. A field with no more terms than
//! `shard_size` keeps every term, so one pass serves it with the same answer.
//! The second pass reads the blocks the first just read: no request is added.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use lucene_aggs::agg_reduce::reduce;
use lucene_aggs::bucket_aggs::{AggNode, AggResult, Globals, aggregate_tree};
use lucene_search::BooleanQuery;
use lucene_search::field_norms::FieldNorms;
use lucene_search::global_ords::GlobalOrds;
use lucene_search::multi_segment::OpenSegment;
use lucene_search::segment_match::MinScore;
use oss_blob::BlobStore;

use crate::OpenShard;
use crate::aggs::bucket::engine_slices;
use crate::aggs::bucket::filters_collect::{self, Queries};
use crate::aggs::bucket::{BUCKET_LIMIT, keyword_collect, keyword_subs, sub_order, terms_collect};
use crate::aggs::metric::{Metric, MetricAgg};
use crate::aggs::partial::Value;
use crate::failure::Failure;
use crate::search::ShardError;

/// How a top-level keyword `terms` runs.
#[derive(Debug)]
pub enum Plan {
    /// As every keyword `terms`: no bucket sub-aggregation is served.
    Plain,
    /// One pass with every sub-aggregation: the shard keeps every term.
    OnePass,
    /// The first pass runs this copy, without the bucket sub-aggregations;
    /// the second runs the whole aggregation over the kept terms.
    TwoPass(Box<MetricAgg>),
}

/// What the passes run over: the query's live matches in `segments`.
pub struct Run<'a, 's, S: BlobStore + 'static> {
    /// The shard searched.
    pub shard: &'a OpenShard<S>,
    /// Its open segments, in order.
    pub segments: &'a [OpenSegment<'s>],
    /// The request's query.
    pub query: &'a BooleanQuery,
    /// Each segment's norms, for a `top_hits` that scores.
    pub norms: &'a [Option<&'a HashMap<String, FieldNorms<'a>>>],
}

impl<S: BlobStore + 'static> Run<'_, '_, S> {
    /// One pass of the engine over `nodes`: one result a node, in order.
    pub fn engine(
        &self,
        nodes: &[AggNode],
        ords: &HashMap<String, Arc<GlobalOrds>>,
    ) -> Result<Vec<AggResult>, ShardError> {
        if nodes.is_empty() {
            // ALLOC: empty.
            return Ok(Vec::new());
        }
        // ALLOC: one index a segment: one slice, the whole shard in order, or
        // a few runs of consecutive segments (`engine_slices`).
        let slices = engine_slices::plan(self.segments, self.query, nodes);
        // A `top_hits` under a bucket scores the query, behind no `min_score`.
        let scoring = MinScore {
            min: f32::NEG_INFINITY,
            norms: self.norms,
        };
        let globals = Globals::new(ords)
            .with_bucket_limit(BUCKET_LIMIT)
            .with_key_limit(BUCKET_LIMIT);
        let parts = aggregate_tree(
            self.segments,
            self.shard.reader.segment_readers(),
            self.query,
            nodes,
            &globals,
            &slices,
            nodes.iter().any(AggNode::needs_scores).then_some(&scoring),
        )
        .and_then(|parts| {
            if parts.len() > 1 {
                crate::search_slices::count_split();
            }
            reduce(nodes, parts, BUCKET_LIMIT)
        })
        .map_err(|e| match e {
            lucene_search::Error::TooManyBuckets(made, limit) => {
                terms_collect::too_many_buckets(made, limit)
            }
            // `AggregationExecutionException`, a `weighted_avg`'s document
            // with several weights.
            lucene_search::Error::AggregationExecution(reason) => ShardError {
                status: 500,
                failure: Failure::opensearch("aggregation_execution_exception", reason),
            },
            // ALLOC: error path; one message.
            e => engine_error(&e.to_string()),
        })?;
        Ok(parts)
    }
}

fn engine_error(reason: &str) -> ShardError {
    ShardError {
        status: 500,
        // ALLOC: error path; one message.
        failure: Failure::opensearch("exception", reason.to_owned()),
    }
}

/// How the keyword `terms` `agg` at the top of a request runs on `shard`,
/// building its field's ordinals into `ords`. Bucket sub-aggregations of a
/// `terms` ordered through one of them stay refused.
pub fn plan<S: BlobStore + 'static>(
    agg: &MetricAgg,
    shard: &OpenShard<S>,
    ords: &mut HashMap<String, Arc<GlobalOrds>>,
) -> Result<Plan, ShardError> {
    let Some(spec) = agg.terms.as_deref() else {
        return Ok(Plan::Plain);
    };
    if agg.metric != Metric::Terms || !agg.subs.iter().any(|s| keyword_subs::deferred(s, shard)) {
        return Ok(Plan::Plain);
    }
    let ordered_by = spec
        .sub_order
        .as_ref()
        .and_then(|o| sub_order::parse_path(&o.path).ok())
        .and_then(|path| path.into_iter().next())
        .map(|first| first.name);
    let through_deferred = agg
        .subs
        .iter()
        .any(|s| Some(&s.name) == ordered_by.as_ref() && keyword_subs::deferred(s, shard));
    if through_deferred {
        return Ok(Plan::Plain);
    }
    if !ords.contains_key(&agg.field) {
        let built = shard
            .reader
            .global_ords(&agg.field)
            // ALLOC: error path; one message.
            .map_err(|e| engine_error(&e.to_string()))?;
        // ALLOC: one field name a keyword field, bounded by the request's.
        ords.insert(agg.field.clone(), built);
    }
    let terms = ords.get(&agg.field).map_or(0, |g| g.value_count());
    // A `missing` term no segment holds is one more.
    let terms = terms.saturating_add(usize::from(spec.keyword.missing.is_some()));
    if terms <= spec.shard_size {
        return Ok(Plan::OnePass);
    }
    let mut first = agg.clone();
    first.subs.retain(|s| !keyword_subs::deferred(s, shard));
    // ALLOC: one copy of the aggregation, bounded by the request's.
    Ok(Plan::TwoPass(Box::new(first)))
}

/// The engine's node for `agg`'s first (or only) pass under `plan`, with
/// `filters` the queries planned for `agg`'s tree and `queries` a cursor
/// over them.
pub fn node<S: BlobStore + 'static>(
    agg: &MetricAgg,
    plan: &Plan,
    shard: &OpenShard<S>,
    ords: &mut HashMap<String, Arc<GlobalOrds>>,
    filters: Option<&Vec<BooleanQuery>>,
    queries: &mut Queries<'_>,
) -> Result<AggNode, ShardError> {
    match plan {
        Plan::Plain => keyword_subs::node(agg, shard, ords, queries),
        Plan::OnePass => keyword_subs::terms_node(agg, shard, ords, queries, None, false),
        Plan::TwoPass(first) => {
            let kept = first_queries(agg, shard, filters);
            keyword_subs::node(first, shard, ords, &mut Queries::new(Some(&kept)))
        }
    }
}

/// The queries of the sub-aggregations of `agg` the first pass keeps, from
/// `filters`, those of its whole tree in order.
fn first_queries<S: BlobStore + 'static>(
    agg: &MetricAgg,
    shard: &OpenShard<S>,
    filters: Option<&Vec<BooleanQuery>>,
) -> Vec<BooleanQuery> {
    let mut rest = filters.map_or(&[][..], Vec::as_slice);
    // ALLOC: one query a filter, bounded by the body's recording.
    let mut kept = Vec::new();
    for sub in &agg.subs {
        let n = filters_collect::tree_queries(sub).min(rest.len());
        let (taken, after) = rest.split_at(n);
        rest = after;
        if !keyword_subs::deferred(sub, shard) {
            kept.extend_from_slice(taken);
        }
    }
    kept
}

/// The shard-level result of `agg` under `plan` from its first pass's
/// `result`: for two passes, the second runs over `run` with every
/// sub-aggregation, restricted to the terms the first kept, and its buckets
/// carry the first pass's counts of the terms not kept.
pub fn value<S: BlobStore + 'static>(
    agg: &MetricAgg,
    plan: &Plan,
    run: &Run<'_, '_, S>,
    ords: &mut HashMap<String, Arc<GlobalOrds>>,
    filters: Option<&Vec<BooleanQuery>>,
    result: Option<AggResult>,
) -> Result<Value, ShardError> {
    let shard = run.shard;
    let first = match plan {
        Plan::Plain => return keyword_subs::value(agg, shard, result),
        Plan::OnePass => return keyword_subs::served_value(agg, shard, result),
        Plan::TwoPass(first) => match keyword_subs::value(first, shard, result)? {
            Value::KeywordTerms(r) => r,
            _ => return Err(engine_error("an aggregation result of another kind")),
        },
    };
    let second = if first.buckets.is_empty() {
        None
    } else {
        // ALLOC: one term a kept bucket, at most the shard size.
        let kept: HashSet<&[u8]> = first.buckets.iter().map(|b| b.0.as_bytes()).collect();
        let accepted = match ords.get(&agg.field) {
            Some(g) => keyword_collect::accepted_where(shard, &agg.field, g, &first.spec, |t| {
                kept.contains(t)
            })?,
            None => return Err(engine_error("a keyword field with no ordinals")),
        };
        let node = keyword_subs::terms_node(
            agg,
            shard,
            ords,
            &mut Queries::new(filters),
            Some(accepted),
            false,
        )?;
        run.engine(std::slice::from_ref(&node), ords)?
            .into_iter()
            .next()
    };
    let mut served = keyword_subs::served_value(agg, shard, second)?;
    if let Value::KeywordTerms(r) = &mut served {
        r.other_doc_count = first.other_doc_count;
        r.doc_count_error = first.doc_count_error;
    }
    Ok(served)
}

#[cfg(test)]
#[path = "keyword_two_pass_tests.rs"]
mod tests;
