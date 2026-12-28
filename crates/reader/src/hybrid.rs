//! A `hybrid` query on one shard: each sub-query asked for its best hits,
//! and the union of those hits handed to the merge with each sub-query's
//! score, which [`crate::fusion`] fuses where the shards' answers meet.
//!
//! Ported from `HybridCollectorManager` and `HybridTopScoreDocCollector`
//! (neural-search 3.10.0): a shard keeps `pagination_depth` hits for each
//! sub-query (the search's `size` when unset), a document a sub-query did
//! not keep scores zero in it, and the total counts every document any
//! sub-query matches.

use std::collections::HashMap;

use lucene_analysis::Analyzer;

use crate::IndexInfo as _;
use crate::SearchShard;
use crate::ShardKind;
use crate::dsl::queries::More;
use crate::dsl::queries::hybrid::Hybrid;
use crate::dsl::queries::knn::Knn;
use crate::dsl::{BoolQuery, Query, SearchSource};
use crate::failure::Failure;
use crate::lucene_query::shard_failure;
use crate::search::{Hit, Hits};
use crate::search_error::ShardError;

/// What a hybrid shard keeps for the merge: for each sub-query the hits it
/// kept as (hit number in [`Hits::hits`], raw score), best first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Parts {
    /// One list a sub-query.
    pub lists: Vec<Vec<(usize, f32)>>,
    /// With a `collapse`, each hit's group: its field's value, or `None` for
    /// a document without one. `None` without a `collapse`.
    pub keys: Option<Vec<Option<Vec<u8>>>>,
}

/// The `hybrid` query a search's own query is, if it is one.
#[must_use]
pub fn of(source: &SearchSource) -> Option<&Hybrid> {
    match source.query.as_ref()? {
        Query::More(more) => match more.as_ref() {
            More::Hybrid(h) => Some(h),
            _ => None,
        },
        _ => None,
    }
}

/// Whether the search sorts by something other than the fused score: the
/// plugin then orders the sub-queries' own hits by the sort and fuses nothing.
#[must_use]
pub fn field_sorted(source: &SearchSource) -> bool {
    use crate::dsl::SortKey;
    source
        .sort
        .iter()
        .any(|key| !matches!(key, SortKey::Score { .. }))
}

/// What a hybrid search takes beside its query, refused by name: the rest
/// of a search is not fused.
///
/// # Errors
///
/// A 501 naming the first option that is set.
pub fn refusal(source: &SearchSource) -> Result<(), ShardError> {
    let sorted = field_sorted(source);
    let named: [(&str, bool); 9] = [
        (
            "sort by score alone, ascending",
            !sorted
                && source
                    .sort
                    .iter()
                    .any(|k| matches!(k, crate::dsl::SortKey::Score { ascending: true })),
        ),
        (
            "min_score with a sort",
            sorted && source.min_score.is_some(),
        ),
        ("track_scores with a sort", sorted && source.track_scores),
        ("rescore", !source.rescore.is_empty()),
        ("collapse with a sort", sorted && source.collapse.is_some()),
        (
            "collapse with inner_hits",
            source
                .collapse
                .as_ref()
                .is_some_and(|c| !c.inner_hits.is_empty()),
        ),
        (
            "search_after without a sort by fields",
            !sorted && !source.search_after.is_empty(),
        ),
        ("ltr_log", !source.ltr_log.is_empty()),
        ("pit", source.pit.is_some()),
    ];
    if let Some((what, _)) = named.iter().find(|(_, set)| *set) {
        return Err(ShardError {
            status: 501,
            failure: Failure::plain(
                "not_implemented",
                // ALLOC: error path; one message.
                format!("[{what}] is not supported with a [hybrid] query by this node yet"),
            ),
        });
    }
    Ok(())
}

/// A `knn` sub-query takes the hybrid's `filter` into its own, so the graph
/// is walked for `k` documents that pass both, as the plugin does.
fn with_filter(knn: &Knn, filter: &Query) -> Query {
    let mut knn = knn.clone();
    knn.filter = Some(match knn.filter.take() {
        None => filter.clone(),
        // ALLOC: one entry a sub-query (at most five) or a hit of its pagination depth.
        Some(own) => Query::Bool(Box::new(BoolQuery {
            // ALLOC: one entry a sub-query (at most five) or a hit of its pagination depth.
            filter: vec![own, filter.clone()],
            adjust_pure_negative: true,
            boost: 1.0,
            ..BoolQuery::default()
        })),
    });
    // ALLOC: one entry a sub-query (at most five) or a hit of its pagination depth.
    Query::More(Box::new(More::Knn(Box::new(knn))))
}

