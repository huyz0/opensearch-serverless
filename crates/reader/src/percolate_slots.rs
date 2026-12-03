//! `_percolator_document_slot`, as `PercolatorMatchedSlotSubFetchPhase`
//! (modules/percolator, OpenSearch 3.10.0) writes it: each hit a
//! `percolate` query matches carries, in `fields`, the given documents its
//! stored query matches, by their place in the request.
//!
//! Which hits a percolate matched is known from its matches. With one given
//! document the slot is 0. With several, the hit's stored query is run again
//! over the given documents, as Java's fetch phase runs it, and every root
//! it matches is kept.

use std::collections::HashMap;
use std::io::{self, Write};
use std::sync::Arc;

use lucene_search::extended_query::ExtendedQuery;
use lucene_search::field_norms::FieldNorms;
use lucene_search::index_searcher::IndexSearcher;
use lucene_search::{BooleanQuery, Clause};
use oss_blob::BlobStore;

use crate::OpenShard;
use crate::dsl::Query;
use crate::dsl::queries::nested_build::{non_nested, skip_nested};
use crate::dsl::queries::percolate::Percolate;
use crate::failure::Failure;
use crate::fetch::docvalue_fields::{HitField, ValueKind};
use crate::lucene_query::QueryContext;
use crate::overlay::Overlay;
use crate::search::{Hits, ShardError};
use crate::search_query_fields::scored_fields;

/// `FIELD_NAME_PREFIX`.
const FIELD: &str = "_percolator_document_slot";

/// The bytes the slots of one hit hold, beyond its slots: its entry (its
/// document and the list) and its place in the list of matched hits.
pub(crate) const BYTES_A_HIT: usize = std::mem::size_of::<(i32, Vec<u32>)>() + 4;

const _: () = assert!(BYTES_A_HIT >= std::mem::size_of::<(i32, Vec<u32>)>() + 4);

/// The slots each hit of one `percolate` query matches.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Slots {
    /// Global document and its slots, ascending by document.
    by_doc: Vec<(i32, Vec<u32>)>,
}

impl Slots {
    /// The slots of global document `doc`, if the percolate matched it.
    pub fn of(&self, doc: i32) -> Option<&[u32]> {
        self.by_doc
            .binary_search_by_key(&doc, |(d, _)| *d)
            .ok()
            .and_then(|at| self.by_doc.get(at))
            .map(|(_, slots)| slots.as_slice())
    }
}

/// Writes `"<name>":[<slot>,...]`.
pub fn write(out: &mut dyn Write, name: &str, slots: &[u32]) -> io::Result<()> {
    oss_rest::write_json_str(out, name)?;
    out.write_all(b":[")?;
    for (n, slot) in slots.iter().enumerate() {
        if n > 0 {
            out.write_all(b",")?;
        }
        write!(out, "{slot}")?;
    }
    out.write_all(b"]")
}

/// The name of `node`'s field: bare when the search has one percolate, and
/// suffixed with its `name` (the field's by default) when it has several.
pub(crate) fn field_name(node: &Percolate, single: bool) -> String {
    if single {
        // ALLOC: one name a percolate query.
        return FIELD.to_owned();
    }
    // ALLOC: one name a percolate query.
    format!("{FIELD}_{}", node.name.as_deref().unwrap_or(&node.field))
}

/// Adds a slot field to `hits` for each percolate of `query` that matched
/// one of them.
pub(crate) fn attach<S: BlobStore + 'static>(
    shard: &OpenShard<S>,
    query: Option<&Query>,
    cx: &QueryContext<'_>,
    hits: &mut Hits,
) -> Result<(), ShardError> {
    let (Some(query), Some(answers)) = (query, cx.knn) else {
        return Ok(());
    };
    let nodes = crate::percolate::fetched(query);
    let single = nodes.len() == 1;
    for node in nodes {
        let addr = std::ptr::from_ref(node).addr();
        let Some(Clause::Extended(answer)) = answers.answer_ref(addr) else {
            continue;
        };
        let ExtendedQuery::DocAndScore(matched) = answer.as_ref() else {
            continue;
        };
        let mut docs: Vec<i32> = hits
            .hits
            .iter()
            .map(|h| h.doc)
            .filter(|d| matched.docs.binary_search(d).is_ok())
            // ALLOC: one entry a hit of the page.
            .collect();
        if docs.is_empty() {
            continue;
        }
        docs.sort_unstable();
        docs.dedup();
        let by_doc = if node.documents.len() == 1 {
            // ALLOC: one slot a matched hit.
            docs.into_iter().map(|d| (d, vec![0])).collect()
        } else {
            let overlay = answers
                .overlay(addr)
                .ok_or_else(|| ShardError::engine("a percolate's documents were not kept"))?;
            rerun(shard, node, overlay, cx, &docs).map_err(ShardError::bad_request)?
        };
        add(hits, field_name(node, single), by_doc);
    }
    Ok(())
}

