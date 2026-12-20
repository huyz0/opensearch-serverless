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
/// segments. Ordinary joins reuse the reader's global ordinals. Scoped
/// maps are charged to this search and released with its resolved query.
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
    // Only ordinary joins may retain a map beyond the search reservation.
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
    // Scoped maps hold at most one key per document, with 8 bytes
    // of forward and 12 bytes of reverse ordinals. Allow room for
    // growing buffers and the conversion to shared slices during merge.
    let mut per = if q.scope_prefix.is_some() {
        64usize
    } else {
        0usize
    };
    if q.score_mode != ScoreMode::None {
        per = per.saturating_add(8);
    }
    if q.score_mode == ScoreMode::Avg || bounded {
        per = per.saturating_add(4);
    }
    docs.div_ceil(8).saturating_add(docs.saturating_mul(per))
}

/// What the joins in `q` hold over `docs` documents.
fn query_bytes(q: &Query, docs: usize, scratch: &dyn Fn(&HasJoin) -> usize) -> usize {
    let all = |qs: &mut dyn Iterator<Item = &Query>| {
        qs.map(|q| query_bytes(q, docs, scratch))
            .fold(0, usize::saturating_add)
    };
    match q {
        Query::Named(n) => query_bytes(&n.query, docs, scratch),
        Query::Bool(b) => all(&mut b
            .must
            .iter()
            .chain(&b.should)
            .chain(&b.must_not)
            .chain(&b.filter)),
        Query::More(more) => match &**more {
            More::HasJoin(h, _) => join_bytes(h, docs)
                .saturating_add(scratch(h))
                .saturating_add(query_bytes(&h.query, docs, scratch)),
            More::ConstantScore { filter, .. } => query_bytes(filter, docs, scratch),
            More::DisMax { queries, .. } => all(&mut queries.iter()),
            More::FunctionScore(f, _) => all(&mut f.query.iter()),
            More::Nested(n, _) => query_bytes(&n.query, docs, scratch),
            More::Knn(k) => k
                .filter
                .as_ref()
                .map_or(0, |f| query_bytes(f, docs, scratch)),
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
    let scratch = &|q: &HasJoin| {
        if q.scope_prefix.is_none() {
            return 0;
        }
        let Some(join) = shard.meta.mapping.join() else {
            return 0;
        };
        let parent = if q.child {
            let Some(parent) = join.parent_of(&q.ty) else {
                return 0;
            };
            parent
        } else {
            q.ty.as_str()
        };
        // ALLOC: one field name bounded by the mapping and query.
        let field = join.parent_id_field(parent);
        shard
            .reader
            .segment_readers()
            .iter()
            .fold(0usize, |total, leaf| {
                // Cursor, offsets and merge heap, plus the decoded block and
                // two growable copies of the longest key in this dictionary.
                let leaf_bytes = match lucene_search::global_ords::keyword_column(leaf, &field) {
                    Ok(Some((_, _, entry))) => usize::try_from(entry.max_block_length)
                        .unwrap_or(usize::MAX)
                        .saturating_mul(2)
                        .saturating_add(
                            usize::try_from(entry.max_term_length)
                                .unwrap_or(usize::MAX)
                                .saturating_mul(8),
                        ),
                    Ok(None) => 0,
                    Err(_) => usize::MAX,
                };
                total.saturating_add(2048).saturating_add(leaf_bytes)
            })
    };
    let held = source
        .query
        .as_ref()
        .map_or(0, |q| query_bytes(q, docs, scratch));
    let named = source
        .query
        .iter()
        .chain(&source.post_filter)
        .chain(source.rescore.iter().map(|r| &r.query))
        .filter(|q| !crate::search_named::collect(q).is_empty())
        .map(|q| query_bytes(q, docs, scratch))
        .max()
        .unwrap_or(0);
    held.saturating_add(named)
}

#[cfg(test)]
#[path = "search_join_tests.rs"]
mod tests;
