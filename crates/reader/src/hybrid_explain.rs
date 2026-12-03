//! `explain` on a hybrid search: each kept hit carries the explanation of
//! every sub-query for that document under a "combined score of:" whose
//! value is the best of theirs, as the plugin's query explains itself in the
//! stock 3.10.0 recording (fixtures/compat/hybrid/hybrid-explain-one-shard.json).
//! The value is the raw score, not the fused one in `_score`.

use std::collections::HashMap;

use lucene_analysis::Analyzer;
use lucene_search::field_norms::FieldNorms;
use lucene_search::index_searcher::IndexSearcher;
use lucene_search::{BooleanQuery, Explanation};
use oss_blob::BlobStore;

use crate::OpenShard;
use crate::dsl::Query;
use crate::failure::Failure;
use crate::fetch::explain;
use crate::lucene_query::{QueryContext, shard_failure, to_lucene};
use crate::search::Hit;
use crate::search_error::ShardError;

fn refused(what: &str) -> ShardError {
    ShardError {
        status: 501,
        failure: Failure::plain(
            "not_implemented",
            // ALLOC: error path; one message.
            format!(
                "[explain with {what}] is not supported with a [hybrid] query by this node yet"
            ),
        ),
    }
}

/// The sub-queries `subs` as the engine explains them: refused before any
/// pass runs when this node does not give their explanation as the plugin
/// does, rewritten once otherwise.
///
/// # Errors
/// A 501 for a `knn` or `percolate` sub-query, or what a search's explain
/// refuses; or what a sub-query fails to build with.
pub(crate) fn prepare<S: BlobStore + 'static>(
    shard: &OpenShard<S>,
    index: &str,
    subs: &[Query],
    now_millis: Option<i64>,
    analyzer: &Analyzer,
    pinned: Option<&dyn crate::pinned::PinnedTokens>,
) -> Result<Vec<BooleanQuery>, ShardError> {
    let meta = &shard.meta;
    let cx = QueryContext {
        mapping: &meta.mapping,
        analyzer,
        max_doc: shard.reader.max_doc(),
        knn: None,
        pinned,
        now_millis,
        shard: Some(crate::shard_ref::ShardRef::of(shard, index)),
        volatile: None,
        unmapped: crate::unmapped::Unmapped::Lenient,
    };
    // ALLOC: one query a sub-query, at most five.
    let mut queries: Vec<BooleanQuery> = Vec::with_capacity(subs.len());
    for sub in subs {
        if !crate::percolate::nodes(sub, false).is_empty() {
            return Err(refused("a percolate sub-query"));
        }
        if crate::knn::prepare(shard, Some(sub), &cx, false)
            .map_err(|f| ShardError::bad_request(shard_failure(f, index, &meta.uuid)))?
            .is_some()
        {
            return Err(refused("a knn sub-query"));
        }
        let query = to_lucene(sub, &cx)
            .map_err(|f| ShardError::of_query(shard_failure(f, index, &meta.uuid)))?;
        if let Some(what) = explain::refusal(&query) {
            return Err(refused(what));
        }
        let query = crate::dsl::queries::nested_build::skip_nested(query, &meta.mapping);
        queries.push(explain::rewritten(&query));
    }
    Ok(queries)
}

/// The explanation of each of `hits`, in order, over the sub-queries
/// [`prepare`] built.
///
/// # Errors
/// The engine's failure.
pub(crate) fn explain_hits<S: BlobStore + 'static>(
    shard: &OpenShard<S>,
    queries: &[BooleanQuery],
    hits: &[Hit],
) -> Result<Vec<Explanation>, ShardError> {
    let mut fields: Vec<String> = queries
        .iter()
        .flat_map(crate::search_query_fields::scored_fields)
        // ALLOC: one field name a scored field of a sub-query.
        .collect();
    fields.sort_unstable();
    fields.dedup();
    let owned = shard
        .reader
        .field_norms_by_field(&fields)
        .map_err(ShardError::engine)?;
    // ALLOC: one entry a segment.
    let norms: Vec<Option<&HashMap<String, FieldNorms<'_>>>> = owned.iter().map(Some).collect();
    let mut opened = shard.reader.open_segments().map_err(ShardError::engine)?;
    if queries.iter().any(crate::search_query_fields::has_points) {
        opened.open_points().map_err(ShardError::engine)?;
    }
    let segments = opened.as_open_segments();
    let searcher = IndexSearcher::new(&segments, &norms).map_err(ShardError::engine)?;
    hits.iter()
        .map(|hit| {
            // ALLOC: one detail a sub-query, at most five.
            let mut details = Vec::with_capacity(queries.len());
            for query in queries {
                details.push(
                    explain::explain_rewritten(&searcher, query, hit.doc)
                        .map_err(|e| ShardError::engine(std::io::Error::other(e)))?,
                );
            }
            let best = details.iter().map(|d| d.value).fold(0.0_f32, f32::max);
            let mut root = Explanation::match_double(f64::from(best), "combined score of:");
            root.details = details;
            Ok(root)
        })
        // ALLOC: one explanation a union hit, at most five times the pagination depth, reserved with the search's hits.
        .collect()
}