/// The sub-query that takes the hybrid filter inside its own ANN filter.
pub(crate) fn direct_knn(query: &Query) -> Option<&Knn> {
    match query {
        Query::More(more) => match more.as_ref() {
            More::Knn(knn) => Some(knn),
            _ => None,
        },
        _ => None,
    }
}

/// Each sub-query with the hybrid's `filter` applied.
fn narrowed(h: &Hybrid) -> Vec<Query> {
    h.queries
        .iter()
        .map(|q| match &h.filter {
            None => q.clone(),
            Some(filter) => {
                if let Some(knn) = direct_knn(q) {
                    return with_filter(knn, filter);
                }
                let wrapped = BoolQuery {
                    // ALLOC: one entry a sub-query (at most five) or a hit of its pagination depth.
                    must: vec![q.clone()],
                    // ALLOC: one entry a sub-query (at most five) or a hit of its pagination depth.
                    filter: vec![filter.clone()],
                    adjust_pure_negative: true,
                    boost: 1.0,
                    ..BoolQuery::default()
                };
                // ALLOC: one entry a sub-query (at most five) or a hit of its pagination depth.
                Query::Bool(Box::new(wrapped))
            }
        })
        // ALLOC: one query a sub-query, at most five clones of the request's.
        .collect()
}

/// Runs a hybrid `source` on `shard`.
///
/// # Errors
///
/// A refused option, a `pagination_depth` past the result window, or what a
/// sub-query's own search fails with.
pub fn search<S: ShardKind>(
    shard: &SearchShard<S>,
    index: &str,
    source: &SearchSource,
    analyzer: &Analyzer,
    pinned: Option<&dyn crate::pinned::PinnedTokens>,
    h: &Hybrid,
) -> Result<Hits, ShardError> {
    search_at_effort(
        shard,
        index,
        source,
        analyzer,
        pinned,
        h,
        crate::knn::index_effort(shard.meta.settings()).into(),
    )
}

