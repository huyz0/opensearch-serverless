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
use oss_blob::BlobStore;

use crate::OpenShard;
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

/// What a hybrid search takes beside its query, refused by name: the rest
/// of a search is not fused.
///
/// # Errors
///
/// A 501 naming the first option that is set.
pub fn refusal(source: &SearchSource) -> Result<(), ShardError> {
    let named: [(&str, bool); 11] = [
        ("sort", !source.sort.is_empty()),
        ("post_filter", source.post_filter.is_some()),
        (
            "aggregations",
            !source.aggs.is_empty() || !source.pipelines.is_empty(),
        ),
        ("highlight", source.highlight.is_some()),
        ("rescore", !source.rescore.is_empty()),
        ("collapse", source.collapse.is_some()),
        ("explain", source.explain),
        ("search_after", !source.search_after.is_empty()),
        ("min_score", source.min_score.is_some()),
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

/// Each sub-query with the hybrid's `filter` applied.
fn narrowed(h: &Hybrid) -> Vec<Query> {
    h.queries
        .iter()
        .map(|q| match &h.filter {
            None => q.clone(),
            Some(filter) => {
                if let Query::More(more) = q
                    && let More::Knn(knn) = more.as_ref()
                {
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
pub fn search<S: BlobStore + 'static>(
    shard: &OpenShard<S>,
    index: &str,
    source: &SearchSource,
    analyzer: &Analyzer,
    pinned: Option<&dyn crate::pinned::PinnedTokens>,
    h: &Hybrid,
) -> Result<Hits, ShardError> {
    refusal(source)?;
    let meta = &shard.meta;
    let depth_refusal = match h.pagination_depth {
        Some(0) => Some("pagination_depth must not be zero"),
        Some(d) if d > meta.max_result_window() => {
            Some("pagination_depth should be less than or equal to index.max_result_window setting")
        }
        _ => None,
    };
    if let Some(reason) = depth_refusal {
        return Err(ShardError::bad_request(shard_failure(
            Failure::plain("illegal_argument_exception", reason),
            index,
            &meta.uuid,
        )));
    }
    let depth = h.pagination_depth.unwrap_or(source.size);
    let subs = narrowed(h);
    // ALLOC: one entry a sub-query (at most five) or a hit of its pagination depth.
    let mut union: Vec<Hit> = Vec::new();
    // ALLOC: one entry a sub-query (at most five) or a hit of its pagination depth.
    let mut at: HashMap<i32, usize> = HashMap::new();
    // ALLOC: one list a sub-query, at most five, of at most the pagination depth.
    let mut lists: Vec<Vec<(usize, f32)>> = Vec::with_capacity(subs.len());
    let mut template: Option<Hits> = None;
    for sub in &subs {
        let mut own = source.clone();
        own.query = Some(sub.clone());
        own.from = 0;
        own.size = depth;
        own.track_total_hits = None;
        own.fusion = None;
        let found = crate::search::search_with(shard, index, &own, analyzer, pinned)?;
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
    hits.hits = union;
    hits.max_score = None;
    // ALLOC: one entry a sub-query (at most five) or a hit of its pagination depth.
    hits.aggregations = Vec::new();
    // ALLOC: one entry a sub-query (at most five) or a hit of its pagination depth.
    hits.explanations = Vec::new();
    // ALLOC: one entry a sub-query (at most five) or a hit of its pagination depth.
    hits.matched = Vec::new();
    // ALLOC: one entry a sub-query (at most five) or a hit of its pagination depth.
    hits.inner = Vec::new();
    hits.fields = if hits.hits.is_empty() {
        // ALLOC: one entry a sub-query (at most five) or a hit of its pagination depth.
        Vec::new()
    } else {
        crate::fetch::script_fields::all(source, &meta.mapping)?
    };
    // The total counts every document any sub-query matches.
    match source.track_total_hits {
        None => {
            hits.total = 0;
            hits.exact = true;
        }
        Some(_) => {
            let mut count = source.clone();
            count.from = 0;
            count.size = 0;
            count.fusion = None;
            // ALLOC: one entry a sub-query (at most five) or a hit of its pagination depth.
            count.query = Some(Query::Bool(Box::new(BoolQuery {
                should: subs,
                // ALLOC: one entry a sub-query (at most five) or a hit of its pagination depth.
                minimum_should_match: Some("1".to_owned()),
                adjust_pure_negative: true,
                boost: 1.0,
                ..BoolQuery::default()
            })));
            let counted = crate::search::search_with(shard, index, &count, analyzer, pinned)?;
            hits.total = counted.total;
            hits.exact = counted.exact;
        }
    }
    hits.parts = Some(Parts { lists });
    Ok(hits)
}
