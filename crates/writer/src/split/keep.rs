//! Which documents of a restored unit each half keeps, as the Java's
//! `HalfFilter` decides: hard-live, not soft-deleted, and routed into the
//! half; a document with no stored id follows the next one that has one.

use lucene_codecs::stored_fields::{StoredFieldVisitor, VisitStatus};
use lucene_search::directory_reader::SegmentReader;
use lucene_search::reader::LeafReader;
use oss_cluster::routing::{Split, routing_hash};

/// The soft-deletes field every shard writer marks superseded documents in.
const SOFT_DELETES: &str = "__soft_deletes";

/// One bit a document of one segment.
#[derive(Clone, Debug, Default)]
pub(super) struct Bits {
    words: Vec<u64>,
    count: u64,
}

impl Bits {
    fn new(max_doc: usize) -> Self {
        Self {
            // ALLOC: one bit a document of a segment of the unit being split.
            words: vec![0; max_doc.div_ceil(64)],
            count: 0,
        }
    }

    fn set(&mut self, doc: usize) {
        if let Some(word) = self.words.get_mut(doc / 64) {
            let bit = 1u64 << (doc % 64);
            if *word & bit == 0 {
                *word |= bit;
                self.count = self.count.saturating_add(1);
            }
        }
    }

    /// Whether `doc` is kept.
    pub(super) fn get(&self, doc: i32) -> bool {
        let Ok(doc) = usize::try_from(doc) else {
            return false;
        };
        self.words
            .get(doc / 64)
            .is_some_and(|w| w & (1u64 << (doc % 64)) != 0)
    }

    /// How many documents are kept.
    pub(super) fn count(&self) -> u64 {
        self.count
    }
}

/// Reads a document's stored `_id` and `_routing`, and stops there.
struct IdVisitor {
    id_field: Option<i32>,
    routing_field: Option<i32>,
    id: Option<String>,
    routing: Option<String>,
}

impl StoredFieldVisitor for IdVisitor {
    fn needs_field(&mut self, number: i32) -> lucene_codecs::stored_fields::Result<VisitStatus> {
        if Some(number) == self.id_field || Some(number) == self.routing_field {
            return Ok(VisitStatus::Yes);
        }
        let done = self.id.is_some() && (self.routing_field.is_none() || self.routing.is_some());
        Ok(if done {
            VisitStatus::Stop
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
            // ALLOC: one routing value a document, bounded by the request it was written under.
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
            self.id = oss_doc::lucene::decode_id(value);
        }
        Ok(())
    }
}

/// What the left and the right half keep of `segment`.
///
/// # Errors
///
/// The segment's soft deletes or stored fields not reading.
pub(super) fn halves_of(segment: &SegmentReader, split: &Split) -> Result<(Bits, Bits), String> {
    let max_doc = usize::try_from(segment.max_doc).unwrap_or(0);
    let mut left = Bits::new(max_doc);
    let mut right = Bits::new(max_doc);
    let soft = soft_deleted(segment, max_doc)?;
    let hard = segment.live_docs();
    let infos = segment.field_infos();
    let mut visitor = IdVisitor {
        id_field: infos.field_by_name("_id").map(|f| f.number),
        routing_field: infos.field_by_name("_routing").map(|f| f.number),
        id: None,
        routing: None,
    };
    let mut block_start = 0usize;
    for doc in 0..max_doc {
        visitor.id = None;
        visitor.routing = None;
        let at = i32::try_from(doc).unwrap_or(i32::MAX);
        segment
            .visit_stored_document(at, &mut visitor)
            .map(drop)
            // ALLOC: error path; one message.
            .map_err(|e| e.to_string())?;
        let Some(id) = visitor.id.as_deref() else {
            // A nested child: decided with the next document that has an id.
            continue;
        };
        let hash = routing_hash(visitor.routing.as_deref().unwrap_or(id));
        let half = if split.left.covers(hash) {
            Some(&mut left)
        } else if split.right.covers(hash) {
            Some(&mut right)
        } else {
            None
        };
        if let Some(half) = half {
            for member in block_start..=doc {
                let hard_live =
                    hard.is_none_or(|bits| bits.get_doc(i32::try_from(member).unwrap_or(i32::MAX)));
                if hard_live && !soft.get(i32::try_from(member).unwrap_or(i32::MAX)) {
                    half.set(member);
                }
            }
        }
        block_start = doc.saturating_add(1);
    }
    Ok((left, right))
}

/// The segment's soft-deleted documents.
fn soft_deleted(segment: &SegmentReader, max_doc: usize) -> Result<Bits, String> {
    let mut bits = Bits::new(max_doc);
    // ALLOC: error path; one message.
    let Some(mut values) = segment
        .numeric_doc_values(SOFT_DELETES)
        .map_err(|e| e.to_string())?
    else {
        return Ok(bits);
    };
    for doc in 0..max_doc {
        let at = i32::try_from(doc).unwrap_or(i32::MAX);
        // ALLOC: error path; one message.
        if values.advance_exact(at).map_err(|e| e.to_string())? {
            bits.set(doc);
        }
    }
    Ok(bits)
}
