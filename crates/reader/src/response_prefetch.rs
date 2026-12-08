//! Groups the response's stored-field prefetches by segment.

use std::io;

use oss_blob::BlobStore;

use crate::OpenShard;
use crate::search::Hit;

/// `StoredFields.prefetch` of the fetch phase: every hit's chunk of stored
/// fields, of every list the response writes, is announced a segment at a
/// time, so the chunks a cold segment must read arrive as one batch rather
/// than one a hit or one a list.
pub(super) fn prefetch<S: BlobStore + 'static>(
    shard: &OpenShard<S>,
    lists: &[&[Hit]],
) -> io::Result<()> {
    let readers = shard.reader.segment_readers();
    let Some(first) = readers.first() else {
        return Ok(());
    };
    // ALLOC: one document number per hit across the result and top_hits windows.
    let mut announced = Vec::with_capacity(lists.iter().map(|list| list.len()).sum());
    announced.extend(
        lists
            .iter()
            .flat_map(|list| list.iter().map(|hit| hit.doc))
            .filter(|doc| *doc >= first.doc_base),
    );
    announced.sort_unstable();
    announced.dedup();
    let mut remaining = announced.as_mut_slice();
    for (i, segment) in readers.iter().enumerate() {
        if remaining.is_empty() {
            break;
        }
        let count = readers
            .get(i.saturating_add(1))
            .map_or(remaining.len(), |next| {
                remaining.partition_point(|&doc| doc < next.doc_base)
            });
        let (docs, rest) = remaining.split_at_mut(count);
        remaining = rest;
        if !docs.is_empty() {
            for doc in &mut *docs {
                *doc = doc.saturating_sub(segment.doc_base);
            }
            segment
                .prefetch_stored_documents(docs)
                .map_err(io::Error::other)?;
        }
    }
    Ok(())
}