pub(crate) fn search_at_effort<S: ShardKind>(
    shard: &SearchShard<S>,
    index: &str,
    source: &SearchSource,
    analyzer: &Analyzer,
    pinned: Option<&dyn crate::pinned::PinnedTokens>,
    h: &Hybrid,
    index_effort: crate::knn::SearchEffort,
) -> Result<Hits, ShardError> {
    refusal(source)?;
    let meta = &shard.meta;
    let depth_refusal = match h.pagination_depth {
        Some(0) => Some("pagination_depth must not be zero"),
        Some(d) if d > crate::result_window::max_result_window(meta) => {
            Some("pagination_depth should be less than or equal to index.max_result_window setting")
        }
        _ => None,
    };
    if let Some(reason) = depth_refusal {
        return Err(ShardError::bad_request(shard_failure(
            Failure::plain("illegal_argument_exception", reason),
            index,
            meta.uuid(),
        )));
    }
    let depth = h.pagination_depth.unwrap_or(source.size);
    // The sub-queries sit in the count pass's tree from the start, so each
    // `knn` node keeps one address and is answered once for every pass.
    // ALLOC: one box holding at most five sub-queries, once.
    let mut count_query = Query::Bool(Box::new(BoolQuery {
        should: narrowed(h),
        // ALLOC: one short string, once.
        minimum_should_match: Some("1".to_owned()),
        adjust_pure_negative: true,
        boost: 1.0,
        ..BoolQuery::default()
    }));
    let subs = should_len(&count_query);
    // Refused before any pass runs, and built once, only for an explain.
    let explained = if source.explain {
        let subs = match &count_query {
            Query::Bool(b) => b.should.as_slice(),
            _ => &[],
        };
        crate::hybrid_explain::prepare(shard, index, subs, source.now_millis, analyzer, pinned)?
    } else {
        // ALLOC: empty, no allocation.
        Vec::new()
    };
    let shared = shared_knn(
        shard,
        index,
        &count_query,
        source.now_millis,
        analyzer,
        pinned,
        index_effort,
    )?;
    // ALLOC: one entry a sub-query (at most five) or a hit of its pagination depth.
    let mut union: Vec<Hit> = Vec::new();
    // ALLOC: one entry a sub-query (at most five) or a hit of its pagination depth.
    let mut at: HashMap<i32, usize> = HashMap::new();
    // ALLOC: one list a sub-query, at most five, of at most the pagination depth.
    let mut lists: Vec<Vec<(usize, f32)>> = Vec::with_capacity(subs);
    let mut template: Option<Hits> = None;
    // ALLOC: one plan a sub-query, at most five.
    let mut plans: Vec<crate::fetch::highlight::Plan> = Vec::new();
    for i in 0..subs {
        let mut own = source.clone();
        own.query = Some(take_sub(&mut count_query, i));
        own.from = 0;
        own.size = depth;
        own.track_total_hits = None;
        own.fusion = None;
        // A `min_score` cuts the fused scores, not a sub-query's own.
        own.min_score = None;
        // The groups are taken from the fused hits, not from a sub-query's.
        own.collapse = None;
        // The explanations are given once, over the union.
        own.explain = false;
        // The aggregations run once, over the documents any sub-query matches.
        own.aggs = Vec::new(); // ALLOC: empty, no allocation
        own.pipelines = Vec::new(); // ALLOC: empty, no allocation
        let found = crate::search::search_shared(
            shard,
            index,
            &own,
            analyzer,
            pinned,
            shared.as_ref(),
            index_effort,
        );
        put_sub(&mut count_query, i, own.query.take());
        let found = found?;
        if let Some(plan) = &found.highlight {
            plans.push(plan.clone()); // ALLOC: one plan a sub-query, bounded by the request body.
        }
        // ALLOC: one entry a hit the sub-query kept, at most the pagination depth.
        let mut list = Vec::with_capacity(found.hits.len());
        for hit in &found.hits {
            let slot = *at.entry(hit.doc).or_insert_with(|| {
                union.push(hit.clone());
                union.len().saturating_sub(1)
            });
            list.push((slot, hit.score.unwrap_or(0.0)));
        }
        lists.push(list);
        template.get_or_insert(found);
    }
    let Some(mut hits) = template else {
        return Err(ShardError::bad_request(Failure::plain(
            "illegal_argument_exception",
            "[hybrid] requires 'queries' field with at least one clause",
        )));
    };
    let keys = collapse_keys(shard, source, &union)?;
    hits.hits = union;
    hits.highlight = joined_highlight(plans);
    hits.max_score = None;
    // ALLOC: empty, no allocation.
    hits.aggregations = Vec::new();
    hits.explanations = if source.explain && !hits.hits.is_empty() {
        crate::hybrid_explain::explain_hits(shard, &explained, &hits.hits)?
    } else {
        // ALLOC: empty, no allocation.
        Vec::new()
    };
    // ALLOC: one entry a sub-query (at most five) or a hit of its pagination depth.
    hits.matched = Vec::new();
    // ALLOC: one entry a sub-query (at most five) or a hit of its pagination depth.
    hits.inner = Vec::new();
    hits.fields = if hits.hits.is_empty() {
        // ALLOC: one entry a sub-query (at most five) or a hit of its pagination depth.
        Vec::new()
    } else {
        crate::fetch::script_fields::all(source, (meta.mapping(), meta.analysis()))?
    };
    // The total and the aggregations cover every document any sub-query
    // matches: one pass over the sub-queries as a `should`, no hits.
    let tracked = source.track_total_hits.is_some();
    if tracked || !source.aggs.is_empty() {
        let mut count = source.clone();
        count.from = 0;
        count.size = 0;
        count.fusion = None;
        count.min_score = None;
        count.collapse = None;
        count.explain = false;
        // The aggregations and the total cover every match, whatever the sort.
        count.sort = Vec::new(); // ALLOC: empty, no allocation
        count.search_after = Vec::new(); // ALLOC: empty, no allocation
        count.query = Some(count_query);
        let counted = crate::search::search_shared(
            shard,
            index,
            &count,
            analyzer,
            pinned,
            shared.as_ref(),
            index_effort,
        )?;
        if tracked {
            hits.total = counted.total;
            hits.exact = counted.exact;
        } else {
            hits.total = 0;
            hits.exact = true;
        }
        hits.aggregations = counted.aggregations;
        hits.pipelines = counted.pipelines;
    } else {
        hits.total = 0;
        hits.exact = true;
    }
    hits.parts = Some(Parts { lists, keys });
    Ok(hits)
}

