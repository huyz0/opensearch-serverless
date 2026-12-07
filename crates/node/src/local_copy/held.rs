//! A held shard's copies in EBS mode (docs/specs/ebs-copy-confirm): the
//! extents a confirmation asks for are pinned before they are copied, so
//! no let-go or eviction deletes them, copied with the holder's own copier
//! (synced creates), and checked to be held and still pinned for the commit
//! before the confirmation.

use std::collections::HashMap;
use std::sync::PoisonError;
use std::sync::atomic::Ordering;

use oss_blob::ShardCopier;
use oss_blob::copy::{Blob, local_key};
use oss_blob::{BlobError, BlobStore};
use oss_cluster::pins::{CommitKey, Files, PinRefusal, ShardPins};
use oss_transport::actions::copy_confirm::CopyFile;

use super::named::{Run, held_name};
use super::{LocalCopies, Owned, Shared, evict, worker};
use crate::copy_confirm::{CopyFailure, CopyFiles};

/// The buffer one holder copy streams through.
const COPY_BUFFER: usize = 64 << 10;

/// The share of the extent bound the held shards' pins may take, in
/// percent: the rest stays for the copies of the shards this node reads.
pub(super) const PINNED_PERCENT: usize = 70;

/// One extent claimed for copying; let go, with every waiter woken, when
/// dropped.
pub(super) struct Claim<'a> {
    shared: &'a Shared,
    extent: Owned,
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        self.shared
            .copying
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.extent);
        self.shared.copied_one.notify_all();
    }
}

impl Shared {
    /// Claims `extent` for copying, waiting while another copy of it runs,
    /// so a copy that fails cannot give back the index slot of one that
    /// succeeded.
    pub(super) fn claim(&self, extent: &Owned) -> Claim<'_> {
        let mut copying = self.copying.lock().unwrap_or_else(PoisonError::into_inner);
        while copying.contains(extent) {
            copying = self
                .copied_one
                .wait(copying)
                .unwrap_or_else(PoisonError::into_inner);
        }
        // ALLOC: one extent a copy in flight, bounded by the copying threads.
        copying.insert(extent.clone());
        Claim {
            shared: self,
            // ALLOC: the claimed extent, once a copy.
            extent: extent.clone(),
        }
    }
}

fn failure(refusal: PinRefusal) -> CopyFailure {
    match refusal {
        PinRefusal::Stale => CopyFailure::Stale,
        PinRefusal::NeedWhole => CopyFailure::NeedWhole,
        PinRefusal::TooManyTerms => CopyFailure::NoRoom,
    }
}

/// The held shards' pinned sets, and the entries they store in all.
#[derive(Default)]
pub(super) struct Pins {
    by_shard: HashMap<String, ShardPins<Run>>,
    stored: usize,
}

impl Pins {
    /// Whether `shard` still pins `key`.
    pub(super) fn keeps(&self, shard: &str, key: CommitKey) -> bool {
        self.by_shard.get(shard).is_some_and(|p| p.keeps(key))
    }
}

/// The extent a run names, owning its key.
fn owned(run: &Run) -> Owned {
    // ALLOC: one key an extent copied, bounded by the request's files.
    (run.0.to_string(), run.1, run.2)
}

impl LocalCopies {
    /// The pins' share of the extent bound.
    fn pin_cap(&self) -> usize {
        self.extents.max_len().saturating_mul(PINNED_PERCENT) / 100
    }

    /// Pins `files` for `shard` at `key`, names what the shard pins now,
    /// and lets go of what it no longer does, deleting under the named lock.
    /// Past the pins' share of the bound, in extents named or in entries the
    /// sets store, keeps only what the request's generation did not release.
    /// Returns every extent `key`'s set holds, the base's included.
    fn pin(
        &self,
        shard: &str,
        key: CommitKey,
        shape: Files,
        files: &[CopyFile],
    ) -> Result<Vec<Run>, CopyFailure> {
        let name = held_name(shard);
        let cap = self.pin_cap();
        let mut named = self
            .shared
            .named
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // ALLOC: one run an extent of the request, at most 256, keys shared
        // with the named extents where named.
        let runs: Vec<Run> = files
            .iter()
            .map(|f| (named.intern(&f.key), f.offset, f.len))
            .collect();
        let mut pins = self
            .shared
            .pins
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let pins = &mut *pins;
        // ALLOC: one entry a held shard, bounded by the pins' share of the index.
        let entry = pins.by_shard.entry(shard.to_owned()).or_default();
        let old = entry.stored();
        entry.release_below(key.generation);
        let before = entry.clone();
        let mut result = entry
            .apply(key, shape, &runs)
            .refused
            .map_or(Ok(()), |r| Err(failure(r)));
        let stored = pins
            .stored
            .saturating_sub(old)
            .saturating_add(entry.stored());
        let pinned = entry.pinned();
        // ALLOC: one borrowed entry an extent the shard pins.
        let borrowed: Vec<(&str, u64, u64)> =
            pinned.iter().map(|(k, o, l)| (&**k, *o, *l)).collect();
        let named_now = if stored > cap {
            None
        } else {
            named.pin(&name, &borrowed, cap)
        };
        let unnamed = match named_now {
            Some(unnamed) => unnamed,
            None => {
                *entry = before;
                result = Err(CopyFailure::NoRoom);
                let kept = entry.pinned();
                // ALLOC: one borrowed entry an extent the shard still pins.
                let borrowed: Vec<(&str, u64, u64)> =
                    kept.iter().map(|(k, o, l)| (&**k, *o, *l)).collect();
                named.pin(&name, &borrowed, usize::MAX).unwrap_or_default()
            }
        };
        pins.stored = pins
            .stored
            .saturating_sub(old)
            .saturating_add(entry.stored());
        // ALLOC: one run an extent of the key's set, keys shared.
        let set: Vec<Run> = entry
            .set(key)
            .map(|s| s.iter().cloned().collect())
            .unwrap_or_default();
        if entry.is_empty() {
            pins.by_shard.remove(shard);
        }
        let names = evict::let_go(&named, &unnamed, &self.extents);
        evict::delete_all(&self.local, &names, &self.shared);
        result.map(|()| set)
    }

