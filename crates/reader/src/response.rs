//! A search's response body, written as hits are fetched: the fetch phase.
//!
//! Ported from `SearchResponse#innerToXContent`, `SearchHits#toXContent`
//! and `SearchHit#toInnerXContent` (server/src/main/java/org/opensearch/search/),
//! with each hit's `_id` and `_source` read from its stored fields as
//! `FetchPhase` reads them and the id decoded by `Uid.decodeId`
//! (server/src/main/java/org/opensearch/index/mapper/Uid.java), at OpenSearch
//! 3.10.0. One hit's stored fields are held at a time, in a buffer reused
//! for the next; the body goes to the writer as it is made. A JSON
//! `_source` is copied as stored, as OpenSearch copies a source whose type
//! is the response's.

use std::io::{self, Write};

use lucene_codecs::stored_fields::{StoredFieldVisitor, VisitStatus};
use oss_blob::BlobStore;
use oss_rest::write_json_str;

use crate::OpenShard;
use crate::aggs::metric::{Value, write_aggregations_piped};
use crate::fetch::docvalue_fields::{self, HitField};
use crate::fetch::highlight::{self, Highlighters, Plan};
use crate::fetch::hit_meta::{self, HitMeta};
use crate::fetch::source_filter::SourceFilter;
use crate::fetch::{explain, source_fields, source_filter};
use crate::hits_total;
use crate::search::{Hit, Hits};
use lucene_search::Explanation;

/// A hit's `_id` and `_source`, copied out of its stored fields into buffers
/// that grow only by what `reserve` grants first.
struct Stored<'a> {
    id_field: Option<i32>,
    source_field: Option<i32>,
    ignored_field: Option<i32>,
    /// The fields the hit's document could not index, read from `_ignored`.
    ignored: Vec<String>,
    id: Vec<u8>,
    source: Vec<u8>,
    reserve: &'a mut dyn FnMut(usize) -> io::Result<()>,
    refused: Option<io::Error>,
}

impl<'a> Stored<'a> {
    fn new(reserve: &'a mut dyn FnMut(usize) -> io::Result<()>) -> Self {
        Self {
            id_field: None,
            source_field: None,
            ignored_field: None,
            // ALLOC: none until a document names an ignored field.
            ignored: Vec::new(),
            // ALLOC: none until a field is copied, and then what `reserve`
            // granted.
            id: Vec::new(),
            // ALLOC: as above.
            source: Vec::new(),
            reserve,
            refused: None,
        }
    }
}

impl StoredFieldVisitor for Stored<'_> {
    fn needs_field(
        &mut self,
        field_number: i32,
    ) -> lucene_codecs::stored_fields::Result<VisitStatus> {
        let wanted = Some(field_number) == self.id_field
            || Some(field_number) == self.source_field
            || Some(field_number) == self.ignored_field;
        Ok(if wanted {
            VisitStatus::Yes
        } else {
            VisitStatus::No
        })
    }

    fn string_field(
        &mut self,
        field_number: i32,
        value: &str,
    ) -> lucene_codecs::stored_fields::Result<()> {
        if Some(field_number) == self.ignored_field {
            // ALLOC: one name an ignored field of the document, bounded by its stored fields.
            self.ignored.push(value.to_owned());
        }
        Ok(())
    }

    fn binary_field(
        &mut self,
        field_number: i32,
        value: &[u8],
    ) -> lucene_codecs::stored_fields::Result<()> {
        let into = if Some(field_number) == self.id_field {
            &mut self.id
        } else {
            &mut self.source
        };
        into.clear();
        if let Some(more) = value.len().checked_sub(into.capacity()).filter(|n| *n > 0) {
            if let Err(e) = (self.reserve)(more) {
                self.refused = Some(e);
                return Ok(());
            }
            // ALLOC: the field's bytes, reserved just above.
            into.reserve_exact(value.len());
        }
        into.extend_from_slice(value);
        Ok(())
    }
}

/// `,"_ignored":[...]`: the fields a document could not index.
/// The stored `_source` of document `doc` (numbered across the shard) of
/// `shard`; none when it stores none.
pub(crate) fn stored_source<S: BlobStore + 'static>(
    shard: &OpenShard<S>,
    doc: i32,
) -> io::Result<Option<Vec<u8>>> {
    let readers = shard.reader.segment_readers();
    let segment = readers
        .iter()
        .rev()
        .find(|r| r.doc_base <= doc)
        .ok_or_else(|| io::Error::other("a hit outside every segment"))?;
    // The one source is bounded by the body it was indexed under.
    let mut grant = |_: usize| Ok(());
    let mut stored = Stored::new(&mut grant);
    stored.source_field = segment
        .field_infos()
        .field_by_name("_source")
        .map(|f| f.number);
    segment
        .visit_source_document(doc.saturating_sub(segment.doc_base), &mut stored)
        .map_err(io::Error::other)?;
    Ok((!stored.source.is_empty()).then_some(stored.source))
}