/// The group of each of `hits` under the search's `collapse`, or `None`
/// without one.
fn collapse_keys<S: ShardKind>(
    shard: &SearchShard<S>,
    source: &SearchSource,
    hits: &[Hit],
) -> Result<Option<Vec<Option<Vec<u8>>>>, ShardError> {
    use crate::fetch::docvalue_fields::Value;
    let Some(plan) = crate::search_collapse::plan(source, shard.meta.mapping())? else {
        return Ok(None);
    };
    // ALLOC: one reader a segment.
    let readers: Vec<&_> = shard.reader.segment_readers().iter().collect();
    // ALLOC: one key a union hit, at most five times the pagination depth.
    let mut keys = Vec::with_capacity(hits.len());
    for hit in hits {
        let key = match plan.value(&readers, hit.doc).map_err(ShardError::engine)? {
            None => None,
            // ALLOC: one key a union hit.
            Some(Value::Long(n)) => Some(n.to_be_bytes().to_vec()),
            Some(Value::Term(t)) => Some(t),
            Some(_) => {
                return Err(ShardError::engine(std::io::Error::other(
                    "a collapse value of another kind",
                )));
            }
        };
        keys.push(key); // ALLOC: bounded by the union.
    }
    Ok(Some(keys))
}

/// The `knn` answers of every sub-query of `tree`, found once, or none when
/// it holds no `knn` or `percolate` node to answer.
fn shared_knn<S: ShardKind>(
    shard: &SearchShard<S>,
    index: &str,
    tree: &Query,
    now_millis: Option<i64>,
    analyzer: &Analyzer,
    pinned: Option<&dyn crate::pinned::PinnedTokens>,
    index_effort: crate::knn::SearchEffort,
) -> Result<Option<crate::knn::KnnResults>, ShardError> {
    let meta = &shard.meta;
    crate::knn::models::ensure(meta.mapping()).map_err(ShardError::engine)?;
    let cx = crate::lucene_query::QueryContext {
        mapping: meta.mapping(),
        analyzer,
        max_doc: shard.reader.max_doc(),
        knn: None,
        pinned,
        custom: meta.analysis().registry(),
        now_millis,
        shard: Some(crate::shard_ref::ShardRef::of(shard, index)),
        volatile: None,
        unmapped: crate::unmapped::Unmapped::Lenient,
    };
    Ok(
        crate::knn::prepare_at_effort(shard, Some(tree), &cx, true, index_effort)
            .map_err(|f| ShardError::of_prepared_query(f, index, meta.uuid()))?
            .map(|(answers, _segments)| answers),
    )
}

/// How many sub-queries `tree` holds.
fn should_len(tree: &Query) -> usize {
    match tree {
        Query::Bool(b) => b.should.len(),
        _ => 0,
    }
}

/// Moves sub-query `i` out of `tree`, leaving a placeholder; a `knn` node
/// inside it keeps its address, because it sits behind a box.
fn take_sub(tree: &mut Query, i: usize) -> Query {
    match tree {
        Query::Bool(b) => std::mem::replace(&mut b.should[i], Query::MatchAll { boost: 1.0 }),
        other => std::mem::replace(other, Query::MatchAll { boost: 1.0 }),
    }
}

/// Puts sub-query `i` back where [`take_sub`] found it.
fn put_sub(tree: &mut Query, i: usize, sub: Option<Query>) {
    if let (Query::Bool(b), Some(sub)) = (tree, sub) {
        b.should[i] = sub;
    }
}

/// One highlight plan for the whole hybrid query: the fields of the first
/// sub-query's plan, matched against any sub-query's query.
fn joined_highlight(
    plans: Vec<crate::fetch::highlight::Plan>,
) -> Option<crate::fetch::highlight::Plan> {
    use lucene_search::{BooleanQuery, Clause};
    let fields = plans.first()?.fields.clone(); // ALLOC: one entry a highlighted field.
    let should: Vec<Clause> = plans.into_iter().map(|p| p.query).collect(); // ALLOC: one clause a sub-query, at most five.
    Some(crate::fetch::highlight::Plan {
        query: Clause::Boolean(Box::new(BooleanQuery {
            should,
            ..BooleanQuery::default()
        })),
        fields,
        percolate: None,
    })
}
