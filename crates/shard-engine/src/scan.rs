//! A pass over a commit's live root documents, for a migration's copy
//! (ADR 0220): each one's `_id`, `_routing`, `_source` and `_seq_no`.
//! Nested children (no `_primary_term`) and deleted documents are left
//! out; the reader is the caller's, so the pass holds no shard lock.

use lucene_codecs::stored_fields::{StoredFieldVisitor, VisitStatus};
use lucene_search::directory_reader::{DirectoryReader, SegmentReader};
use lucene_search::reader::LeafReader;

use lucene_store::Directory;
use oss_doc::lucene::decode_id;

/// The engine's soft-deletes field (`Lucene.SOFT_DELETES_FIELD`).
const SOFT_DELETES: &str = "__soft_deletes";

/// One live root document of a commit.
#[derive(Clone, Copy, Debug)]
pub struct Scanned<'a> {
    /// `_id`.
    pub id: &'a str,
    /// `_routing`, when it was indexed with one.
    pub routing: Option<&'a str>,
    /// The stored `_source`.
    pub source: &'a [u8],
    /// `_seq_no`.
    pub seq_no: i64,
}

fn fail(e: &dyn std::fmt::Display) -> String {
    // ALLOC: error path; one message.
    e.to_string()
}

/// Copies one document's `_id`, `_routing` and `_source`.
#[derive(Default)]
struct Fields {
    id_field: Option<i32>,
    routing_field: Option<i32>,
    source_field: Option<i32>,
    id: Vec<u8>,
    routing: Option<String>,
    source: Vec<u8>,
}

impl StoredFieldVisitor for Fields {
    fn needs_field(&mut self, number: i32) -> lucene_codecs::stored_fields::Result<VisitStatus> {
        let wanted = [self.id_field, self.routing_field, self.source_field];
        Ok(if wanted.contains(&Some(number)) {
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
            // ALLOC: one routing value a document, bounded by the write it came from.
            self.routing = Some(value.to_owned());
        }
        Ok(())
    }

    fn binary_field(
        &mut self,
        number: i32,
        value: &[u8],
    ) -> lucene_codecs::stored_fields::Result<()> {
        if Some(number) == self.id_field {
            self.id.clear();
            self.id.extend_from_slice(value);
        } else if Some(number) == self.source_field {
            self.source.clear();
            self.source.extend_from_slice(value);
        }
        Ok(())
    }
}

/// Hands every live root document of the commit in `dir` to `each`,
/// segment by segment in document order; the count handed. Replaced and
/// deleted documents are left out as the engine's reader leaves them (its
/// soft deletes), so a delete's tombstone is never handed.
///
/// # Errors
///
/// A commit or segment that does not read, a document with no `_id`,
/// `_source` or `_seq_no`, or `each` refusing one: the pass stops there.
pub fn scan_live(
    dir: &dyn Directory,
    mut each: impl FnMut(Scanned<'_>) -> Result<(), String>,
) -> Result<u64, String> {
    let reader = DirectoryReader::open(dir)
        .and_then(|r| r.soft_deletes_wrapper(SOFT_DELETES))
        .map_err(|e| fail(&e))?;
    let mut handed = 0u64;
    // ALLOC: two buffers reused for every document; each holds one document's id or source.
    let mut fields = Fields::default();
    for segment in reader.segment_readers() {
        handed = handed.saturating_add(scan_segment(segment, &mut fields, &mut each)?);
    }
    Ok(handed)
}

fn scan_segment(
    segment: &SegmentReader,
    fields: &mut Fields,
    each: &mut impl FnMut(Scanned<'_>) -> Result<(), String>,
) -> Result<u64, String> {
    let infos = segment.field_infos();
    fields.id_field = infos.field_by_name("_id").map(|f| f.number);
    fields.routing_field = infos.field_by_name("_routing").map(|f| f.number);
    fields.source_field = infos.field_by_name("_source").map(|f| f.number);
    let Some(mut seq) = segment
        .numeric_doc_values("_seq_no")
        .map_err(|e| fail(&e))?
    else {
        return Ok(0);
    };
    let Some(mut root) = segment
        .numeric_doc_values("_primary_term")
        .map_err(|e| fail(&e))?
    else {
        return Ok(0);
    };
    let live = segment.live_docs();
    let mut handed = 0u64;
    for doc in 0..segment.max_doc {
        if live.is_some_and(|bits| !bits.get_doc(doc)) {
            continue;
        }
        // A nested child carries no primary term: only its root is copied.
        if !root.advance_exact(doc).map_err(|e| fail(&e))? {
            continue;
        }
        if !seq.advance_exact(doc).map_err(|e| fail(&e))? {
            // ALLOC: error path; one message.
            return Err(format!("document {doc} has no _seq_no"));
        }
        fields.id.clear();
        fields.source.clear();
        fields.routing = None;
        segment
            .visit_source_document(doc, fields)
            .map_err(|e| fail(&e))?;
        // ALLOC: one id a live document, dropped before the next.
        let id = decode_id(&fields.id)
            // ALLOC: error path; one message.
            .ok_or_else(|| format!("document {doc} has no readable _id"))?;
        if fields.source.is_empty() {
            // ALLOC: error path; one message.
            return Err(format!("document [{id}] has no stored _source"));
        }
        each(Scanned {
            id: &id,
            routing: fields.routing.as_deref(),
            source: &fields.source,
            seq_no: seq.long_value(),
        })?;
        handed = handed.saturating_add(1);
    }
    Ok(handed)
}

/// Hands `each` the `_seq_no` of every operation the commit in `dir` holds
/// above `above`: documents, tombstones and no-ops alike, soft-deleted or
/// not (`restoreVersionMapAndCheckpointTracker`). Nested children carry no
/// primary term and are not operations of their own.
///
/// # Errors
///
/// A commit or segment that does not read.
pub fn seq_nos_above(
    dir: &dyn Directory,
    above: i64,
    mut each: impl FnMut(i64),
) -> Result<(), String> {
    let reader = DirectoryReader::open(dir).map_err(|e| fail(&e))?;
    for segment in reader.segment_readers() {
        let (Some(mut seq), Some(mut root)) = (
            segment
                .numeric_doc_values("_seq_no")
                .map_err(|e| fail(&e))?,
            segment
                .numeric_doc_values("_primary_term")
                .map_err(|e| fail(&e))?,
        ) else {
            continue;
        };
        let live = segment.live_docs();
        for doc in 0..segment.max_doc {
            if live.is_some_and(|bits| !bits.get_doc(doc)) {
                continue;
            }
            if root.advance_exact(doc).map_err(|e| fail(&e))?
                && seq.advance_exact(doc).map_err(|e| fail(&e))?
                && seq.long_value() > above
            {
                each(seq.long_value());
            }
        }
    }
    Ok(())
}
