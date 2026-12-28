//! `_explain`: how one document scores against a query, or why it does not
//! match, as `TransportExplainAction` answers at OpenSearch 3.10.0.
//!
//! The document is found by its `_id` term, the root of a nested block
//! rather than one of its objects, and the query, built as a search builds
//! it, is explained against that one document. A document that does not
//! match is explained too, as Lucene says why.

use crate::IndexInfo as _;
use std::collections::HashMap;

use crate::ShardKind;
use lucene_analysis::Analyzer;
use lucene_search::field_norms::FieldNorms;
use lucene_search::index_searcher::IndexSearcher;
use lucene_search::query::TermInSetQuery;
use lucene_search::top_field::{SortField, SortType};
use lucene_search::{BooleanQuery, Clause, Explanation};
use oss_doc::lucene::uid;

use crate::SearchShard;
use crate::dsl::SearchSource;
use crate::failure::Failure;
use crate::fetch::explain;
use crate::lucene_query::{QueryContext, shard_failure, to_lucene};
use crate::search::ShardError;

/// Refuse query families this document-explanation endpoint cannot explain.
/// Call before opening a shard so an unsupported query never warms vector files.
/// Parsed-query and authorization checks remain the caller's responsibility.
///
/// # Errors
/// A typed400 refusal for a percolate or reachable vector query. This can
/// precede shard lookup and vector mapping validation.
pub fn preflight(source: &SearchSource) -> Result<(), ShardError> {
    if let Some(q) = &source.query {
        if !crate::percolate::nodes(q, false).is_empty() {
            return Err(refused("a percolate query"));
        }
        if crate::knn::any(q) {
            return Err(refused("a knn query"));
        }
    }
    Ok(())
}

fn refused(what: &str) -> ShardError {
    ShardError::bad_request(Failure::plain(
        "illegal_argument_exception",
        // ALLOC: error path; one message.
        format!("explain of {what} is not supported by this node yet"),
    ))
}

/// The explanation of document `id` for `source`'s query on `shard`; none
/// when the shard holds no live document of that id that `visible`, the
/// filter document-level security sets when there is one, matches.
///
/// # Errors
///
/// A query that does not build, one whose explanation this node does not
/// give as OpenSearch does, or the engine's failure.
pub fn explain_id<S: ShardKind>(
    shard: &SearchShard<S>,
    index: &str,
    (source, visible): (&SearchSource, Option<&crate::dsl::Query>),
    id: &str,
    pinned: Option<&dyn crate::pinned::PinnedTokens>,
) -> Result<Option<Explanation>, ShardError> {
    preflight(source)?;
    let meta = &shard.meta;
    let analyzer = Analyzer::standard(None);
    let cx = QueryContext {
        mapping: meta.mapping(),
        analyzer: &analyzer,
        max_doc: shard.reader.max_doc(),
        knn: None,
        pinned,
        custom: meta.analysis().registry(),
        now_millis: source.now_millis,
        shard: Some(crate::shard_ref::ShardRef::of(shard, index)),
        volatile: None,
        unmapped: crate::unmapped::Unmapped::Lenient,
    };
    let query = match &source.query {
        Some(q) => to_lucene(q, &cx),
        None => to_lucene(&crate::dsl::Query::MatchAll { boost: 1.0 }, &cx),
    }
    .map_err(|f| ShardError::of_query(shard_failure(f, index, meta.uuid())))?;
    if let Some(what) = explain::refusal(&query) {
        return Err(refused(what));
    }
    let query = crate::dsl::queries::nested_build::skip_nested(query, meta.mapping());
    let term = uid(id).map_err(|e| {
        ShardError::bad_request(Failure::plain(
            "illegal_argument_exception",
            // ALLOC: error path; one message.
            format!("the id [{id}] cannot be looked up: {e:?}"),
        ))
    })?;
    // ALLOC: one lookup query of one term, and the visible filter.
    let mut lookup = BooleanQuery {
        filter: vec![Clause::TermInSet(TermInSetQuery::new("_id", vec![term]))],
        ..BooleanQuery::default()
    };
    if let Some(v) = visible {
        let filter = to_lucene(v, &cx)
            .map_err(|f| ShardError::of_query(shard_failure(f, index, meta.uuid())))?;
        // ALLOC: one box for the filter's query.
        lookup.filter.push(Clause::Boolean(Box::new(filter)));
    }
    let fields = crate::search_query_fields::scored_fields(&query);
    let owned = shard
        .reader
        .field_norms_by_field(&fields)
        .map_err(ShardError::engine)?;
    // ALLOC: one entry a segment.
    let norms: Vec<Option<&HashMap<String, FieldNorms<'_>>>> = owned.iter().map(Some).collect();
    let mut opened = shard.reader.open_segments().map_err(ShardError::engine)?;
    if crate::search_query_fields::has_points(&query)
        || crate::search_query_fields::has_points(&lookup)
    {
        opened.open_points().map_err(ShardError::engine)?;
    }
    let segments = opened.as_open_segments();
    let searcher = IndexSearcher::new(&segments, &norms).map_err(ShardError::engine)?;
    // A nested object's document carries the `_id` term but no sequence
    // number: sorted last, it never takes its root's place.
    let mut seq = SortField::numeric("_seq_no", SortType::Long, false);
    seq.missing = i64::MAX;
    let top = searcher
        .search_sorted(shard.reader.segment_readers(), &lookup, 1, &[seq], None)
        .map_err(ShardError::engine)?;
    let Some(hit) = top.hits.first() else {
        return Ok(None);
    };
    explain::explain_doc(&searcher, &query, hit.doc)
        .map(Some)
        .map_err(ShardError::engine)
}
