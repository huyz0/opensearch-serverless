//! A held shard's copies in EBS mode (docs/specs/ebs-copy-confirm): the
//! extents a confirmation asks for are pinned before they are copied, so
//! no let-go or eviction deletes them, copied with the holder's own copier
//! (synced creates), and checked to be held and still pinned for the commit
//! before the confirmation.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};
use std::time::Instant;

use oss_blob::ShardCopier;
use oss_blob::copy::local_key;
use oss_blob::{BlobError, BlobStore};
use oss_cluster::pins::{CommitKey, Files, PinRefusal, ShardPins};
use oss_transport::actions::copy_confirm::CopyFile;

use super::named::{Run, held_name};
use super::pin_log::{LogState, Op, Pending, PinFiles};
use super::{LocalCopies, Owned, Shared, evict, held_runs, worker};
use crate::copy_confirm::{CopyFailure, CopyFiles};

#[path = "claim.rs"]
mod claim;
#[path = "let_go.rs"]
mod let_go;
#[path = "shed.rs"]
mod shed;

/// The buffer one holder copy streams through.
const COPY_BUFFER: usize = 64 << 10;

/// The share of the extent bound the held shards' pins may take, in
/// percent: the rest stays for the copies of the shards this node reads.
pub(super) const PINNED_PERCENT: usize = 70;

fn failure(refusal: PinRefusal) -> CopyFailure {
    match refusal {
        PinRefusal::Stale => CopyFailure::Stale,
        PinRefusal::NeedWhole => CopyFailure::NeedWhole,
        PinRefusal::TooManyTerms => CopyFailure::NoRoom,
    }
}

/// One held shard's pins and where its log stands.
#[derive(Default)]
pub(super) struct Held {
    pub(super) pins: ShardPins<Run>,
    /// The bytes `pins` pins, each extent once.
    bytes: u64,
    log: LogState,
    /// The shard's index name, from a writer's request or the log.
    index: Option<Arc<str>>,
    /// When a confirmation for it was last answered; `None`: not since start.
    touched: Option<Instant>,
}

/// The held shards' pinned sets, and the entries they store in all.
#[derive(Default)]
pub(super) struct Pins {
    pub(super) by_shard: HashMap<String, Held>,
    pub(super) stored: usize,
    /// The bytes every held shard pins, each shard's extents once.
    pub(super) bytes: u64,
    /// By shard, the confirmations being answered: never shed meanwhile.
    answering: HashMap<String, u32>,
}

impl Pins {
    /// Whether `shard` still pins `key`.
    pub(super) fn keeps(&self, shard: &str, key: CommitKey) -> bool {
        self.by_shard.get(shard).is_some_and(|h| h.pins.keeps(key))
    }
}

/// The bytes `pins` pins, each extent once.
fn pinned_bytes(pins: &ShardPins<Run>) -> u64 {
    pins.pinned().iter().map(|run| run.2).sum()
}

/// Every extent `pins` pins, borrowed from `pinned`, as `Named` takes them.
fn borrowed(pinned: &BTreeSet<Run>) -> Vec<(&str, u64, u64)> {
    // ALLOC: one borrowed entry an extent the shard pins.
    pinned.iter().map(|(k, o, l)| (&**k, *o, *l)).collect()
}