fn write_ignored(out: &mut dyn Write, ignored: &[String]) -> io::Result<()> {
    if ignored.is_empty() {
        return Ok(());
    }
    out.write_all(b",\"_ignored\":[")?;
    for (i, name) in ignored.iter().enumerate() {
        if i > 0 {
            out.write_all(b",")?;
        }
        write_json_str(out, name)?;
    }
    out.write_all(b"]")
}

/// Writes the response for `hits` of `shard` of index `index`, fetching
/// each hit's stored fields in turn. The buffers holding a hit's `_id` and
/// `_source` grow to the largest in the window, and only by what `reserve`
/// grants; a refusal ends the response with an error.
pub fn write_response<S: BlobStore + 'static>(
    out: &mut dyn Write,
    shard: &OpenShard<S>,
    index: &str,
    node_id: &str,
    hits: &Hits,
    took_ms: u64,
    reserve: &mut dyn FnMut(usize) -> io::Result<()>,
) -> io::Result<()> {
    write_response_with(out, shard, index, node_id, hits, took_ms, None, reserve)
}

/// [`write_response`] for a search of a point in time or a scroll, whose
/// response names first, under `id`'s key, the view or the scroll to go on
/// with: `("pit_id", id)` or `("_scroll_id", id)`.
#[allow(clippy::too_many_arguments)]
pub fn write_response_with<S: BlobStore + 'static>(
    out: &mut dyn Write,
    shard: &OpenShard<S>,
    index: &str,
    node_id: &str,
    hits: &Hits,
    took_ms: u64,
    id: Option<(&str, &str)>,
    reserve: &mut dyn FnMut(usize) -> io::Result<()>,
) -> io::Result<()> {
    hits_total::scoped(hits.total_as_int, || {
        write_scoped(out, shard, index, node_id, hits, took_ms, id, reserve)
    })
}

/// [`write_response_with`] inside the scope of its totals.
#[allow(clippy::too_many_arguments)]
fn write_scoped<S: BlobStore + 'static>(
    out: &mut dyn Write,
    shard: &OpenShard<S>,
    index: &str,
    node_id: &str,
    hits: &Hits,
    took_ms: u64,
    id: Option<(&str, &str)>,
    reserve: &mut dyn FnMut(usize) -> io::Result<()>,
) -> io::Result<()> {
    out.write_all(b"{")?;
    if let Some((key, id)) = id {
        write_json_str(out, key)?;
        out.write_all(b":")?;
        write_json_str(out, id)?;
        out.write_all(b",")?;
    }
    write!(out, "\"took\":{took_ms},\"timed_out\":false")?;
    if let Some(early) = hits.terminated_early {
        write!(out, ",\"terminated_early\":{early}")?;
    }
    write!(
        out,
        ",\"_shards\":{{\"total\":1,\"successful\":1,\
         \"skipped\":0,\"failed\":0}},\"hits\":{{"
    )?;
    if hits.tracked && hits.total_as_int {
        write!(out, "\"total\":{},", hits.total)?;
    } else if hits.tracked {
        write!(
            out,
            "\"total\":{{\"value\":{},\"relation\":\"{}\"}},",
            hits.total,
            if hits.exact { "eq" } else { "gte" }
        )?;
    }
    out.write_all(b"\"max_score\":")?;
    write_score(out, hits.max_score)?;
    out.write_all(b",\"hits\":[")?;
    // ALLOC: one entry the hits, each `top_hits` and each collapse group search, bounded by the request's.
    let mut lists: Vec<&[Hit]> = vec![&hits.hits];
    lists.extend(hits.aggregations.iter().filter_map(|p| match &p.value {
        Value::TopHits(top) => Some(top.hits.as_slice()),
        _ => None,
    }));
    // A collapse group's inner hits are fetched with the group's hit.
    lists.extend(
        hits.inner
            .iter()
            .flat_map(|p| &p.expanded)
            .map(|g| g.hits.as_slice()),
    );
    // A `top_hits` under a bucket is fetched and written before the list
    // of hits, through its own prefetch.
    let nested = selected::render_nested(shard, index, node_id, &hits.aggregations, reserve)?;
    let aggregations: &[crate::aggs::metric::Partial] =
        nested.as_deref().unwrap_or(&hits.aggregations);
    prefetch(shard, &lists)?;
    let mut fetch = Fetch {
        stored: Stored::new(reserve),
        scratch: 0,
    };
    write_hit_list(out, shard, index, node_id, &hits.view(), &mut fetch)?;
    out.write_all(b"]}")?;
    crate::aggs::metric::meta::scoped(&hits.metas, || {
        write_aggregations_piped(
            out,
            aggregations,
            &hits.pipelines,
            hits.typed_keys,
            &mut |out, _, top| {
                out.write_all(b"\"hits\":{")?;
                hits_total::write_exact(out, top.total)?;
                out.write_all(b"\"max_score\":")?;
                write_score(out, top.max_score)?;
                out.write_all(b",\"hits\":[")?;
                write_hit_list(out, shard, index, node_id, &top.view(), &mut fetch)?;
                out.write_all(b"]}")
            },
        )
    })?;
    crate::suggest_reduce::write(out, &hits.suggest, hits.typed_keys)?;
    out.write_all(b"}")
}

