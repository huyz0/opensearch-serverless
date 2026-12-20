//! The scrub's repair of a bad pinned file (docs/specs/ebs-scrub S4, S5):
//! copy first, then swap. The good pinned files of the bad run are written
//! to their own local keys from the run's file on disk, each checked
//! against its footer as it is written; the bad file is copied again from
//! the object store, or from its holders for a shard on node disks
//! (scrub_peers.rs); only
//! then is the old run released and deleted, under
//! its claim and the named lock. When the extent bound refuses a split
//! file, the run is removed and every pinned file it held is copied again
//! the same way. A file whose copy fails is retried on a backoff.

use std::collections::BTreeMap;
use std::io::Write;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_blob::copy::{RunCheck, local_key};
use oss_blob::{BlobError, BlobResult, BlobStore, ByteRange, CreateOutcome};

use super::{LocalCopies, Step, check_file};
use crate::local_copy::{Owned, ScrubSource, evict, worker};

/// The first wait before a failed repair copy is tried again.
pub const RETRY_FIRST: Duration = Duration::from_secs(60);
/// The longest wait between tries.
pub const RETRY_MAX: Duration = Duration::from_secs(1_800);
/// Failed repairs remembered at most; past it, only a later confirmation
/// that names a dropped file copies it.
const RETRY_BOUND: usize = 4_096;

/// What a repair did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Repair {
    /// Read again under the run's claim, the file was good: a racing write.
    Raced,
    /// The bad file was copied again and the old run removed.
    Repaired,
    /// The old run was removed, but the bad file's copy failed: retried
    /// later.
    Unrepaired,
    /// The run went, or a file pinned since could not be kept: nothing
    /// done, the next cycle looks again.
    Skipped,
}

/// Failed repair copies and when each is tried next.
#[derive(Default)]
pub(super) struct Retries(Mutex<BTreeMap<Owned, (Instant, Duration)>>);

impl Retries {
    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<Owned, (Instant, Duration)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How many wait now.
    pub(super) fn len(&self) -> usize {
        self.lock().len()
    }

    /// Remembers `file` to try again `step` after `now`, at most
    /// [`RETRY_BOUND`] of them.
    fn later(&self, file: Owned, now: Instant, step: Duration) {
        let mut waiting = self.lock();
        if waiting.len() < RETRY_BOUND || waiting.contains_key(&file) {
            // ALLOC: one entry a failed repair, at most RETRY_BOUND.
            waiting.insert(file, (now.checked_add(step).unwrap_or(now), step));
        }
    }
}

impl LocalCopies {
    /// Repairs the bad file a scrub step found; anything but
    /// [`Step::Bad`] is skipped.
    pub fn scrub_repair(&self, step: &Step, now: Instant, buf: &mut [u8]) -> Repair {
        let Step::Bad { run, file, .. } = step else {
            return Repair::Skipped;
        };
        let stats = &self.shared.scrub;
        let (key, offset, len) = run;
        {
            let _run = self.shared.claim(run);
            if !self.extents.runs_of(key).contains(&(*offset, *len)) {
                stats.skipped.fetch_add(1, Relaxed);
                return Repair::Skipped;
            }
            let at = (file.0.saturating_sub(*offset), file.1);
            if check_file(&*self.local, &local_key(key, *offset, *len), at, buf).is_ok() {
                stats.raced.fetch_add(1, Relaxed);
                return Repair::Raced;
            }
        }
        if *file == (*offset, *len) {
            // The run is the bad file itself: its copy goes to the run's
            // own key, so the run is removed first. A run gone meanwhile
            // is let go, not copied.
            if !self.swap_out(run, None) {
                stats.skipped.fetch_add(1, Relaxed);
                return Repair::Skipped;
            }
            return self.copied_or_later(key, *file, now, buf);
        }
        let files = self.pinned_in(key, *offset, *len);
        let mut refused = false;
        // ALLOC: the run's bad files, at most its pinned files.
        let mut bad = vec![*file];
        for good in files.iter().filter(|f| *f != file) {
            match self.split_out(key, (*offset, *len), *good, buf) {
                Ok(()) => {}
                Err(BlobError::CapacityExceeded) => {
                    refused = true;
                    break;
                }
                // Bad too: copied alone like the first.
                Err(BlobError::Corrupt(_)) => bad.push(*good),
                // The run's file is gone or short. A run let go or evicted
                // meanwhile (released before its file is deleted) is
                // skipped; one still held lost its bytes on disk, and the
                // file is copied alone like the first.
                Err(BlobError::NotFound | BlobError::InvalidRange) => {
                    if !self.extents.runs_of(key).contains(&(*offset, *len)) {
                        stats.skipped.fetch_add(1, Relaxed);
                        return Repair::Skipped;
                    }
                    bad.push(*good);
                }
                // Any other failure keeps the run: the next cycle tries again.
                Err(_) => {
                    stats.skipped.fetch_add(1, Relaxed);
                    return Repair::Skipped;
                }
            }
        }
        if refused {
            // The bound refused a split file: remove the run, then copy
            // every pinned file it held again, from where its shard keeps
            // its commits.
            self.swap_out(run, None);
            for good in files.iter().filter(|f| *f != file) {
                if !self.copy_alone(key, *good, buf) {
                    stats.unrepaired.fetch_add(1, Relaxed);
                    // ALLOC: one key a failed repair.
                    stats
                        .retries
                        .later((key.clone(), good.0, good.1), now, RETRY_FIRST);
                }
            }
            return self.copied_or_later(key, *file, now, buf);
        }
        // The bad files first, then the swap, which happens even when a
        // copy failed: the bad bytes stop being served or counted.
        let mut repaired = Repair::Repaired;
        for one in &bad {
            if self.copied_or_later(key, *one, now, buf) == Repair::Unrepaired {
                repaired = Repair::Unrepaired;
            }
        }
        if !self.swap_out(run, Some(&bad)) {
            stats.skipped.fetch_add(1, Relaxed);
            return Repair::Skipped;
        }
        repaired
    }

