//! Extents: the unit of a local copy. An extent is one contiguous run of a
//! shard's bytes in one immutable blob: a blob of one file, a per-shard
//! segment blob, or one segment's part of a node pack that also holds other
//! shards' segments. Copying extents rather than blobs copies no other
//! shard's bytes, and needs no blob length: a manifest names every file's
//! range.

use std::collections::BTreeMap;
use std::fmt::Write as _;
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
mod tests {
    use super::*;

    #[test]
    fn a_local_key_names_the_run() {
        assert_eq!(local_key("packs/n/e=1/2", 17, 300), "packs/n/e=1/2#17:300");
    }

    #[test]
    fn touching_and_overlapping_ranges_merge_and_gaps_and_keys_do_not() {
        let files = [
            ("p", 100, 50),
            ("p", 0, 40),
            ("p", 40, 20),  // touches the first: 0..60
            ("p", 150, 10), // touches 100..150: 100..160
            ("p", 120, 5),  // inside 100..160
            ("s", 0, 0),    // empty: dropped
            ("s", 0, 9),
            ("q", 60, 1), // another key, same offsets
        ];
        let extents = plan(&mut files.into_iter());
        let got: Vec<_> = extents.iter().map(|b| (b.key, b.offset, b.len)).collect();
        assert_eq!(
            got,
            [("p", 0, 60), ("p", 100, 60), ("q", 60, 1), ("s", 0, 9)]
        );
    }

    // docs/specs/ebs-extent-checksums AC-5
    #[test]
    fn runs_join_touching_files_only_and_keep_each_files_length() {
        let files = [
            ("p", 100, 50),
            ("p", 0, 40),
            ("p", 40, 20),  // touches the first: 0..60
            ("p", 40, 20),  // listed twice: once
            ("p", 150, 10), // touches 100..150: 100..160
            ("p", 120, 5),  // inside 100..150 but no file: apart
            ("s", 0, 0),    // empty: dropped
            ("s", 0, 9),
        ];
        let runs = plan_runs(&mut files.into_iter());
        let got: Vec<_> = runs
            .iter()
            .map(|r| (r.key, r.offset, r.len, r.files.clone()))
            .collect();
        assert_eq!(
            got,
            [
                ("p", 0, 60, vec![40, 20]),
                ("p", 100, 60, vec![50, 10]),
                ("p", 120, 5, vec![5]),
                ("s", 0, 9, vec![9]),
            ]
        );
        let blob = runs[0].blob();
        assert_eq!((blob.offset, blob.len, blob.files), (0, 60, &[40, 20][..]));
    }

    #[test]
    fn a_held_extent_covers_ranges_inside_it_only() {
        let extents = Extents::new(4);
        extents.hold("k", 100, 50).unwrap();
        extents.hold("k", 0, 10).unwrap();
        extents.hold("k", 0, 10).unwrap();
        assert_eq!(extents.len(), 2);
        assert_eq!(extents.covering("k", 100, 50), Some((100, 50)));
        assert_eq!(extents.covering("k", 120, 30), Some((100, 50)));
        assert_eq!(extents.covering("k", 140, 0), Some((100, 50)));
        assert_eq!(extents.covering("k", 140, 11), None, "crosses the end");
        assert_eq!(extents.covering("k", 90, 20), None, "starts before");
        assert_eq!(extents.covering("k", 150, 0), None, "a point past the end");
        assert_eq!(extents.covering("k", 5, 5), Some((0, 10)));
        assert_eq!(extents.covering("other", 0, 1), None);
        // Of two runs holding a start, the one running furthest answers.
        extents.hold("k", 100, 80).unwrap();
        assert_eq!(extents.covering("k", 120, 0), Some((100, 80)));
        assert_eq!(extents.covering("k", 160, 15), Some((100, 80)));
    }

    #[test]
    fn empty_and_overflowing_extents_are_not_held_and_release_frees_one() {
        let extents = Extents::new(4);
        extents.hold("k", 5, 0).unwrap();
        assert!(extents.is_empty());
        assert!(matches!(
            extents.hold("k", u64::MAX, 2),
            Err(BlobError::InvalidArgument(_))
        ));
        extents.hold("k", 0, 10).unwrap();
        extents.hold("k", 20, 10).unwrap();
        extents.release("k", 0, 10);
        extents.release("k", 0, 10);
        extents.release("none", 0, 1);
        assert_eq!(extents.len(), 1);
        assert_eq!(extents.covering("k", 0, 1), None);
        extents.release("k", 20, 10);
        assert!(extents.is_empty());
    }

    #[test]
    fn the_bound_refuses_and_dropping_frees() {
        let extents = Extents::new(2);
        extents.hold("a", 0, 1).unwrap();
        extents.hold("b", 0, 1).unwrap();
        assert_eq!(extents.hold("c", 0, 1), Err(BlobError::CapacityExceeded));
        assert!(!extents.room_for(0));
        assert_eq!(extents.drop_key("a"), [(0, 1)]);
        assert!(extents.drop_key("a").is_empty());
        extents.hold("c", 0, 1).unwrap();
        let mut gone = Vec::new();
        extents.retain(&|key, _, _| key == "c", &mut |key, o, l| {
            gone.push((key.to_owned(), o, l))
        });
        assert_eq!(gone, [("b".to_owned(), 0, 1)]);
        assert_eq!(extents.len(), 1);
        assert!(!extents.is_empty());
        extents.retain(&|_, _, _| false, &mut |_, _, _| {});
        assert!(extents.is_empty());
    }

    #[test]
    fn the_byte_bound_refuses_and_every_way_of_forgetting_frees_bytes() {
        let extents = Extents::new(10).with_max_bytes(100);
        extents.hold("a", 0, 60).unwrap();
        assert!(extents.room_for(40) && !extents.room_for(41));
        assert_eq!((extents.max_bytes(), extents.max_len()), (100, 10));
        assert_eq!(extents.runs_of("a"), [(0, 60)]);
        assert!(extents.runs_of("none").is_empty());
        assert_eq!(extents.hold("b", 0, 41), Err(BlobError::CapacityExceeded));
        extents.hold("b", 0, 40).unwrap();
        extents.hold("b", 0, 40).unwrap();
        assert_eq!(extents.bytes(), 100);
        extents.release("b", 0, 40);
        extents.release("b", 0, 40);
        assert_eq!(extents.bytes(), 60);
        extents.hold("c", 5, 30).unwrap();
        extents.drop_key("a");
        assert_eq!(extents.bytes(), 30);
        extents.retain(&|_, _, _| false, &mut |_, _, _| {});
        assert_eq!((extents.bytes(), extents.len()), (0, 0));
    }
}
