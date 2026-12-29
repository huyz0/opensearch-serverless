//! How a migration's registry entry and record end outside its run: the
//! final mark in its bucket, and the record of a run whose thread never
//! started.

use oss_blob::BlobStore;

use crate::writer::migrate::record::{self, Phase, Record};

/// Marks `record`'s run final in its registry bucket once the record is,
/// if the entry is still that run's: best effort, as the record is the
/// truth.
pub(super) fn mark_final(store: &dyn BlobStore, (base, buckets): (&str, u32), record: &Record) {
    let id = record.id.as_str();
    let marked =
        crate::writer::migrate::bucket::mark_final(store, base, buckets, id, record.started_millis);
    if let Err(e) = marked {
        oss_obs::warn!(
            "migration not marked final in its bucket",
            id = id,
            reason = e.as_str()
        );
    }
}

/// Moves the record of a migration whose thread never started to `failed`.
pub(super) fn never_ran(
    store: &dyn BlobStore,
    (base, buckets): (&str, u32),
    mut record: Record,
    generation: u64,
    why: &str,
) {
    record.phase = Phase::Failed;
    // ALLOC: error path; one message.
    record.reason = Some(format!("the migration's thread did not start: {why}"));
    let mut at = generation;
    let mut last = Ok(None);
    // A cancel written meanwhile moved it: read once more and end it.
    for attempt in 0..2 {
        last = record::swap(store, base, at, &record);
        if attempt == 1 || !matches!(last, Ok(None)) {
            break;
        }
        match record::read(store, base, &record.id) {
            Ok(Some((fresh, moved))) if !fresh.phase.is_final() => {
                record.cancel_requested = fresh.cancel_requested;
                record.signals = fresh.signals;
                at = moved;
            }
            _ => break,
        }
    }
    if matches!(last, Ok(Some(_))) {
        mark_final(store, (base, buckets), &record);
    }
    if let Err(e) = last {
        oss_obs::warn!(
            "migration record not moved to its end",
            id = record.id.as_str(),
            reason = e.as_str()
        );
    }
}