    /// Copies the bad file `file` of `key` alone, or puts it on the retry
    /// list.
    fn copied_or_later(&self, key: &str, file: (u64, u64), now: Instant, buf: &mut [u8]) -> Repair {
        let stats = &self.shared.scrub;
        if self.copy_alone(key, file, buf) {
            stats.repaired.fetch_add(1, Relaxed);
            Repair::Repaired
        } else if !self.pinned_in(key, file.0, file.1).contains(&file) {
            // Its shard let go meanwhile: nothing to copy again.
            stats.skipped.fetch_add(1, Relaxed);
            Repair::Skipped
        } else {
            stats.unrepaired.fetch_add(1, Relaxed);
            // ALLOC: one key a failed repair.
            stats
                .retries
                .later((key.to_owned(), file.0, file.1), now, RETRY_FIRST);
            Repair::Unrepaired
        }
    }

    /// Tries again every failed repair copy due at `now`: one still pinned
    /// and not held is copied; one no shard pins is forgotten. Returns how
    /// many were copied.
    pub fn scrub_retry(&self, now: Instant, buf: &mut [u8]) -> usize {
        let retries = &self.shared.scrub.retries;
        let due: Vec<(Owned, Duration)> = retries
            .lock()
            .iter()
            .filter(|(_, (at, _))| *at <= now)
            .map(|(file, (_, step))| (file.clone(), *step))
            // ALLOC: the due entries, at most RETRY_BOUND.
            .collect();
        let mut copied = 0usize;
        for (file, step) in due {
            let (key, offset, len) = &file;
            let pinned = self
                .pinned_in(key, *offset, *len)
                .contains(&(*offset, *len));
            if !pinned || self.extents.covering(key, *offset, *len).is_some() {
                retries.lock().remove(&file);
            } else if self.copy_alone(key, (*offset, *len), buf) {
                retries.lock().remove(&file);
                self.shared.scrub.repaired.fetch_add(1, Relaxed);
                copied = copied.saturating_add(1usize);
            } else {
                let next = step.saturating_mul(2).min(RETRY_MAX);
                retries.later(file, now, next);
            }
        }
        copied
    }

