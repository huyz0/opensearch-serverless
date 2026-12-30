//! How a migration's registry entry and record end outside its run: the
//! final mark in its bucket, and the record of a run whose thread never
//! started.

use oss_blob::BlobStore;

use crate::writer::migrate::bucket::{self, Entry, Kind, State};
use crate::writer::migrate::record::{self, Phase, Record};

/// The registry entry `record` calls for.
pub(super) fn entry_of(record: &Record) -> Entry {
    Entry {
        id: record.id.clone(),
        kind: Kind::Migration,
        source: record.source.clone(),
        target: record.target.clone(),
        // A failed run waiting to be resumed on its own is still active.
        state: if record.phase.is_final() && record.retry_at_millis.is_none() {
            State::Final
        } else {
            State::Active
        },
        started_millis: record.started_millis,
        runner: record.node.clone().zip(record.ephemeral.clone()),
    }
}

/// Makes migration `id`'s registry entry say what its record says, after
/// a start or resume lost the record to another: the entry it put names
/// the loser. Best effort; the owner of the bucket mends it too.
pub(super) fn restore_entry(store: &dyn BlobStore, (base, buckets): (&str, u32), id: &str) {
    let restored = match record::read(store, base, id) {
        Ok(Some((record, _))) => bucket::put(
            store,
            &crate::writer::migrate::bucket::migrations(base),
            buckets,
            &entry_of(&record),
        ),
        Ok(None) => Ok(()),
        Err(e) => Err(e),
    };
    if let Err(e) = restored {
        oss_obs::warn!(
            "migration entry not made its record's again",
            id = id,
            reason = e.as_str()
        );
    }
}

/// Marks `record`'s run final in its registry bucket once the record is,
/// if the entry is still that run's: best effort, as the record is the
/// truth.
pub(super) fn mark_final(store: &dyn BlobStore, (base, buckets): (&str, u32), record: &Record) {
    // A failed run waiting to be resumed on its own is not final yet.
    if record.retry_at_millis.is_some() {
        return;
    }
    let id = record.id.as_str();
    let marked = crate::writer::migrate::bucket::mark_final(
        store,
        &crate::writer::migrate::bucket::migrations(base),
        buckets,
        id,
        record.started_millis,
    );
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
    buckets: (&str, u32),
    record: Record,
    generation: u64,
    why: &str,
) {
    // ALLOC: error path; one message.
    let why = format!("the migration's thread did not start: {why}");
    end(store, buckets, record, generation, (Phase::Failed, &why));
}

/// Writes `record`, at `generation`, `failed` for `why` and waiting to be
/// resumed again at `at`: a retry that could not begin. Its entry stays
/// active. A record a cancel moved meanwhile is ended `cancelled`; one
/// another run made its own is left as it is. Whether it now waits.
pub(super) fn wait_again(
    store: &dyn BlobStore,
    (base, buckets): (&str, u32),
    mut record: Record,
    generation: u64,
    (why, at): (&str, u64),
) -> bool {
    record.phase = Phase::Failed;
    record.reason = Some(why.to_owned());
    record.retry_at_millis = Some(at);
    let mut moved = generation;
    for attempt in 0..2 {
        match record::swap(store, base, moved, &record) {
            Ok(Some(_)) => return true,
            Ok(None) if attempt == 0 => {}
            Ok(None) => return false,
            Err(e) => {
                oss_obs::warn!(
                    "migration record not moved to wait again",
                    id = record.id.as_str(),
                    reason = e.as_str()
                );
                return false;
            }
        }
        match record::read(store, base, &record.id) {
            Ok(Some((fresh, at)))
                if !fresh.phase.is_final()
                    && fresh.started_millis == record.started_millis
                    && fresh.node == record.node
                    && fresh.ephemeral == record.ephemeral
                    && fresh.seal == record.seal =>
            {
                if fresh.cancel_requested {
                    end(store, (base, buckets), fresh, at, (Phase::Cancelled, why));
                    return false;
                }
                record.signals = fresh.signals;
                moved = at;
            }
            _ => return false,
        }
    }
    false
}

/// Moves `record`, at `generation`, to `phase` for `why`, and marks it final
/// in its bucket: whether it moved. A cancel written meanwhile is kept.
pub(super) fn end(
    store: &dyn BlobStore,
    (base, buckets): (&str, u32),
    mut record: Record,
    generation: u64,
    (phase, why): (Phase, &str),
) -> bool {
    record.phase = phase;
    record.reason = Some(why.to_owned());
    record.retry_at_millis = None;
    record.queued = false;
    let mut at = generation;
    let mut last = Ok(None);
    // A cancel written meanwhile moved it: read once more and end it, unless
    // a run started or resumed since made it its own.
    for attempt in 0..2 {
        last = record::swap(store, base, at, &record);
        if attempt == 1 || !matches!(last, Ok(None)) {
            break;
        }
        match record::read(store, base, &record.id) {
            Ok(Some((fresh, moved)))
                if !fresh.phase.is_final()
                    && fresh.started_millis == record.started_millis
                    && fresh.node == record.node
                    && fresh.ephemeral == record.ephemeral
                    && fresh.seal == record.seal =>
            {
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
    if let Err(e) = &last {
        oss_obs::warn!(
            "migration record not moved to its end",
            id = record.id.as_str(),
            reason = e.as_str()
        );
    }
    matches!(last, Ok(Some(_)))
}

#[cfg(test)]
#[path = "ended_tests.rs"]
mod tests;
