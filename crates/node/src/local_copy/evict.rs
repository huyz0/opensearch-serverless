//! Letting go of held extents: those no open shard names any more, and,
//! when the bounds are full, those of the shard opened longest ago.
//!
//! A read of a file being deleted that has not sent a byte falls back to
//! S3; on Unix one already reading keeps the open file.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::PoisonError;
use std::sync::atomic::Ordering;

use oss_blob::copy::{Extents, local_key};
use oss_blob::{BlobStore, FsStore};

use super::Shared;
use super::named::Named;

/// Releases every held run that overlaps one of `unnamed` and that no
/// shard in `named` uses, reading each key's runs once. Returns the local
/// files to delete.
pub(super) fn let_go<K: AsRef<str>>(
    named: &Named,
    unnamed: &[(K, u64, u64)],
    extents: &Extents,
) -> Vec<String> {
    // ALLOC: the let-go ranges by key, at most those given.
    let mut by_key: BTreeMap<&str, Vec<(u64, u64)>> = BTreeMap::new();
    for (key, offset, len) in unnamed {
        by_key
            .entry(key.as_ref())
            .or_default()
            .push((*offset, offset.saturating_add(*len)));
    }
    // ALLOC: one local key a let-go run, bounded by the index.
    let mut names = Vec::new();
    for (key, mut ranges) in by_key {
        ranges.sort_unstable();
        for (held, run) in extents.runs_of(key) {
            let end = held.saturating_add(run);
            // Ranges starting before the run ends; one ending after it starts overlaps.
            let before = ranges.partition_point(|&(start, _)| start < end);
            let overlaps = ranges
                .get(..before)
                .is_some_and(|r| r.iter().any(|&(_, e)| e > held));
            if overlaps && !named.uses(key, held, run) {
                extents.release(key, held, run);
                names.push(local_key(key, held, run));
            }
        }
    }
    names
}

/// Makes room for one more extent of `len` bytes of shard `keep`, the one
/// being copied: first from the extents the rebuild held that no shard
/// names, then from the shards opened longest ago, never from `keep`.
/// Refuses without letting anything go when all the others' extents would
/// not make room. Deletes what it let go before the named lock is given
/// back, so a copy that pins the same extent next cannot find the old file
/// and count it held. Returns whether it fits now.
pub(super) fn make_room(
    keep: &str,
    len: u64,
    (local, extents): (&FsStore, &Extents),
    shared: &Shared,
) -> bool {
    if extents.room_for(len) {
        return true;
    }
    let mut named = shared.named.lock().unwrap_or_else(PoisonError::into_inner);
    // The runs `keep` holds now: never given up for its own copy.
    let kept: BTreeSet<(&str, u64, u64)> = named
        .of(keep)
        .iter()
        .filter_map(|(k, o, l)| extents.covering(k, *o, *l).map(|(h, r)| (&**k, h, r)))
        .collect();
    let kept_bytes = kept.iter().fold(0u64, |sum, run| sum.saturating_add(run.2));
    if kept_bytes.saturating_add(len) > extents.max_bytes() || kept.len() >= extents.max_len() {
        return false;
    }
    drop(kept);
    // ALLOC: one local key a let-go run, bounded by the index.
    let mut names = Vec::new();
    {
        let mut rebuilt = shared
            .rebuilt_runs
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        while !extents.room_for(len) {
            let Some((key, offset, run)) = rebuilt.pop_front() else {
                break;
            };
            if extents.covering(&key, offset, run) == Some((offset, run))
                && !named.uses(&key, offset, run)
            {
                extents.release(&key, offset, run);
                names.push(local_key(&key, offset, run));
            }
        }
    }
    let mut fits = true;
    while !extents.room_for(len) {
        let Some(unnamed) = named.forget_oldest(keep) else {
            fits = false;
            break;
        };
        names.extend(let_go(&named, &unnamed, extents));
    }
    delete_all(local, &names, shared);
    drop(named);
    fits
}

/// Deletes let-go extent files, counting those removed and those that
/// could not be.
pub(super) fn delete_all(local: &FsStore, names: &[String], shared: &Shared) {
    for name in names {
        match local.head(name) {
            Ok(None) => {}
            Ok(Some(_)) if local.delete(name).is_ok() => {
                shared.evicted.fetch_add(1, Ordering::Relaxed);
            }
            _ => {
                shared.delete_failed.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}
