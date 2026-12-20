//! The checksum scrub of a holder's pinned files (docs/specs/ebs-scrub):
//! a walk over the extent index, in key then offset order, that re-reads
//! every pinned file inside each held run at its own offset and checks it
//! against its Lucene footer. A run no held shard pins is not read. The
//! walk holds no lock while it reads.

use std::collections::BTreeSet;
use std::sync::PoisonError;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use oss_blob::copy::{Pace, RunCheck, local_key};
use oss_blob::{BlobError, BlobStore, ByteRange};

use super::LocalCopies;

#[path = "scrub_repair.rs"]
mod repair;
#[path = "scrub_run.rs"]
mod run;
pub use repair::{RETRY_FIRST, RETRY_MAX, Repair};
pub use run::{REPAIRS_PER_TICK, SAVE_AFTER, ScrubRun};

/// Where a walk stands: the last run it checked, `(key, offset, len)`.
pub type Cursor = (String, u64, u64);

/// What was wrong with a pinned file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    /// Its bytes differ from its footer, or it has no footer.
    Corrupt,
    /// Reading it failed.
    ReadError,
    /// The index holds its run, but the local file is absent or short.
    Missing,
}

/// One step of a walk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// The walk passed the last run: the cursor starts again.
    Ended,
    /// A run read in full and every pinned file in it good; `bytes` is
    /// what was read, 0 for a run no held shard pins.
    Clean {
        /// Bytes read.
        bytes: u64,
    },
    /// The run went while it was read: let go, evicted or replaced.
    Skipped,
    /// A pinned file of the run is bad; the rest of the run is not read.
    Bad {
        /// The run, `(key, offset, len)`.
        run: Cursor,
        /// The file, `(offset, len)` in the blob.
        file: (u64, u64),
        /// What was wrong.
        found: Found,
    },
}

/// What the scrub has done since start.
#[derive(Default)]
pub struct ScrubStats {
    /// Runs with pinned files read.
    pub runs: AtomicU64,
    /// Pinned files found good.
    pub files: AtomicU64,
    /// Bytes read.
    pub bytes: AtomicU64,
    /// Files whose bytes differ from their footer.
    pub corrupt: AtomicU64,
    /// Files whose read failed.
    pub read_errors: AtomicU64,
    /// Files whose run the index holds with the local file absent or short.
    pub missing: AtomicU64,
    /// Runs that went while read, and repairs that kept the run (a split
    /// that failed, or a good file not held alone at the swap).
    pub skipped: AtomicU64,
    /// Bad files read good again under the run's claim: a racing write.
    pub raced: AtomicU64,
    /// Walks finished.
    pub cycles: AtomicU64,
    /// Good files of a bad run written to their own local keys.
    pub split: AtomicU64,
    /// Bad or missing files copied again.
    pub repaired: AtomicU64,
    /// Repair copies that failed, each retried later.
    pub unrepaired: AtomicU64,
    /// Repair copies (first tries and retries) of files of shards on node
    /// disks served by their holders.
    pub from_peers: AtomicU64,
    /// Repair copies (first tries and retries) served by no holder, or of
    /// a shard whose index could not be read or is gone: never copied from
    /// the object store.
    pub unserved: AtomicU64,
    retries: repair::Retries,
}

impl ScrubStats {
    /// Failed repair copies waiting to be tried again now.
    #[must_use]
    pub fn unrepaired_now(&self) -> usize {
        self.retries.len()
    }

    /// The `scrub` part of the `serverless_copies` stats section, as JSON.
    #[must_use]
    pub fn json(&self) -> String {
        format!(
            "{{\"runs\":{},\"files\":{},\"bytes\":{},\"corrupt\":{},\"read_errors\":{},\
             \"missing\":{},\"skipped\":{},\"cycles\":{},\"split\":{},\"repaired\":{},\
             \"unrepaired\":{},\"unrepaired_now\":{},\"raced\":{},\"from_peers\":{},\"unserved\":{}}}",
            self.runs.load(Relaxed),
            self.files.load(Relaxed),
            self.bytes.load(Relaxed),
            self.corrupt.load(Relaxed),
            self.read_errors.load(Relaxed),
            self.missing.load(Relaxed),
            self.skipped.load(Relaxed),
            self.cycles.load(Relaxed),
            self.split.load(Relaxed),
            self.repaired.load(Relaxed),
            self.unrepaired.load(Relaxed),
            self.unrepaired_now(),
            self.raced.load(Relaxed),
            self.from_peers.load(Relaxed),
            self.unserved.load(Relaxed),
        )
    }
}