/// Replays the pin logs of `files` into `shared` before any copy or
/// eviction: every held shard's pins named again under its held name, with
/// no cap (the pins were taken within it). Returns the logs cut short.
///
/// # Errors
///
/// A log could not be read, cut or removed.
pub(super) fn restore(files: &PinFiles, shared: &Shared) -> std::io::Result<u64> {
    let replayed = files.replay()?;
    let mut named = shared.named.lock().unwrap_or_else(PoisonError::into_inner);
    let mut pins = shared.pins.lock().unwrap_or_else(PoisonError::into_inner);
    for (shard, index, replayed_pins, log) in replayed.shards {
        let pinned = replayed_pins.pinned();
        let name = held_name(&shard);
        if named.pin(&name, &borrowed(&pinned), usize::MAX).is_none() {
            // More pins than the index holds now: the bound shrank. Given
            // up, so a writer's increment is answered `NeedWhole`.
            files.remove(&shard)?;
            shared.discarded.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        // The keys the named extents hold, shared with the pins.
        let mut shared_keys = ShardPins::new();
        for (key, set) in replayed_pins.each() {
            shared_keys.restore(key, set.iter().map(|(k, o, l)| (named.intern(k), *o, *l)));
        }
        pins.stored = pins.stored.saturating_add(shared_keys.stored());
        let bytes = pinned_bytes(&shared_keys);
        pins.bytes = pins.bytes.saturating_add(bytes);
        // ALLOC: one entry a held shard, bounded by the pins' share of the index.
        pins.by_shard.insert(
            shard,
            Held {
                pins: shared_keys,
                bytes,
                log,
                index: index.map(Arc::from),
                touched: None,
            },
        );
    }
    shared
        .discarded
        .fetch_add(replayed.discarded, Ordering::Relaxed);
    Ok(replayed.torn)
}

impl LocalCopies {
    /// The pins' share of the extent bound.
    pub(super) fn pin_cap(&self) -> usize {
        self.extents.max_len().saturating_mul(PINNED_PERCENT) / 100
    }

    /// Pins `files` for `shard` at `key`, names what the shard pins now,
    /// logs the change, and lets go of what it no longer pins, deleting
    /// under the named lock. Past the pins' share of the bound, in extents
    /// named or in entries the sets store, keeps only what the request's
    /// generation did not release. Returns every extent `key`'s set holds,
    /// the base's included, and the log's append to fsync before the
    /// copies count.
    fn pin(
        &self,
        (shard, index): (&str, Option<&str>),
        key: CommitKey,
        shape: Files,
        files: &[CopyFile],
    ) -> Result<(Vec<Run>, Option<Pending>), CopyFailure> {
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
        let held = pins.by_shard.entry(shard.to_owned()).or_default();
        if held.index.is_none() && index.is_some() {
            // ALLOC: the index name, once a held shard.
            held.index = index.map(Arc::from);
            // A log started without the name (before writers sent it) is
            // rewritten with it by this request's change.
            held.log.stale |= held.log.len > 0;
        }
        let others = pins.stored.saturating_sub(held.pins.stored());
        let mut next = held.pins.clone();
        let mut result = next
            .apply(key, shape, &runs)
            .refused
            .map_or(Ok(()), |r| Err(failure(r)));
        let unnamed = if others.saturating_add(next.stored()) > cap {
            None
        } else {
            named.pin(&name, &borrowed(&next.pinned()), cap)
        };
        let unnamed = unnamed.unwrap_or_else(|| {
            // Past the share: only the release stands.
            next = held.pins.clone();
            next.release_below(key.generation);
            result = Err(CopyFailure::NoRoom);
            named
                .pin(&name, &borrowed(&next.pinned()), usize::MAX)
                .unwrap_or_default()
        });
        let op = if result.is_ok() {
            Some(Op::Apply(key, shape, runs))
        } else {
            (next.sets() != held.pins.sets()).then_some(Op::Release(key.generation))
        };
        let pending = match op.map(|op| {
            self.pin_files
                .record((shard, held.index.as_deref()), &mut held.log, &op, &next)
        }) {
            None => None,
            Some(Ok(pending)) => pending,
            Some(Err(_)) => {
                // Not on disk: the pins stay as they were, and what this
                // request named is let go.
                let back = named
                    .pin(&name, &borrowed(&held.pins.pinned()), usize::MAX)
                    .unwrap_or_default();
                if held.pins.is_empty() {
                    pins.by_shard.remove(shard);
                }
                let names = evict::let_go(&named, &back, &self.extents);
                evict::delete_all(&self.local, &names, &self.shared);
                self.shared.failed.fetch_add(1, Ordering::Relaxed);
                // A refusal stays one: the writer acts on it either way.
                return Err(result.err().unwrap_or(CopyFailure::Failed));
            }
        };
        held.pins = next;
        pins.stored = others.saturating_add(held.pins.stored());
        let bytes = pinned_bytes(&held.pins);
        pins.bytes = pins.bytes.saturating_sub(held.bytes).saturating_add(bytes);
        held.bytes = bytes;
        // ALLOC: one run an extent of the key's set, keys shared.
        let set: Vec<Run> = held
            .pins
            .set(key)
            .map(|s| s.iter().cloned().collect())
            .unwrap_or_default();
        if held.pins.is_empty() {
            let logged = held.log.len > 0;
            pins.by_shard.remove(shard);
            if logged {
                // Replays to nothing: removed now if it can be, else at start.
                let _ = self.pin_files.remove(shard);
            }
        }
        let names = evict::let_go(&named, &unnamed, &self.extents);
        evict::delete_all(&self.local, &names, &self.shared);
        result.map(|()| (set, pending))
    }

    /// Marks `shard`'s log stale after a failed fsync: the next change
    /// rewrites it whole.
    fn stale(&self, shard: &str) {
        let mut pins = self
            .shared
            .pins
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(held) = pins.by_shard.get_mut(shard) {
            held.log.stale = true;
        }
    }

    /// Whether the run held over `extent` is on disk: claimed, so no copy
    /// of it is running, and still held.
    pub(super) fn on_disk(&self, extent: &Owned, held: (u64, u64)) -> bool {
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

    /// Copies one pinned run of `files` unless held and on disk. Every
    /// file is durable: copied here or by the worker through a synced
    /// create, or synced at start.
    fn copy_pinned(
        &self,
        (shard, commit): (&str, CommitKey),
        (extent, files): (&Owned, &[u64]),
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
        // Its Lucene files, each checked against its own footer.
        let blob = [self.shared.blob(extent, files)];
        let mut copied = self.full(self.holder.copy(&blob, &self.local, buf), *len);
        if copied == Err(BlobError::CapacityExceeded)
            && evict::make_room(&name, *len, (&self.local, &self.extents), &self.shared)
        {
            copied = self.full(self.holder.copy(&blob, &self.local, buf), *len);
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
            Err(BlobError::Corrupt(_)) => {
                self.shared.corrupt.fetch_add(1, Ordering::Relaxed);
                Err(CopyFailure::Failed)
            }
            Err(_) => {
                self.shared.failed.fetch_add(1, Ordering::Relaxed);
                Err(CopyFailure::Failed)
            }
        }
    }

    /// `copied`, with a failure while the filesystem has less than `len`
    /// free taken as no room (ENOSPC reads as unavailable).
    fn full<T>(&self, copied: Result<T, BlobError>, len: u64) -> Result<T, BlobError> {
        match copied {
            Err(BlobError::Unavailable) if self.short_of(len) => Err(BlobError::CapacityExceeded),
            other => other,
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

    /// The shards this process keeps pinned sets of, as the holdings
    /// record names them, each with its index name when known: what a
    /// restarted process records before it confirms anything, and what a
    /// drain evacuates. A shard with a pin counts even if a file of its set
    /// is missing, so the record errs towards more repair.
    pub fn held_shards(&self) -> Vec<(String, Option<Arc<str>>)> {
        let pins = self
            .shared
            .pins
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        pins.by_shard
            .iter()
            .filter(|(_, held)| !held.pins.is_empty())
            .map(|(shard, held)| (shard.clone(), held.index.clone()))
            // ALLOC: one name a held shard, once a walk.
            .collect()
    }

    /// The sets `shard`'s pins keep at `generation` or above, each with its
    /// key and its extents sorted: commits a writer may still publish
    /// counting this node, which a drain has other holders keep too.
    pub fn sets_from(&self, shard: &str, generation: u64) -> Vec<(CommitKey, Arc<[CopyFile]>)> {
        let pins = self
            .shared
            .pins
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(held) = pins.by_shard.get(shard) else {
            return Vec::new();
        };
        held.pins
            .each()
            .filter(|(key, _)| key.generation >= generation)
            .map(|(key, set)| {
                let files: Arc<[CopyFile]> = set
                    .iter()
                    .map(|(blob, offset, len)| CopyFile {
                        key: blob.to_string(),
                        offset: *offset,
                        len: *len,
                    })
                    // ALLOC: one extent of a kept set, bounded by the pins' share.
                    .collect();
                (key, files)
            })
            // ALLOC: at most the shard's kept sets, a few.
            .collect()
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
                pins.stored = pins.stored.saturating_sub(gone.pins.stored());
                pins.bytes = pins.bytes.saturating_sub(gone.bytes);
                if gone.log.len > 0 {
                    // A log left behind replays the pins at start: kept,
                    // not lost.
                    let _ = self.pin_files.remove(shard);
                }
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
        (shard, index): (&str, Option<&str>),
        key: CommitKey,
        shape: Files,
        files: &[CopyFile],
    ) -> Result<(), CopyFailure> {
        if self.past_flood() {
            // No GET and no pin changed (docs/specs/ebs-disk-weights).
            self.shared.refused.fetch_add(1, Ordering::Relaxed);
            return Err(CopyFailure::NoRoom);
        }
        // Every extent the commit's set holds: an increment's base too, so
        // a base whose copy never finished is copied now.
        let (set, pending) = self.pin((shard, index), key, shape, files)?;
        if let Some(pending) = pending
            && self.pin_files.sync(pending).is_err()
        {
            self.stale(shard);
            self.shared.failed.fetch_add(1, Ordering::Relaxed);
            return Err(CopyFailure::Failed);
        }
        // ALLOC: one copy buffer a confirmation in flight, bounded by the
        // threads that answer them.
        let mut buf = vec![0u8; COPY_BUFFER];
        // Touching files not on disk yet, one GET a run.
        for (run, files) in held_runs::runs(&self.not_on_disk(&set)) {
            self.copy_pinned((shard, key), (&run, &files), &mut buf)?;
        }
        if self.kept(shard, key, &set) {
            Ok(())
        } else {
            Err(CopyFailure::Busy)
        }
    }

    fn release(&self, shard: &str, generation: u64) -> Result<(), CopyFailure> {
        self.drop_below(shard, generation)
    }

    fn begin(&self, shard: &str) {
        self.begin_answer(shard);
    }

    fn end(&self, shard: &str) {
        self.end_answer(shard);
    }
}
