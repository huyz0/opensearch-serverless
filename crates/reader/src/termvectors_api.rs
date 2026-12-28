//! `_termvectors`: a document's terms, positions and offsets, computed from
//! its `_source` as `TermVectorsService.generateTermVectors` computes them
//! for a field that stores none (no field here stores term vectors), with
//! the shard's field and term statistics, as OpenSearch 3.10.0 answers.
//!
//! The document is found by its `_id` term, as `_explain` finds it, on a
//! shard already open; an artificial document is given whole. Nothing is
//! read from the store beyond what opening the shard read.

use crate::IndexInfo as _;
use std::collections::HashMap;

use crate::ShardKind;
use lucene_search::field_norms::FieldNorms;
use lucene_search::index_searcher::IndexSearcher;
use lucene_search::query::TermInSetQuery;
use lucene_search::similarities::{CollectionStatistics, TermStatistics};
use lucene_search::top_field::{SortField, SortType};
use lucene_search::{BooleanQuery, Clause};
use oss_doc::lucene::term_vectors::{FieldVector, term_vectors};
use oss_doc::lucene::uid;
use oss_doc::mapping::Mapping;

use crate::SearchShard;
use crate::failure::Failure;
use crate::lucene_query::{QueryContext, shard_failure, to_lucene};
use crate::search::ShardError;

/// The most tokens one field of a document gives, as
/// `index.analyze.max_token_count`'s default.
pub const MAX_FIELD_TOKENS: i64 = 10_000;

/// The most tokens one answer gives over all its fields.
pub const MAX_TOKENS: i64 = 100_000;