/// `StoredFields.prefetch` of the fetch phase: every hit's chunk of stored
/// fields, of every list the response writes, is announced a segment at a
/// time, so the chunks a cold segment must read arrive as one batch rather
/// than one a hit or one a list.
fn prefetch<S: BlobStore + 'static>(shard: &OpenShard<S>, lists: &[&[Hit]]) -> io::Result<()> {
    let readers = shard.reader.segment_readers();
    // ALLOC: one list a segment and one doc id a hit, at most the result
    // window and the `top_hits` windows.
    let mut announced: Vec<Vec<i32>> = vec![Vec::new(); readers.len()];
    for hit in lists.iter().flat_map(|list| list.iter()) {
        if let Some(at) = readers.iter().rposition(|r| r.doc_base <= hit.doc)
            && let (Some(docs), Some(r)) = (announced.get_mut(at), readers.get(at))
        {
            docs.push(hit.doc.saturating_sub(r.doc_base));
        }
    }
    for (segment, docs) in readers.iter().zip(&mut announced) {
        // A document in several lists is announced once.
        docs.sort_unstable();
        docs.dedup();
        if !docs.is_empty() {
            segment
                .prefetch_stored_documents(docs)
                .map_err(io::Error::other)?;
        }
    }
    Ok(())
}

/// What one list of hits is written from: the hits and how each is shown.
pub(crate) struct HitView<'a> {
    pub hits: &'a [Hit],
    pub source: &'a SourceFilter,
    pub fields: &'a [HitField],
    pub explanations: &'a [Explanation],
    /// The named queries each hit matches, when the query names any.
    pub matched: &'a [Vec<(String, f32)>],
    /// Whether `matched` is written as an object of name to score.
    pub named_scores: bool,
    pub highlight: Option<&'a Plan>,
    pub meta: HitMeta,
    /// The nested inner hits of the hits, by parent document.
    pub inner: &'a [crate::search_inner_hits::ParentInner],
}

impl Hits {
    /// What the response writes the hits from.
    pub(crate) fn view(&self) -> HitView<'_> {
        HitView {
            hits: &self.hits,
            source: &self.source,
            fields: &self.fields,
            explanations: &self.explanations,
            matched: &self.matched,
            named_scores: self.named_scores,
            highlight: self.highlight.as_ref(),
            meta: self.meta,
            inner: &self.inner,
        }
    }
}

/// The buffers every list of a response's hits is fetched through: one
/// hit's stored fields at a time, and the scratch filtering and
/// highlighting hold, reserved up to the most any hit has needed.
struct Fetch<'a> {
    stored: Stored<'a>,
    scratch: usize,
}