    /// Writes the pinned file `(at, len)` of `key` to its own local key
    /// from the local file of the run `(offset, run)` it sits in, checked
    /// against its footer as it is written and synced.
    fn split_out(
        &self,
        key: &str,
        (offset, run): (u64, u64),
        (at, len): (u64, u64),
        buf: &mut [u8],
    ) -> BlobResult<()> {
        // ALLOC: one extent a split file.
        let file: Owned = (key.to_owned(), at, len);
        let _claim = self.shared.claim(&file);
        let local = local_key(key, at, len);
        let was_held = self.extents.runs_of(key).contains(&(at, len));
        match self.local.head(&local)? {
            // Already split: checked again, not trusted.
            Some(m) if m.len == len && was_held => {
                return check_file(&*self.local, &local, (0, len), buf)
                    .map_err(|_| BlobError::Corrupt("a split file left behind is bad"));
            }
            // Left with another length, or unheld: replaced.
            Some(_) => self.local.delete(&local)?,
            None => {}
        }
        self.extents.hold(key, at, len)?;
        let source = local_key(key, offset, run);
        let lens = [len];
        let mut check = RunCheck::new(&lens, len)?;
        let range = ByteRange::From {
            start: at.saturating_sub(offset),
            len,
        };
        let created = self
            .local
            .create_streamed(&local, len, &mut |w: &mut dyn Write| {
                self.local.get(&source, range, buf, &mut |chunk: &[u8]| {
                    check.feed(chunk)?;
                    w.write_all(chunk)
                        .map_err(|_| BlobError::Stream("a split file's write failed"))
                })?;
                check.finish()
            });
        match created {
            Ok(CreateOutcome::Created | CreateOutcome::AlreadyExists) => {
                self.shared.scrub.split.fetch_add(1, Relaxed);
                worker::settle(&file, &self.extents, &self.local, &self.shared);
                Ok(())
            }
            Err(e) => {
                if !was_held {
                    self.extents.release(key, at, len);
                }
                Err(e)
            }
        }
    }

    /// Releases and deletes the run `run` under its claim and the named
    /// lock. With `bad`, only once every file pinned inside it but those
    /// is held under its own key on disk; returns whether it went.
    pub(in crate::local_copy) fn swap_out(&self, run: &Owned, bad: Option<&[(u64, u64)]>) -> bool {
        let (key, offset, len) = run;
        let _run = self.shared.claim(run);
        let named = self
            .shared
            .named
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !self.extents.runs_of(key).contains(&(*offset, *len)) {
            return false;
        }
        if let Some(bad) = bad {
            let alone = |(at, file): (u64, u64)| {
                self.extents.runs_of(key).contains(&(at, file))
                    && self
                        .local
                        .head(&local_key(key, at, file))
                        .is_ok_and(|m| m.is_some_and(|m| m.len == file))
            };
            let pinned = named.pinned_in(key, *offset, *len);
            if !pinned.into_iter().filter(|f| !bad.contains(f)).all(alone) {
                return false;
            }
        }
        self.extents.release(key, *offset, *len);
        evict::delete_all(&self.local, &[local_key(key, *offset, *len)], &self.shared);
        drop(named);
        true
    }

    /// Copies the pinned file `(at, len)` of `key` alone with the bulk
    /// copier, from the object store or, for a shard on node disks, from
    /// its holders (scrub_peers.rs); whether it is held now.
    fn copy_alone(&self, key: &str, (at, len): (u64, u64), buf: &mut [u8]) -> bool {
        // Its source decided before the claim: the look-up may read the
        // index.
        let source = self.holders.scrub_source(key);
        // ALLOC: one extent a repair copy.
        let file: Owned = (key.to_owned(), at, len);
        let _claim = self.shared.claim(&file);
        // A file left at its own key that is not held is not trusted: the
        // copier would take one of the right length as present.
        if !self.extents.runs_of(key).contains(&(at, len))
            && self.local.delete(&local_key(key, at, len)).is_err()
        {
            self.shared.failed.fetch_add(1, Relaxed);
            return false;
        }
        let lens = [len];
        let blob = [self.shared.blob(&file, &lens)];
        let stats = &self.shared.scrub;
        match self
            .holders
            .scrub_copy(&source, &blob, (&self.local, buf), stats)
        {
            Ok(()) => {
                worker::settle(&file, &self.extents, &self.local, &self.shared);
                let held = self.extents.runs_of(key).contains(&(at, len));
                if held && matches!(source, ScrubSource::Peers(_)) {
                    stats.from_peers.fetch_add(1, Relaxed);
                }
                held
            }
            Err(BlobError::Corrupt(_)) => {
                self.shared.corrupt.fetch_add(1, Relaxed);
                false
            }
            Err(_) => {
                self.shared.failed.fetch_add(1, Relaxed);
                false
            }
        }
    }
}