/// The document whose vectors are asked for.
pub enum Doc<'a> {
    /// The live document of this id on the shard.
    Id(&'a str),
    /// An artificial document, given as its source.
    Given(&'a [u8]),
}

/// What an answer holds beyond the terms.
#[derive(Clone, Copy, Default)]
pub struct Want {
    /// Each field's `doc_count`, `sum_doc_freq` and `sum_ttf`.
    pub field_statistics: bool,
    /// Each term's `doc_freq` and `ttf`.
    pub term_statistics: bool,
}

/// The answer: the document's version and its fields, or none when it is
/// not found.
pub struct Found {
    /// The live document's `_version`; 0 for an artificial one, as stock's
    /// response leaves it.
    pub version: i64,
    /// One entry a field, in name order.
    pub fields: Vec<FieldAnswer>,
}

/// One field of the answer: its terms, and the statistics asked for.
pub struct FieldAnswer {
    /// The field's terms, in byte order.
    pub vector: FieldVector,
    /// The field's statistics over the shard, when asked and it has any.
    pub field: Option<CollectionStatistics>,
    /// Each term's statistics over the shard, parallel to the terms, when
    /// asked: `None` for a term the shard does not hold.
    pub terms: Vec<Option<TermStatistics>>,
}

/// The term vectors of `doc` on `shard`, its fields narrowed to those
/// `fields` names (each a name or a pattern with `*`) when given; none when
/// an id names no live document `visible` (document-level security's
/// filter, when there is one, its pinned fields read through `pinned`)
/// lets through.
///
/// # Errors
///
/// A source the mapping refuses, a field whose analyzer is pinned, a field
/// past [`MAX_FIELD_TOKENS`] or an answer past [`MAX_TOKENS`], or the
/// engine's failure.
pub fn shard_term_vectors<S: ShardKind>(
    shard: &SearchShard<S>,
    index: &str,
    (doc, visible): (Doc<'_>, Option<&crate::dsl::Query>),
    fields: Option<&[String]>,
    want: Want,
    pinned: Option<&dyn crate::pinned::PinnedTokens>,
) -> Result<Option<Found>, ShardError> {
    let meta = &shard.meta;
    let json = meta.mapping().json();
    let text = (!json.trim().is_empty()).then_some(json);
    let mapping = Mapping::from_descriptor_pinned(text).map_err(|e| refused(&e.reason))?;
    // ALLOC: one entry a segment.
    let owned = shard
        .reader
        .field_norms_by_field(&[])
        .map_err(ShardError::engine)?;
    // ALLOC: one entry a segment.
    let norms: Vec<Option<&HashMap<String, FieldNorms<'_>>>> = owned.iter().map(Some).collect();
    let opened = shard.reader.open_segments().map_err(ShardError::engine)?;
    let segments = opened.as_open_segments();
    let searcher = IndexSearcher::new(&segments, &norms).map_err(ShardError::engine)?;
    let stored;
    let (id, source, version): (&str, &[u8], i64) = match doc {
        Doc::Given(source) => ("_artificial", source, 0),
        Doc::Id(id) => {
            let analyzer = lucene_analysis::Analyzer::standard(None);
            let cx = QueryContext {
                mapping: meta.mapping(),
                analyzer: &analyzer,
                max_doc: shard.reader.max_doc(),
                knn: None,
                pinned,
                custom: meta.analysis().registry(),
                now_millis: None,
                shard: Some(crate::shard_ref::ShardRef::of(shard, index)),
                volatile: None,
                unmapped: crate::unmapped::Unmapped::Lenient,
            };
            let Some((source, version)) = find_source(shard, &searcher, &cx, (id, visible), index)?
            else {
                return Ok(None);
            };
            stored = source;
            (id, stored.as_slice(), version)
        }
    };
    let vectors =
        term_vectors(&mapping, id, source, &[], meta.analysis().0.as_ref()).map_err(|e| {
            if e.ty.starts_with("extension_") {
                refused("term vectors of a field whose analyzer is pinned")
            } else {
                ShardError::bad_request(Failure::plain(
                    // ALLOC: error path; the mapping's words.
                    e.ty, e.reason,
                ))
            }
        })?;
    let mut total = 0i64;
    // ALLOC: one entry a field the document indexes.
    let mut out = Vec::new();
    for vector in vectors {
        if fields.is_some_and(|f| !f.iter().any(|p| glob(p, &vector.field))) {
            continue;
        }
        let tokens: i64 = vector.terms.iter().map(|t| i64::from(t.freq)).sum();
        total = total.saturating_add(tokens);
        if tokens > MAX_FIELD_TOKENS || total > MAX_TOKENS {
            return Err(ShardError::bad_request(Failure::plain(
                "illegal_argument_exception",
                // ALLOC: error path; one message.
                format!(
                    "the term vectors of this document are more than {MAX_FIELD_TOKENS} tokens a \
                     field or {MAX_TOKENS} in all: name fewer fields"
                ),
            )));
        }
        let field = if want.field_statistics {
            searcher
                .collection_statistics(&vector.field)
                .map_err(ShardError::engine)?
        } else {
            None
        };
        let terms = if want.term_statistics {
            vector
                .terms
                .iter()
                .map(|t| searcher.term_statistics(&vector.field, &t.term))
                // ALLOC: one entry a term of the field, bounded by MAX_FIELD_TOKENS.
                .collect::<Result<Vec<_>, _>>()
                .map_err(ShardError::engine)?
        } else {
            // ALLOC: none; an empty list.
            Vec::new()
        };
        out.push(FieldAnswer {
            vector,
            field,
            terms,
        });
    }
    Ok(Some(Found {
        version,
        fields: out,
    }))
}

/// The stored `_source` and `_version` of the live document `id`, found as
/// `_explain` finds it.
fn find_source<S: ShardKind>(
    shard: &SearchShard<S>,
    searcher: &IndexSearcher<'_, '_>,
    cx: &QueryContext<'_>,
    (id, visible): (&str, Option<&crate::dsl::Query>),
    index: &str,
) -> Result<Option<(Vec<u8>, i64)>, ShardError> {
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
        let filter = to_lucene(v, cx)
            .map_err(|f| ShardError::of_query(shard_failure(f, index, shard.meta.uuid())))?;
        // ALLOC: one box for the filter's query.
        lookup.filter.push(Clause::Boolean(Box::new(filter)));
    }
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
    let readers = shard.reader.segment_readers();
    let Some(segment) = readers.iter().rev().find(|r| r.doc_base <= hit.doc) else {
        return Ok(None);
    };
    let version = crate::fetch::hit_meta::first(
        segment,
        "_version",
        hit.doc.saturating_sub(segment.doc_base),
    )
    .map_err(ShardError::engine)?
    .unwrap_or(1);
    let source = crate::response::stored_source(shard, hit.doc).map_err(ShardError::engine)?;
    Ok(source.map(|s| (s, version)))
}

/// Whether `name` matches `pattern`, whose `*` stand for any run.
fn glob(pattern: &str, name: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = name.strip_prefix(first) else {
        return false;
    };
    // ALLOC: the pattern's pieces, a few.
    let pieces: Vec<&str> = parts.collect();
    let Some((last, middle)) = pieces.split_last() else {
        return rest.is_empty();
    };
    for piece in middle {
        match rest.find(piece) {
            Some(at) => rest = &rest[at.saturating_add(piece.len())..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

fn refused(what: &str) -> ShardError {
    ShardError::bad_request(Failure::plain(
        "illegal_argument_exception",
        // ALLOC: error path; one message.
        format!("{what} is not supported by this node yet"),
    ))
}

#[cfg(test)]
mod tests {
    use super::glob;

    #[test]
    fn a_pattern_matches_as_a_field_pattern_does() {
        assert!(glob("title", "title"));
        assert!(!glob("title", "titles"));
        assert!(glob("ti*", "title"));
        assert!(glob("*le", "title"));
        assert!(glob("t*t*e", "title"));
        assert!(glob("*", "x"));
        assert!(!glob("a*b", "ac"));
    }
}
