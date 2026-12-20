//! Extents: the unit of a local copy. An extent is one contiguous run of a
//! shard's bytes in one immutable blob: a blob of one file, a per-shard
//! segment blob, or one segment's part of a node pack that also holds other
//! shards' segments. Copying extents rather than blobs copies no other
//! shard's bytes, and needs no blob length: a manifest names every file's
//! range.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::ops::Bound;
use std::sync::{PoisonError, RwLock};

use super::Blob;
use crate::error::{BlobError, BlobResult};

/// The local key of the extent `len` bytes from `offset` of `key`:
/// `<key>#<offset>:<len>`. Remote keys are never reused, so the bytes under
/// a local key never change.
#[must_use]
pub fn local_key(key: &str, offset: u64, len: u64) -> String {
    // ALLOC: one key, the remote key and up to 41 bytes more.
    let mut local = String::with_capacity(key.len().saturating_add(42));
    local.push_str(key);
    let _ = write!(local, "#{offset}:{len}");
    local
}

/// Merges the file ranges of a commit, `(key, offset, len)`, into the
/// extents to copy: ranges of one key that touch or overlap join; empty
/// ranges are dropped; gap bytes between ranges are never included. The
/// result is sorted by key and offset.
#[must_use]
pub fn plan<'a>(files: &mut dyn Iterator<Item = (&'a str, u64, u64)>) -> Vec<Blob<'a>> {
    // ALLOC: one entry a file range of one commit, bounded by its manifest.
    let mut ranges: Vec<(&'a str, u64, u64)> = files.filter(|r| r.2 > 0).collect();
    ranges.sort_unstable();
    // ALLOC: at most one extent a file range.
    let mut extents: Vec<Blob<'a>> = Vec::with_capacity(ranges.len());
    for (key, offset, len) in ranges {
        let end = offset.saturating_add(len);
        if let Some(last) = extents.last_mut()
            && last.key == key
            && offset <= last.offset.saturating_add(last.len)
        {
            let last_end = last.offset.saturating_add(last.len);
            last.len = last_end.max(end).saturating_sub(last.offset);
            continue;
        }
        extents.push(Blob::extent(key, offset, len));
    }
    extents
}

/// One extent to copy with the lengths of the files that make it up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run<'a> {
    /// The blob's key.
    pub key: &'a str,
    /// Where the run starts in the blob.
    pub offset: u64,
    /// The run's length.
    pub len: u64,
    /// The lengths of its files, in order, adding up to `len`.
    pub files: Vec<u64>,
}

impl Run<'_> {
    /// The run as a blob to copy, each file checked against its footer.
    #[must_use]
    pub fn blob(&self) -> Blob<'_> {
        Blob::files(self.key, self.offset, self.len, &self.files)
    }
}

/// Like [`plan`], but keeping the files of each run, so each is checked
/// against its own footer as it is copied: only ranges that touch join,
/// a range listed twice counts once, and ranges that overlap otherwise
/// (no two files of a commit do) stay apart. Empty ranges are dropped.
#[must_use]
pub fn plan_runs<'a>(files: &mut dyn Iterator<Item = (&'a str, u64, u64)>) -> Vec<Run<'a>> {
    // ALLOC: one entry a file range of one commit, bounded by its manifest.
    let mut ranges: Vec<(&'a str, u64, u64)> = files.filter(|r| r.2 > 0).collect();
    ranges.sort_unstable();
    ranges.dedup();
    // ALLOC: at most one run a file range.
    let mut runs: Vec<Run<'a>> = Vec::with_capacity(ranges.len());
    for (key, offset, len) in ranges {
        // The run of this key that ends where the range starts: the last
        // one but for ranges that overlap, which no commit's files do.
        let touching = runs
            .iter_mut()
            .rev()
            .take_while(|run| run.key == key)
            .find(|run| run.offset.saturating_add(run.len) == offset);
        if let Some(last) = touching {
            last.len = last.len.saturating_add(len);
            // ALLOC: one length a file, bounded by the manifest.
            last.files.push(len);
            continue;
        }
        runs.push(Run {
            key,
            offset,
            len,
            // ALLOC: one length a file, bounded by the manifest.
            files: vec![len],
        });
    }
    runs
}

/// The extents held locally, by remote key: what a local read may be
/// served from, and the only bytes a peer is served. Bounded in entries
/// and, when asked, in the bytes they hold.
pub struct Extents {
    held: RwLock<Held>,
    max: usize,
    max_bytes: u64,
}

#[derive(Default)]
struct Held {
    runs: BTreeMap<String, Vec<(u64, u64)>>,
    count: usize,
    bytes: u64,
}

impl Extents {
    /// An empty index of at most `max` extents.
    #[must_use]
    pub fn new(max: usize) -> Self {
        Self {
            held: RwLock::new(Held::default()),
            max,
            max_bytes: u64::MAX,
        }
    }

