//! Resolving a query's `has_child` and `has_parent` joins against the
//! shard's segments before it is searched, and what the joins reserve.
//!
//! Each late join becomes a global-ordinals join over the parent-id field,
//! as `JoinUtil.createJoinQuery` builds it once the searcher is known.

use std::collections::HashMap;

use lucene_search::BooleanQuery;
use lucene_search::directory_reader::DirectoryReader;
use lucene_search::field_norms::FieldNorms;
use lucene_search::index_searcher::IndexSearcher;
use lucene_search::join::{has_late_joins, resolve_late_joins};
use lucene_search::multi_segment::OpenSegment;
use oss_blob::BlobStore;

use crate::OpenShard;
use crate::dsl::SearchSource;
use crate::dsl::queries::More;
use crate::dsl::queries::has_join::HasJoin;
use crate::dsl::queries::nested::ScoreMode;
use crate::dsl::query::Query;
use crate::failure::Failure;
use crate::search::ShardError;

/// `query` with its late joins resolved, or `query` itself when it has none.
pub(crate) fn resolve<S: BlobStore + 'static>(
    shard: &OpenShard<S>,
    segments: &[OpenSegment<'_>],
    norms: &[Option<&HashMap<String, FieldNorms<'_>>>],
    query: BooleanQuery,
) -> Result<BooleanQuery, ShardError> {
    if !has_late_joins(&query) {
        return Ok(query);
    }
    let searcher = IndexSearcher::new(segments, norms).map_err(ShardError::engine)?;
    resolve_on(&searcher, &shard.reader, query).map_err(|e| match e {
        // A join where the engine cannot resolve one, such as inside a
        // `function_score`: the request's, not the node's.
        lucene_search::Error::IllegalArgument(m) => {
            ShardError::bad_request(Failure::plain("illegal_argument_exception", m))
        }
        other => ShardError::engine(other),
    })
}

/// As [`resolve`], against a searcher already built over `reader`'s
/// segments. The ordinal map is the reader's cached global ordinals of the
/// join field, so a second search of the same reader builds nothing.
///
/// # Errors
/// The engine's failure to read the field's ordinals or run the join.
pub(crate) fn resolve_on(
    searcher: &IndexSearcher<'_, '_>,
    reader: &DirectoryReader,
    query: BooleanQuery,
) -> lucene_search::Result<BooleanQuery> {
    if !has_late_joins(&query) {
        return Ok(query);
    }
    let map = |field: &str| reader.global_ords(field).map(|g| Some(g.ordinal_map()));
    // ALLOC: one resolved copy of the query, bounded by its size.
    let resolved = resolve_late_joins(&query, searcher, &map)?;
    Ok(resolved.unwrap_or(query))
}

/// The most bytes one join holds over `docs` documents, which bound the
/// global ordinals of its parent-id field: a bit an ordinal for those
/// collected, a double for its score unless the mode is `none`, and an int
/// for its count under `avg` or a `min_children` or `max_children` bound.
fn join_bytes(q: &HasJoin, docs: usize) -> usize {
    let bounded = q.min > 1 || q.max < i32::MAX;
    let mut per = 0usize;
    if q.score_mode != ScoreMode::None {
        per = per.saturating_add(8);
    }
    if q.score_mode == ScoreMode::Avg || bounded {
        per = per.saturating_add(4);
    }
    docs.div_ceil(8).saturating_add(docs.saturating_mul(per))
}

/// What the joins in `q` hold over `docs` documents.
fn query_bytes(q: &Query, docs: usize) -> usize {
    let all = |qs: &mut dyn Iterator<Item = &Query>| {
        qs.map(|q| query_bytes(q, docs))
            .fold(0, usize::saturating_add)
    };
    match q {
        Query::Named(n) => query_bytes(&n.query, docs),
        Query::Bool(b) => all(&mut b
            .must
            .iter()
            .chain(&b.should)
            .chain(&b.must_not)
            .chain(&b.filter)),
        Query::More(more) => match &**more {
            More::HasJoin(h, _) => join_bytes(h, docs).saturating_add(query_bytes(&h.query, docs)),
            More::ConstantScore { filter, .. } => query_bytes(filter, docs),
            More::DisMax { queries, .. } => all(&mut queries.iter()),
            More::FunctionScore(f, _) => all(&mut f.query.iter()),
            More::Nested(n, _) => query_bytes(&n.query, docs),
            More::Knn(k) => k.filter.as_ref().map_or(0, |f| query_bytes(f, docs)),
            _ => 0,
        },
        _ => 0,
    }
}

/// The most bytes the joins of `source` hold on `shard`: its query's, which
/// is resolved once and kept for the search, and again those of the one
/// query, post filter or rescore whose named queries are being scored, each
/// resolved on its own and dropped before the next.
pub(crate) fn reserved<S: BlobStore + 'static>(
    source: &SearchSource,
    shard: &OpenShard<S>,
) -> usize {
    let docs = usize::try_from(shard.reader.max_doc()).unwrap_or(usize::MAX);
    let held = source.query.as_ref().map_or(0, |q| query_bytes(q, docs));
    let named = source
        .query
        .iter()
        .chain(&source.post_filter)
        .chain(source.rescore.iter().map(|r| &r.query))
        .filter(|q| !crate::search_named::collect(q).is_empty())
        .map(|q| query_bytes(q, docs))
        .max()
        .unwrap_or(0);
    held.saturating_add(named)
}

#[cfg(test)]
#[path = "search_join_tests.rs"]
mod tests;