impl LocalCopies {
    /// What the scrub has done.
    #[must_use]
    pub fn scrub_stats(&self) -> &ScrubStats {
        &self.shared.scrub
    }

    /// Checks the next held run after `cursor` and moves the cursor to it,
    /// charging `pace` each file's bytes before reading them through
    /// `buf`. At the end of the index the cursor goes back to `None`, and a
    /// cycle is counted if the walk moved.
    pub fn scrub_step(&self, cursor: &mut Option<Cursor>, pace: &dyn Pace, buf: &mut [u8]) -> Step {
        let stats = &self.shared.scrub;
        let after = cursor.as_ref().map(|(k, o, l)| (k.as_str(), *o, *l));
        let Some((key, offset, len)) = self.extents.next_after(after) else {
            // A cycle is counted only when it read something: a walk over
            // an empty index is no cycle.
            if cursor.take().is_some() {
                stats.cycles.fetch_add(1, Relaxed);
            }
            return Step::Ended;
        };
        let files = self.pinned_in(&key, offset, len);
        if files.is_empty() {
            *cursor = Some((key, offset, len));
            return Step::Clean { bytes: 0 };
        }
        // ALLOC: one local key a run with pinned files.
        let local = local_key(&key, offset, len);
        stats.runs.fetch_add(1, Relaxed);
        let mut read = 0u64;
        for (file_offset, file_len) in files {
            pace.charge(file_len);
            let at = file_offset.saturating_sub(offset);
            match check_file(&*self.local, &local, (at, file_len), buf) {
                Ok(()) => {
                    stats.files.fetch_add(1, Relaxed);
                    stats.bytes.fetch_add(file_len, Relaxed);
                    read = read.saturating_add(file_len);
                }
                Err(found) => {
                    if !self.extents.runs_of(&key).contains(&(offset, len)) {
                        stats.skipped.fetch_add(1, Relaxed);
                        *cursor = Some((key, offset, len));
                        return Step::Skipped;
                    }
                    let counter = match found {
                        Found::Corrupt => &stats.corrupt,
                        Found::ReadError => &stats.read_errors,
                        Found::Missing => &stats.missing,
                    };
                    counter.fetch_add(1, Relaxed);
                    *cursor = Some((key.clone(), offset, len));
                    return Step::Bad {
                        run: (key, offset, len),
                        file: (file_offset, file_len),
                        found,
                    };
                }
            }
        }
        *cursor = Some((key, offset, len));
        Step::Clean { bytes: read }
    }

    /// The files held shards pin wholly inside the run `len` bytes from
    /// `offset` of `key`, `(offset, len)` in the blob, each once: a look-up
    /// of the pins' own index by key, under the named lock.
    fn pinned_in(&self, key: &str, offset: u64, len: u64) -> BTreeSet<(u64, u64)> {
        self.shared
            .named
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pinned_in(key, offset, len)
    }
}

/// Reads `len` bytes from `at` of the local file `local` through `buf` and
/// checks them as one Lucene file.
pub(super) fn check_file(
    store: &dyn BlobStore,
    local: &str,
    (at, len): (u64, u64),
    buf: &mut [u8],
) -> Result<(), Found> {
    let lens = [len];
    let mut check = RunCheck::new(&lens, len).map_err(|_| Found::Corrupt)?;
    let mut seen = 0u64;
    let got = store.get(
        local,
        ByteRange::From { start: at, len },
        buf,
        &mut |chunk: &[u8]| {
            seen = seen.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
            check.feed(chunk)
        },
    );
    match got {
        Ok(_) if seen < len => Err(Found::Missing),
        Ok(_) => check.finish().map_err(|_| Found::Corrupt),
        Err(BlobError::Corrupt(_)) => Err(Found::Corrupt),
        Err(BlobError::NotFound | BlobError::InvalidRange) => Err(Found::Missing),
        Err(_) => Err(Found::ReadError),
    }
}