/// Writes the hits of `view`, comma separated, fetching each hit's stored
/// fields in turn.
fn write_hit_list<S: BlobStore + 'static>(
    out: &mut dyn Write,
    shard: &OpenShard<S>,
    index: &str,
    node_id: &str,
    view: &HitView<'_>,
    fetch: &mut Fetch<'_>,
) -> io::Result<()> {
    let readers = shard.reader.segment_readers();
    let explained = view.explanations.len() == view.hits.len() && !view.hits.is_empty();
    let mut highlighters = view.highlight.map(Highlighters::new).transpose()?;
    for (i, hit) in view.hits.iter().enumerate() {
        if i > 0 {
            out.write_all(b",")?;
        }
        let Fetch { stored, scratch } = &mut *fetch;
        let segment = readers
            .iter()
            .rev()
            .find(|r| r.doc_base <= hit.doc)
            .ok_or_else(|| io::Error::other("a hit outside every segment"))?;
        let infos = segment.field_infos();
        stored.id_field = infos.field_by_name("_id").map(|f| f.number);
        stored.source_field = infos.field_by_name("_source").map(|f| f.number);
        stored.ignored_field = infos.field_by_name("_ignored").map(|f| f.number);
        stored.id.clear();
        stored.source.clear();
        stored.ignored.clear();
        segment
            .visit_source_document(hit.doc.saturating_sub(segment.doc_base), stored)
            .map_err(io::Error::other)?;
        if let Some(e) = stored.refused.take() {
            return Err(e);
        }
        out.write_all(b"{")?;
        if explained {
            write!(out, "\"_shard\":\"[{index}][{}]\",\"_node\":", shard.shard)?;
            write_json_str(out, node_id)?;
            out.write_all(b",")?;
        }
        out.write_all(b"\"_index\":")?;
        write_json_str(out, index)?;
        if !view.source.no_id {
            out.write_all(b",\"_id\":")?;
            write_id(out, &stored.id)?;
        }
        hit_meta::write_meta(
            out,
            view.meta,
            segment,
            hit.doc.saturating_sub(segment.doc_base),
        )?;
        out.write_all(b",\"_score\":")?;
        write_score(out, hit.score)?;
        write_ignored(out, &stored.ignored)?;
        if !view.source.skip && stored.source_field.is_some() && !stored.source.is_empty() {
            if stored.source.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
                return Err(io::Error::other("a _source that is not JSON"));
            }
            out.write_all(b",\"_source\":")?;
            if view.source.is_whole() {
                out.write_all(&stored.source)?;
            } else {
                let need = source_filter::scratch_bytes(stored.source.len());
                if let Some(more) = need.checked_sub(*scratch).filter(|n| *n > 0) {
                    (stored.reserve)(more)?;
                    *scratch = need;
                }
                source_filter::write_filtered(out, view.source, &stored.source)?;
            }
        }
        let local = (segment, hit.doc.saturating_sub(segment.doc_base));
        let mut opened = false;
        docvalue_fields::write_fields(out, view.fields, local, &mut opened)?;
        if view.fields.iter().any(|f| f.source.is_some()) {
            let need = source_filter::scratch_bytes(stored.source.len());
            if let Some(more) = need.checked_sub(*scratch).filter(|n| *n > 0) {
                (stored.reserve)(more)?;
                *scratch = need;
            }
            source_fields::write_fields(out, view.fields, &stored.source, &mut opened)?;
        }
        docvalue_fields::close_fields(out, opened)?;
        if let (Some(h), Some(plan)) = (highlighters.as_mut(), view.highlight) {
            let need = highlight::scratch_for(stored.source.len(), plan);
            if need > *scratch {
                (stored.reserve)(need.saturating_sub(*scratch))?;
                *scratch = need;
            }
            let at = (shard, view.fields, hit.doc);
            crate::percolate_highlight::write(
                out,
                h,
                plan,
                at,
                &stored.source,
                stored.reserve,
                scratch,
            )?;
        }
        write_sort(out, &hit.sort)?;
        if let Some(m) = view.matched.get(i).filter(|m| !m.is_empty()) {
            values::write_matched(out, m, view.named_scores)?;
        }
        if let Some(e) = view.explanations.get(i) {
            explain::write_explanation(out, e)?;
        }
        if let Some(p) = view.inner.iter().find(|p| p.doc == hit.doc) {
            if !p.results.is_empty() {
                inner::write_inner_hits(
                    out,
                    p,
                    (index, &stored.id, &stored.source),
                    (scratch, view.named_scores),
                    &mut *stored.reserve,
                )?;
            }
            if !p.expanded.is_empty() {
                inner::write_expanded(out, (shard, index, node_id), &p.expanded, fetch)?;
            }
        }
        out.write_all(b"}")?;
    }
    Ok(())
}

#[path = "response_inner.rs"]
mod inner;
#[path = "response_selected.rs"]
mod selected;
#[path = "response_values.rs"]
mod values;

pub use selected::{Row, fetch_rows, render_selected_hits, render_selected_result_hits};
pub use values::{write_id, write_java_float};
use values::{write_score, write_sort};

#[cfg(test)]
#[path = "response_hits_tests.rs"]
mod hits_tests;

#[cfg(test)]
#[path = "response_selected_tests.rs"]
mod selected_tests;

#[cfg(test)]
#[path = "response_tests.rs"]
mod tests;