    /// Whether the run held over `extent` is on disk: claimed, so no copy
    /// of it is running, and still held.
    fn on_disk(&self, extent: &Owned, held: (u64, u64)) -> bool {
        let (key, offset, len) = extent;
        let run = (key.clone(), held.0, held.1);
        // A wider run's copy may still be running: wait for it. Claims go
        // from an extent to a wider one only, so they cannot wait in a ring.
        let _wider = (run != *extent).then(|| self.shared.claim(&run));
        self.extents.covering(key, *offset, *len) == Some(held)
            && self
                .local
                .head(&local_key(key, held.0, held.1))
                .is_ok_and(|m| m.is_some_and(|m| m.len == held.1))
    }

    /// Copies one pinned extent unless held and on disk. Every file is
    /// durable: copied here or by the worker through a synced create, or
    /// synced at start.
    fn copy_pinned(
        &self,
        (shard, commit): (&str, CommitKey),
        extent: &Owned,
        buf: &mut [u8],
    ) -> Result<(), CopyFailure> {
        let (key, offset, len) = extent;
        let _claim = self.shared.claim(extent);
        if !self.keeps(shard, commit) {
            // Superseded while waiting for the claim: no GET for a commit
            // that cannot count.
            return Err(CopyFailure::Busy);
        }
        let name = held_name(shard);
        if let Some(held) = self.extents.covering(key, *offset, *len)
            && self.on_disk(extent, held)
        {
            return Ok(());
        }
        let blob = [Blob::extent(key, *offset, *len)];
        let mut copied = self.holder.copy(&blob, &self.local, buf);
        if copied == Err(BlobError::CapacityExceeded)
            && evict::make_room(&name, *len, (&self.local, &self.extents), &self.shared)
        {
            copied = self.holder.copy(&blob, &self.local, buf);
        }
        match copied {
            Ok(report) => {
                let s = &self.shared;
                let count = u64::try_from(report.copied).unwrap_or(u64::MAX);
                s.copied.fetch_add(count, Ordering::Relaxed);
                s.bytes.fetch_add(report.bytes, Ordering::Relaxed);
                // Let go while it was copied (a later generation released
                // it): do not keep a file nothing names.
                worker::settle(extent, &self.extents, &self.local, &self.shared);
                Ok(())
            }
            Err(BlobError::CapacityExceeded) => {
                self.shared.refused.fetch_add(1, Ordering::Relaxed);
                Err(CopyFailure::NoRoom)
            }
            Err(_) => {
                self.shared.failed.fetch_add(1, Ordering::Relaxed);
                Err(CopyFailure::Failed)
            }
        }
    }

    /// Whether `shard` still pins `key`.
    fn keeps(&self, shard: &str, key: CommitKey) -> bool {
        self.shared
            .pins
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .keeps(shard, key)
    }

    /// Whether every extent of `set` is held and `shard` still pins `key`,
    /// so a confirmation may count it.
    fn kept(&self, shard: &str, key: CommitKey, set: &[Run]) -> bool {
        let _named = self
            .shared
            .named
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.keeps(shard, key)
            && set
                .iter()
                .all(|(k, o, l)| self.extents.covering(k, *o, *l).is_some())
    }

    /// Gives up every pin of `shard` (a drain or repair let it go) and
    /// lets go of the extents nothing else names.
    pub fn release_held(&self, shard: &str) {
        let name = held_name(shard);
        let mut named = self
            .shared
            .named
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        {
            let mut pins = self
                .shared
                .pins
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(gone) = pins.by_shard.remove(shard) {
                pins.stored = pins.stored.saturating_sub(gone.stored());
            }
        }
        let unnamed = named.pin(&name, &[], usize::MAX).unwrap_or_default();
        let names = evict::let_go(&named, &unnamed, &self.extents);
        evict::delete_all(&self.local, &names, &self.shared);
    }
}

impl CopyFiles for LocalCopies {
    fn copy(
        &self,
        shard: &str,
        key: CommitKey,
        shape: Files,
        files: &[CopyFile],
    ) -> Result<(), CopyFailure> {
        // Every extent the commit's set holds: an increment's base too, so
        // a base whose copy never finished is copied now.
        let set = self.pin(shard, key, shape, files)?;
        // ALLOC: one copy buffer a confirmation in flight, bounded by the
        // threads that answer them.
        let mut buf = vec![0u8; COPY_BUFFER];
        for run in &set {
            self.copy_pinned((shard, key), &owned(run), &mut buf)?;
        }
        if self.kept(shard, key, &set) {
            Ok(())
        } else {
            Err(CopyFailure::Busy)
        }
    }
}
