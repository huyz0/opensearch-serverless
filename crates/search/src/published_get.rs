//! A document read by id from a shard's published commit: the live document
//! of an id with its version, sequence number, primary term and `_source`,
//! as a realtime get answers it, for an index no writer may open (a
//! follower of cross-cluster replication, whose every document is in its
//! published commit).
//!
//! The document is found by its `_id` term, as `_explain` finds it, on a
//! shard already open. Nothing is read from the store beyond what opening
//! the shard read.

use lucene_codecs::stored_fields::{StoredFieldVisitor, VisitStatus};
use lucene_search::Clause;
use lucene_search::index_searcher::IndexSearcher;
use lucene_search::query::TermInSetQuery;
use lucene_search::top_field::{SortField, SortType};
use oss_doc::lucene::uid;

use crate::SearchShard;
use crate::ShardKind;
use crate::dsl::queries::nested_build::non_nested;
use crate::failure::Failure;
use crate::fetch::hit_meta::first;
use crate::search::ShardError;

/// A live document read from a published commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishedDoc {
    /// `_version`, 1 when the document carries none.
    pub version: i64,
    /// `_seq_no`.
    pub seq_no: i64,
    /// `_primary_term`.
    pub primary_term: i64,
    /// The stored `_source`, as it was indexed.
    pub source: Vec<u8>,
    /// The custom `_routing` it was indexed with, none when it has none.
    pub routing: Option<String>,
}

/// The live document of `id` on `shard`; none when no live root document
/// carries it, or it stores no `_source`.
///
/// # Errors
///
/// An id that cannot be looked up, or the engine's failure.
pub fn published_doc<S: ShardKind>(
    shard: &SearchShard<S>,
    id: &str,
) -> Result<Option<PublishedDoc>, ShardError> {
    let term = uid(id).map_err(|e| {
        ShardError::bad_request(Failure::plain(
            "illegal_argument_exception",
            // ALLOC: error path; one message.
            format!("the id [{id}] cannot be looked up: {e:?}"),
        ))
    })?;
    // ALLOC: one entry a segment; no field is scored.
    let owned = shard
        .reader
        .field_norms_by_field(&[])
        .map_err(ShardError::engine)?;
    // ALLOC: one entry a segment.
    let norms: Vec<_> = owned.iter().map(Some).collect();
    let opened = shard.reader.open_segments().map_err(ShardError::engine)?;
    let segments = opened.as_open_segments();
    let searcher = IndexSearcher::new(&segments, &norms).map_err(ShardError::engine)?;
    // A nested object's document carries its root's `_id` term, and a stock
    // writer gives it the root's sequence number too: only a document with
    // a primary term is a root (`Queries.newNonNestedFilter`).
    let mut lookup = non_nested();
    let id = TermInSetQuery::new("_id", vec![term]); // ALLOC: one lookup term.
    lookup.filter.push(Clause::TermInSet(id)); // ALLOC: the second of two clauses.
    // Of several live roots of an id, which a sound commit never holds, the
    // lowest sequence number answers, as `_explain` picks.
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
    let doc = hit.doc.saturating_sub(segment.doc_base);
    let meta = |field: &str| first(segment, field, doc).map_err(ShardError::engine);
    let Some(seq_no) = meta("_seq_no")? else {
        return Ok(None);
    };
    let version = meta("_version")?.unwrap_or(1);
    let primary_term = meta("_primary_term")?.unwrap_or(1);
    let mut stored = Stored {
        source_field: number_of(segment, "_source"),
        routing_field: number_of(segment, "_routing"),
        // ALLOC: none until the document's fields are read.
        source: Vec::new(),
        routing: None,
    };
    let _ = segment
        .visit_source_document(doc, &mut stored)
        .map_err(|e| ShardError::engine(std::io::Error::other(e)))?;
    if stored.source.is_empty() {
        return Ok(None);
    }
    Ok(Some(PublishedDoc {
        version,
        seq_no,
        primary_term,
        source: stored.source,
        routing: stored.routing,
    }))
}

fn number_of(segment: &lucene_search::directory_reader::SegmentReader, name: &str) -> Option<i32> {
    segment.field_infos().field_by_name(name).map(|f| f.number)
}

/// Copies one document's `_source` and `_routing`.
struct Stored {
    source_field: Option<i32>,
    routing_field: Option<i32>,
    source: Vec<u8>,
    routing: Option<String>,
}

impl StoredFieldVisitor for Stored {
    fn needs_field(&mut self, number: i32) -> lucene_codecs::stored_fields::Result<VisitStatus> {
        let wanted = Some(number) == self.source_field || Some(number) == self.routing_field;
        Ok(if wanted {
            VisitStatus::Yes
        } else {
            VisitStatus::No
        })
    }

    fn string_field(
        &mut self,
        number: i32,
        value: &str,
    ) -> lucene_codecs::stored_fields::Result<()> {
        if Some(number) == self.routing_field {
            // ALLOC: the routing value, one a get; bounded by the request it was written under.
            self.routing = Some(value.to_owned());
        }
        Ok(())
    }

    fn binary_field(
        &mut self,
        number: i32,
        value: &[u8],
    ) -> lucene_codecs::stored_fields::Result<()> {
        if Some(number) == self.source_field {
            // ALLOC: the document's source, one a get; bounded by the body it was indexed under.
            self.source = value.to_vec();
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "published_get_tests.rs"]
mod tests;
