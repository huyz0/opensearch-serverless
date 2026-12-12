//! Rebuilding the index of held extents from the copy directory at start,
//! with no S3 request.

use std::sync::PoisonError;
use std::sync::atomic::Ordering;

use oss_blob::copy::{Extents, local_key};
use oss_blob::{BlobError, BlobResult, BlobStore, FsStore};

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
/// staged files of copies a crash cut short. No copy runs yet. The extents
/// `protected` names (pinned by shards on node disks, whose files may be
/// the only copies) are held first and never deleted: one the bounds
/// refuse stops the start, and one of the wrong length or that cannot be
/// synced is left where it is, unheld, for a later copy to replace
/// (docs/specs/ebs-accept, EA-vi design).
///
/// # Errors
///
/// The directory could not be listed or a file deleted, or the bounds
/// refuse an extent `protected` names.
pub(super) fn rebuild(
    local: &FsStore,
    extents: &Extents,
    shared: &Shared,
    protected: &dyn Fn(&str, u64, u64) -> bool,
) -> BlobResult<()> {
    let staged = local.clear_staged()?;
    shared.discarded.fetch_add(staged, Ordering::Relaxed);
    pass(local, shared, &mut |name, size| {
        let Some((key, offset, len)) = parse(name).filter(|&(k, o, l)| protected(k, o, l)) else {
            return Ok(Pass::Skip);
        };
        if len != size || local.sync(name).is_err() {
            return Ok(Pass::Skip);
        }
        extents.hold(key, offset, len).map_err(|_| {
            BlobError::InvalidArgument(
                "an extent a shard on node disks pins passes the local copies' bounds: raise them",
            )
        })?;
        Ok(Pass::Held)
    })?;
    pass(local, shared, &mut |name, size| {
        if parse(name).is_some_and(|(k, o, l)| protected(k, o, l)) {
            return Ok(Pass::Skip);
        }
        // Synced once: a file a crashed process created may not be on
        // disk yet, and a held shard's confirmation counts on it.
        let held = parse(name)
            .filter(|&(_, _, len)| len == size)
            .filter(|_| local.sync(name).is_ok())
            .is_some_and(|(key, offset, len)| extents.hold(key, offset, len).is_ok());
        Ok(if held { Pass::Held } else { Pass::Discard })
    })
}

/// What a pass does with one file.
enum Pass {
    /// Held: counted, and given up first until a shard names it.
    Held,
    /// Deleted.
    Discard,
    /// Left as it is.
    Skip,
}

/// Lists `local` once, page by page, deciding each file with `decide`.
fn pass(
    local: &FsStore,
    shared: &Shared,
    decide: &mut dyn FnMut(&str, u64) -> BlobResult<Pass>,
) -> BlobResult<()> {
    let mut after: Option<String> = None;
    loop {
        // ALLOC: one listing page of names to delete, at most `PAGE`.
        let mut discard = Vec::new();
        let mut last = None;
        let mut failed = None;
        // LIST: of the node's own copy directory, once a pass at start; no S3 request.
        let page = local.list_prefix("", after.as_deref(), PAGE, &mut |name, size| {
            match decide(name, size) {
                Ok(Pass::Held) => {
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
                }
                // ALLOC: one name of a page.
                Ok(Pass::Discard) => discard.push(name.to_owned()),
                Ok(Pass::Skip) => {}
                Err(e) => {
                    if failed.is_none() {
                        failed = Some(e);
                    }
                }
            }
            // ALLOC: the page's last name, the next page's cursor.
            last = Some(name.to_owned());
        })?;
        if let Some(e) = failed {
            return Err(e);
        }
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