/// Adds the field `name` with `by_doc` to `hits`; a field of that name
/// already there takes the new slots of the hits they cover, as
/// `setDocumentField` replaces a hit's field.
fn add(hits: &mut Hits, name: String, by_doc: Vec<(i32, Vec<u32>)>) {
    let earlier = hits
        .fields
        .iter_mut()
        .find(|f| f.kind == ValueKind::PercolatorSlots && f.name == name)
        .and_then(|f| f.slots.as_mut());
    if let Some(earlier) = earlier {
        let merged = Arc::make_mut(earlier);
        for (doc, slots) in by_doc {
            match merged.by_doc.binary_search_by_key(&doc, |(d, _)| *d) {
                Ok(at) => {
                    if let Some(entry) = merged.by_doc.get_mut(at) {
                        entry.1 = slots;
                    }
                }
                Err(at) => merged.by_doc.insert(at, (doc, slots)),
            }
        }
        return;
    }
    hits.fields.push(HitField {
        name,
        kind: ValueKind::PercolatorSlots,
        times: 1,
        script: None,
        source: None,
        ltr: None,
        // ALLOC: one box a percolate query.
        slots: Some(Arc::new(Slots { by_doc })),
    });
}

/// Runs the stored query of each of `docs` over `node`'s given documents,
/// indexed in `overlay`, and keeps the roots it matches, as Java's fetch
/// phase does.
fn rerun<S: BlobStore + 'static>(
    shard: &OpenShard<S>,
    node: &Percolate,
    overlay: &Overlay,
    cx: &QueryContext<'_>,
    docs: &[i32],
) -> Result<Vec<(i32, Vec<u32>)>, Failure> {
    prefetch(shard, docs)?;
    let stored_cx = crate::percolate::stored_context(shard, overlay, cx);
    let roots = if cx.mapping.has_nested() {
        Some(matching(overlay, non_nested())?)
    } else {
        None
    };
    // ALLOC: one entry a matched hit, at most the page.
    let mut out = Vec::with_capacity(docs.len());
    for &doc in docs {
        let Some(built) = crate::percolate::stored_query(shard, doc, node, &stored_cx)? else {
            continue;
        };
        let found = matching(overlay, skip_nested(built, cx.mapping))?;
        // ALLOC: one slot a matched given document, at most the given documents.
        let mut slots = Vec::with_capacity(found.len());
        slots.extend(
            found
                .iter()
                .filter_map(|d| match &roots {
                    Some(roots) => roots.binary_search(d).ok(),
                    None => usize::try_from(*d).ok(),
                })
                .filter_map(|slot| u32::try_from(slot).ok()),
        );
        if !slots.is_empty() {
            out.push((doc, slots));
        }
    }
    Ok(out)
}

/// The stored fields of `docs` (global, ascending), asked for together a
/// segment, as the fetch phase asks: the candidates' read has usually
/// brought them already, and otherwise this is one round, not one a hit.
fn prefetch<S: BlobStore + 'static>(shard: &OpenShard<S>, docs: &[i32]) -> Result<(), Failure> {
    for reader in shard
        .reader
        .segment_readers()
        .iter()
        .filter(|r| r.max_doc > 0)
    {
        let end = reader.doc_base.saturating_add(reader.max_doc);
        let local: Vec<i32> = docs
            .iter()
            .filter(|d| (reader.doc_base..end).contains(*d))
            .map(|d| d.saturating_sub(reader.doc_base))
            // ALLOC: one entry a matched hit of the segment, at most the page.
            .collect();
        if !local.is_empty() {
            reader
                .prefetch_stored_documents(&local)
                .map_err(crate::percolate::engine)?;
        }
    }
    Ok(())
}

/// The documents of `overlay` that `query` matches, ascending.
fn matching(overlay: &Overlay, query: BooleanQuery) -> Result<Vec<i32>, Failure> {
    let Some(reader) = overlay.reader() else {
        // ALLOC: none; an empty list.
        return Ok(Vec::new());
    };
    let fields = scored_fields(&query);
    let owned = reader
        .field_norms_by_field(&fields)
        .map_err(crate::percolate::engine)?;
    // ALLOC: one entry a segment, one segment.
    let norms: Vec<Option<&HashMap<String, FieldNorms<'_>>>> = owned.iter().map(Some).collect();
    let mut opened = reader.open_segments().map_err(crate::percolate::engine)?;
    // The segment is in memory: its points cost nothing to open.
    opened.open_points().map_err(crate::percolate::engine)?;
    let segments = opened.as_open_segments();
    let searcher = IndexSearcher::new(&segments, &norms).map_err(crate::percolate::engine)?;
    let max = segments
        .iter()
        .filter_map(|s| s.max_doc)
        .fold(1_usize, |n, m| n.max(usize::try_from(m).unwrap_or(0)));
    let top = searcher
        .search(&query, max)
        .map_err(crate::percolate::engine)?;
    // ALLOC: one entry a matched given document, at most the given documents.
    let mut docs: Vec<i32> = top.score_docs.iter().map(|d| d.doc).collect();
    docs.sort_unstable();
    Ok(docs)
}

#[cfg(test)]
#[path = "percolate_slots_tests.rs"]
mod tests;