    /// The same index, also holding at most `max_bytes` bytes of extents.
    #[must_use]
    pub fn with_max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    /// Records the extent `len` bytes from `offset` of `key` as held
    /// locally. Holding one already held, or an empty one, changes nothing.
    ///
    /// # Errors
    ///
    /// [`BlobError::CapacityExceeded`] past either bound, and
    /// [`BlobError::InvalidArgument`] for an end past `u64::MAX`; nothing
    /// changes.
    pub fn hold(&self, key: &str, offset: u64, len: u64) -> BlobResult<()> {
        if offset.checked_add(len).is_none() {
            return Err(BlobError::InvalidArgument("extent ends past u64::MAX"));
        }
        if len == 0 {
            return Ok(());
        }
        let mut held = self.held.write().unwrap_or_else(PoisonError::into_inner);
        if held
            .runs
            .get(key)
            .is_some_and(|runs| runs.contains(&(offset, len)))
        {
            return Ok(());
        }
        if held.count >= self.max || held.bytes.saturating_add(len) > self.max_bytes {
            return Err(BlobError::CapacityExceeded);
        }
        held.count = held.count.saturating_add(1);
        held.bytes = held.bytes.saturating_add(len);
        // ALLOC: one key and one run a held extent, at most `max`.
        let runs = held.runs.entry(key.to_owned()).or_default();
        let at = runs.partition_point(|run| *run < (offset, len));
        runs.insert(at, (offset, len));
        Ok(())
    }

    /// The held extent of `key` that holds all of `len` bytes from
    /// `start` (a point, for `len` 0), as `(offset, len)`; of several, the
    /// one that runs furthest.
    #[must_use]
    pub fn covering(&self, key: &str, start: u64, len: u64) -> Option<(u64, u64)> {
        let end = start.saturating_add(len.max(1));
        let held = self.held.read().unwrap_or_else(PoisonError::into_inner);
        held.runs
            .get(key)?
            .iter()
            .copied()
            .filter(|&(offset, run)| offset <= start && end <= offset.saturating_add(run))
            .max_by_key(|&(offset, run)| offset.saturating_add(run))
    }

    /// The held extent after `after` in key, then offset, then length
    /// order (the first one for `None`), as `(key, offset, len)`: a walk
    /// over the index that resumes after an extent gone meanwhile.
    #[must_use]
    pub fn next_after(&self, after: Option<(&str, u64, u64)>) -> Option<(String, u64, u64)> {
        let held = self.held.read().unwrap_or_else(PoisonError::into_inner);
        let from = after.map_or(Bound::Unbounded, |(key, ..)| Bound::Included(key));
        for (key, runs) in held.runs.range::<str, _>((from, Bound::Unbounded)) {
            let next = match after {
                Some((at, offset, len)) if at == key.as_str() => {
                    runs.iter().find(|run| **run > (offset, len))
                }
                _ => runs.first(),
            };
            if let Some(&(offset, len)) = next {
                // ALLOC: one key a step of the walk.
                return Some((key.clone(), offset, len));
            }
        }
        None
    }

    /// Forgets the one extent `len` bytes from `offset` of `key`.
    pub fn release(&self, key: &str, offset: u64, len: u64) {
        let mut held = self.held.write().unwrap_or_else(PoisonError::into_inner);
        let Held { runs, count, bytes } = &mut *held;
        let Some(key_runs) = runs.get_mut(key) else {
            return;
        };
        let before = key_runs.len();
        key_runs.retain(|&run| run != (offset, len));
        if key_runs.len() < before {
            *count = count.saturating_sub(1);
            *bytes = bytes.saturating_sub(len);
        }
        if key_runs.is_empty() {
            runs.remove(key);
        }
    }

    /// Forgets every extent of `key`, returning them.
    pub fn drop_key(&self, key: &str) -> Vec<(u64, u64)> {
        let mut held = self.held.write().unwrap_or_else(PoisonError::into_inner);
        let runs = held.runs.remove(key).unwrap_or_default();
        held.count = held.count.saturating_sub(runs.len());
        let freed = runs.iter().fold(0u64, |sum, run| sum.saturating_add(run.1));
        held.bytes = held.bytes.saturating_sub(freed);
        runs
    }

    /// Forgets every extent `keep` refuses, handing each to `dropped`. Both
    /// run under the index's write lock: collect in `dropped`, delete files
    /// after.
    pub fn retain(
        &self,
        keep: &dyn Fn(&str, u64, u64) -> bool,
        dropped: &mut dyn FnMut(&str, u64, u64),
    ) {
        let mut held = self.held.write().unwrap_or_else(PoisonError::into_inner);
        let Held { runs, count, bytes } = &mut *held;
        runs.retain(|key, runs| {
            runs.retain(|&(offset, len)| {
                if keep(key, offset, len) {
                    true
                } else {
                    dropped(key, offset, len);
                    *count = count.saturating_sub(1);
                    *bytes = bytes.saturating_sub(len);
                    false
                }
            });
            !runs.is_empty()
        });
    }

    /// How many extents are held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.held
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .count
    }

    /// The held runs of `key`, `(offset, len)`, in order.
    #[must_use]
    pub fn runs_of(&self, key: &str) -> Vec<(u64, u64)> {
        let held = self.held.read().unwrap_or_else(PoisonError::into_inner);
        // ALLOC: one key's runs, bounded by the index.
        held.runs.get(key).cloned().unwrap_or_default()
    }

    /// The most extents the index holds.
    #[must_use]
    pub fn max_len(&self) -> usize {
        self.max
    }

    /// The most bytes the index holds.
    #[must_use]
    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    /// Whether one more extent of `len` bytes fits within both bounds.
    #[must_use]
    pub fn room_for(&self, len: u64) -> bool {
        let held = self.held.read().unwrap_or_else(PoisonError::into_inner);
        held.count < self.max && held.bytes.saturating_add(len) <= self.max_bytes
    }

    /// How many bytes the held extents hold.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.held
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .bytes
    }

    /// Whether none is held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
#[path = "extent_tests.rs"]
mod tests;
