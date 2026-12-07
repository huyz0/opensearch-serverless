//! Rebuilding the index of held extents from the copy directory at start,
//! with no S3 request.

use std::sync::PoisonError;
use std::sync::atomic::Ordering;

use oss_blob::copy::{Extents, local_key};
use oss_blob::{BlobResult, BlobStore, FsStore};

use super::Shared;

/// Keys one listing page of the directory visits.
const PAGE: usize = 1_000;

/// The remote key, offset and length a local key names, when it is one
/// [`local_key`] writes.
pub(super) fn parse(local: &str) -> Option<(&str, u64, u64)> {
    let (key, run) = local.rsplit_once('#')?;
    let (offset, len) = run.split_once(':')?;
    let (offset, len) = (offset.parse().ok()?, len.parse().ok()?);
    // Only the spelling `local_key` writes: no sign, no leading zero.
    (local_key(key, offset, len) == local && !key.is_empty()).then_some((key, offset, len))
}

/// Holds every file of `local` named as an extent and of that length;
/// deletes any other file, any the bounds of `extents` refuse, and the
/// staged files of copies a crash cut short. No copy runs yet.
pub(super) fn rebuild(local: &FsStore, extents: &Extents, shared: &Shared) -> BlobResult<()> {
    let staged = local.clear_staged()?;
    shared.discarded.fetch_add(staged, Ordering::Relaxed);
    let mut after: Option<String> = None;
    loop {
        // ALLOC: one listing page of names to delete, at most `PAGE`.
        let mut discard = Vec::new();
        let mut last = None;
        // LIST: of the node's own copy directory, once at start; no S3 request.
        let page = local.list_prefix("", after.as_deref(), PAGE, &mut |name, size| {
            // Synced once: a file a crashed process created may not be on
            // disk yet, and a held shard's confirmation counts on it.
            let held = parse(name)
                .filter(|&(_, _, len)| len == size)
                .filter(|_| local.sync(name).is_ok())
                .is_some_and(|(key, offset, len)| extents.hold(key, offset, len).is_ok());
            if held {
                shared.rebuilt.fetch_add(1, Ordering::Relaxed);
                if let Some((key, offset, len)) = parse(name) {
                    // No shard names it until one opens: given up first.
                    // ALLOC: one entry a held extent, bounded by the index.
                    shared
                        .rebuilt_runs
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push_back((key.to_owned(), offset, len));
                }
            } else {
                // ALLOC: one name of a page.
                discard.push(name.to_owned());
            }
            // ALLOC: the page's last name, the next page's cursor.
            last = Some(name.to_owned());
        })?;
        for name in &discard {
            local.delete(name)?;
            shared.discarded.fetch_add(1, Ordering::Relaxed);
        }
        if !page.truncated || last.is_none() {
            return Ok(());
        }
        after = last;
    }
}
