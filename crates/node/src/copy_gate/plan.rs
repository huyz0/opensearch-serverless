//! What a writer sends one holder for one commit: pure, so the rules of
//! whole lists and increments are tested without a fleet.

use std::sync::Arc;

use oss_format::{FileLocation, FormatError, ManifestEntry, ShardRef};
use oss_transport::actions::copy_confirm::CopyFile;

/// A commit's key: its term and the register generation it is swapped over.
pub(crate) type Key = (u64, u64);

/// What the gate remembers of a holder: the key it last confirmed in full,
/// the process that confirmed it, and that list's extents, sorted.
#[derive(Debug, Clone)]
pub(crate) struct Remembered {
    pub(crate) key: Key,
    pub(crate) ephemeral: String,
    pub(crate) files: Arc<[CopyFile]>,
}

/// What to send a holder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Send {
    /// The extents at this key with no base: the whole list.
    Whole(Vec<CopyFile>),
    /// The extents the commit adds to the base the holder confirmed; at
    /// this same key, what it lacks of the list, so a holder that lost the
    /// set answers `NeedWhole` instead of confirming part of it.
    Over(Key, Vec<CopyFile>),
}

/// The commit's extents, as the reader resolves them, sorted with
/// duplicates dropped.
///
/// # Errors
///
/// A location no reader could follow.
pub(crate) fn resolve(
    base: &str,
    shard: &ShardRef<'_>,
    entries: &[ManifestEntry<'_>],
) -> Result<Arc<[CopyFile]>, FormatError> {
    // ALLOC: one extent a file of the commit, at most manifest::MAX_FILES.
    let mut files = Vec::with_capacity(entries.len());
    for entry in entries {
        let location = FileLocation::parse(&entry.location)?;
        let (key, offset) = shard.blob_key(base, entry.name, &location)?;
        files.push(CopyFile {
            key,
            offset,
            len: entry.length,
        });
    }
    files.sort_unstable();
    files.dedup();
    Ok(files.into())
}

/// The extents of `all` that `held` lacks, both sorted.
fn missing(all: &[CopyFile], held: &[CopyFile]) -> Vec<CopyFile> {
    // ALLOC: at most the commit's extents.
    let mut out = Vec::new();
    let mut held = held.iter().peekable();
    for file in all {
        while held.next_if(|h| *h < file).is_some() {}
        if held.next_if(|h| *h == file).is_none() {
            out.push(file.clone());
        }
    }
    out
}

/// Whether every extent of `part` is in `all`, both sorted.
fn contains(all: &[CopyFile], part: &[CopyFile]) -> bool {
    let mut all = all.iter().peekable();
    part.iter().all(|file| {
        while all.next_if(|a| *a < file).is_some() {}
        all.next_if(|a| *a == file).is_some()
    })
}

/// What to send a holder for the commit at `key` whose extents are `all`,
/// given what the gate remembers of it and the ephemeral id its live lease
/// names now.
pub(crate) fn plan(
    remembered: Option<&Remembered>,
    lease_ephemeral: &str,
    key: Key,
    all: &[CopyFile],
) -> Send {
    // ALLOC: one copy of the commit's extents a holder sent the whole list.
    let whole = || Send::Whole(all.to_vec());
    let Some(held) = remembered.filter(|r| r.ephemeral == lease_ephemeral) else {
        return whole();
    };
    if held.key == key {
        return Send::Over(key, missing(all, &held.files));
    }
    // An increment only over an older set (an older generation, or the
    // same one under an older term: a successor's base) whose list the
    // commit keeps whole: a merge that dropped a file sends the whole list.
    if (held.key.1, held.key.0) >= (key.1, key.0) || !contains(all, &held.files) {
        return whole();
    }
    Send::Over(held.key, missing(all, &held.files))
}

/// The list to remember once a holder confirmed the commit at `key` with
/// extents `all`: at the key it already held, the union of the two, since
/// its pins add an increment at the same key to the set kept there, so a
/// file merged away between the two asks is still pinned and the next
/// commit is sent whole (to a new set) rather than carrying it on.
pub(crate) fn held_after(
    remembered: Option<&Remembered>,
    ephemeral: &str,
    key: Key,
    all: &Arc<[CopyFile]>,
) -> Arc<[CopyFile]> {
    match remembered.filter(|r| r.ephemeral == ephemeral && r.key == key) {
        Some(held) => {
            // ALLOC: the two lists of one commit, at most twice its extents.
            let mut both: Vec<CopyFile> = held.files.iter().chain(all.iter()).cloned().collect();
            both.sort_unstable();
            both.dedup();
            both.into()
        }
        None => Arc::clone(all),
    }
}
