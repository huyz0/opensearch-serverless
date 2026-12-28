//! A page of a shard's live root documents in `_id` order: what a
//! migration's sweep reads from its target to find documents its source no
//! longer holds. Pages follow the `_id` terms, so a refresh between two
//! pages neither repeats nor skips an id that stayed live.

use lucene_codecs::blocktree::SeekStatus;
use lucene_codecs::stored_fields::{StoredFieldVisitor, VisitStatus};
use lucene_search::directory_reader::{DirectoryReader, SegmentReader};
use lucene_search::reader::{LeafReader, NO_MORE_DOCS, PostingsFlags};

/// One live root document of a page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveId {
    /// The `_id` term, as indexed (`Uid.encodeId`).
    pub uid: Vec<u8>,
    /// The custom `_routing` it was indexed with, if any.
    pub routing: Option<String>,
    /// Its `_version`.
    pub version: i64,
}

/// The field only a root document has.
const ROOT_MARK: &str = "_primary_term";

fn fail(e: &dyn std::fmt::Display) -> String {
    // ALLOC: error path; one message.
    e.to_string()
}

/// Copies `_routing` alone.
struct Routing {
    field: Option<i32>,
    value: Option<String>,
}

impl StoredFieldVisitor for Routing {
    fn needs_field(&mut self, number: i32) -> lucene_codecs::stored_fields::Result<VisitStatus> {
        Ok(if Some(number) == self.field {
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
        if Some(number) == self.field {
            // ALLOC: one routing value a document, bounded by the write it came from.
            self.value = Some(value.to_owned());
        }
        Ok(())
    }
}

/// The live root document of the `_id` term the enum is on, if any.
fn live_root(
    segment: &SegmentReader,
    te: &mut dyn lucene_search::reader::TermsEnum,
) -> Result<Option<i32>, String> {
    let mut postings = te.postings(PostingsFlags::None).map_err(|e| fail(&e))?;
    let live = segment.live_docs();
    let mut roots = segment
        .numeric_doc_values(ROOT_MARK)
        .map_err(|e| fail(&e))?;
    loop {
        let doc = postings.next_doc().map_err(|e| fail(&e))?;
        if doc == NO_MORE_DOCS {
            return Ok(None);
        }
        if !live.is_none_or(|bits| bits.get_doc(doc)) {
            continue;
        }
        let root = match roots.as_mut() {
            Some(values) => values.advance_exact(doc).map_err(|e| fail(&e))?,
            None => false,
        };
        if root {
            return Ok(Some(doc));
        }
    }
}

/// At most `max` live root documents of `reader` whose `_id` term sorts
/// after `after` (from the first without it), in `_id` order.
///
/// # Errors
///
/// A segment that does not read.
pub fn live_ids_after(
    reader: &DirectoryReader,
    after: Option<&[u8]>,
    max: usize,
) -> Result<Vec<LiveId>, String> {
    // ALLOC: at most twice `max` candidates: the page so far and one segment's.
    let mut found: Vec<(Vec<u8>, usize, i32)> = Vec::new();
    for (at, segment) in reader.segment_readers().iter().enumerate() {
        let Some(terms) = segment.terms("_id").map_err(|e| fail(&e))? else {
            continue;
        };
        let mut te = terms.iterator().map_err(|e| fail(&e))?;
        let mut on = match after {
            None => te.next().map_err(|e| fail(&e))?.is_some(),
            Some(after) => match te.try_seek_ceil(after).map_err(|e| fail(&e))? {
                SeekStatus::End => false,
                SeekStatus::NotFound => true,
                SeekStatus::Found => te.next().map_err(|e| fail(&e))?.is_some(),
            },
        };
        let mut here = 0usize;
        while on && here < max {
            if let Some(doc) = live_root(segment, &mut *te)? {
                // ALLOC: one id a candidate, at most `max` a segment.
                let uid = te.term().map(<[u8]>::to_vec).unwrap_or_default();
                found.push((uid, at, doc));
                here = here.saturating_add(1);
            }
            on = te.next().map_err(|e| fail(&e))?.is_some();
        }
        // The first `max` of every segment so far are the page so far.
        found.sort_by(|a, b| a.0.cmp(&b.0));
        found.dedup_by(|a, b| a.0 == b.0);
        found.truncate(max);
    }
    let segments = reader.segment_readers();
    // ALLOC: one entry a document of the page, at most `max`.
    let mut page = Vec::with_capacity(found.len());
    for (uid, at, doc) in found {
        let Some(segment) = segments.get(at) else {
            continue;
        };
        let mut routing = Routing {
            field: segment
                .field_infos()
                .field_by_name("_routing")
                .map(|f| f.number),
            value: None,
        };
        if routing.field.is_some() {
            let _visited = segment
                .visit_stored_document(doc, &mut routing)
                .map_err(|e| fail(&e))?;
        }
        let mut versions = segment
            .numeric_doc_values("_version")
            .map_err(|e| fail(&e))?
            .ok_or_else(|| fail(&"no _version doc values"))?;
        if !versions.advance_exact(doc).map_err(|e| fail(&e))? {
            return Err(fail(&format_args!("no _version for document {doc}")));
        }
        page.push(LiveId {
            uid,
            routing: routing.value,
            version: versions.long_value(),
        });
    }
    Ok(page)
}
