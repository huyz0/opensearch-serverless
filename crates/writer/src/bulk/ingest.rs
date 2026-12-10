//! The pipelines a bulk runs over its items: what the node plugs in, since
//! the writer cannot depend on the coordinator that holds the engine.

use super::response::{Item, ItemResult};

/// Why a pipeline did not produce a document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IngestError {
    /// No pipeline has this id.
    Missing,
    /// A processor failed the document; the text is its message.
    Failed(String),
    /// The pipelines could not be read; the text says why.
    Unavailable(String),
    /// The node's memory pool could not hold the read; retry later.
    Rejected(String),
    /// A `drop` processor ended the document: it is not indexed, and the item
    /// answers `noop`.
    Dropped,
}

/// Runs ingest pipelines for one bulk. An implementation is made for the
/// request and may hold what it read (a snapshot of the pipelines) until the
/// request ends, so a bulk reads the pipeline store once, not once an item.
pub trait Ingest {
    /// Runs pipeline `id` over `source` and answers the document to index.
    ///
    /// # Errors
    ///
    /// [`IngestError::Missing`] for an unknown pipeline, the failure of a
    /// processor, or [`IngestError::Unavailable`] when the pipelines cannot
    /// be read, or [`IngestError::Rejected`] when the node's memory is full;
    /// each fails that item alone.
    fn run(&mut self, id: &str, source: &[u8]) -> Result<Vec<u8>, IngestError>;
}

/// The result of a dropped item: a `noop` at version -3 (match any) with no
/// sequence number, and the id `auto-generated` when the item gave none.
pub(super) fn dropped(item: &mut Item, had_id: bool) -> ItemResult {
    if !had_id {
        // ALLOC: one short id, only for a dropped item that gave none.
        item.id = "auto-generated".to_owned();
    }
    ItemResult::Noop {
        version: -3,
        seq_no: -2,
        primary_term: 0,
    }
}
