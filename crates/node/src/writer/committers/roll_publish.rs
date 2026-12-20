//! Publishing after a roll past a failing peer (docs/specs/ebs-quorum-roll
//! R-d): the rolled epoch's entries are on two copies, own and the
//! remaining peer, until the shards holding them publish. A refresh `-1`
//! shard may not publish for a long time, so once the writer sees its
//! roll count move it notes every held shard with unpublished writes and
//! publishes each at once, whatever its refresh interval. Rolls that keep
//! three copies (held-bytes rolls, returns from a degraded epoch) are not
//! counted in `rolled` and force nothing. Only quorum-log shards are
//! noted, at the pass that sees the roll and again at the next (a write
//! acknowledged in the rolled epoch may settle in its slot in between).
//! No request while no roll happened; one publish a shard a roll after one.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::quorum_peer::AfterRoll;

use super::super::publishing::Key;
use super::super::refresh::Wrote;
use super::super::slot::ShardSlot;
use super::super::{Publishing, WriterRole, lock};

/// What the writer keeps between passes for publishing after rolls.
#[derive(Debug, Default)]
pub(in crate::writer) struct RollPublish {
    /// `serverless.wal.node_log.quorum.publish_on_roll` is off.
    off: AtomicBool,
    /// The quorum log's roll count at the last pass.
    seen: AtomicU64,
    /// A roll was seen at the last pass: this pass notes again, for a
    /// write the roll's epoch acknowledged after the first noting read
    /// its shard.
    again: AtomicBool,
    /// Shards to publish, at most the shards held when a roll was seen.
    forced: Mutex<BTreeSet<Key>>,
    noted: AtomicU64,
    published: AtomicU64,
    failed: AtomicU64,
}

impl RollPublish {
    fn forced(&self) -> MutexGuard<'_, BTreeSet<Key>> {
        self.forced.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets whether a roll past a failing peer publishes at once.
    pub(in crate::writer) fn set_on(&self, on: bool) {
        self.off.store(!on, Ordering::Relaxed);
    }

    /// The counters, and the shards still waiting.
    pub(in crate::writer) fn stats(&self) -> AfterRoll {
        AfterRoll {
            forced: self.noted.load(Ordering::Relaxed),
            published: self.published.load(Ordering::Relaxed),
            failed: self.failed.load(Ordering::Relaxed),
            waiting: u64::try_from(self.forced().len()).unwrap_or(u64::MAX),
        }
    }
}

impl WriterRole {
    /// Publishes every shard noted after a roll past a failing peer,
    /// `flush_threads` at once, noting the held shards with unpublished
    /// writes first when the roll count moved since the last pass. A shard
    /// leaves the list once a publish of it went through or it is gone; a
    /// failed one is tried again at the next pass. The failures, one
    /// message a shard.
    pub(in crate::writer) fn publish_after_roll(&self, publishing: &Publishing) -> Vec<String> {
        let state = &self.committer.rolled;
        let Some(rolled) = self.quorum_log_stats().map(|s| s.rolled) else {
            return Vec::new();
        };
        let before = state.seen.swap(rolled, Ordering::Relaxed);
        if state.off.load(Ordering::Relaxed) {
            state.forced().clear();
            return Vec::new();
        }
        let again = state.again.swap(rolled > before, Ordering::Relaxed);
        if rolled > before || again {
            self.note_unpublished(publishing, rolled > before);
        }
        // ALLOC: one key a noted shard, at most the held shards.
        let keys: Vec<Key> = state.forced().iter().cloned().collect();
        if keys.is_empty() {
            return Vec::new();
        }
        super::super::bounded::run_bounded(&keys, publishing.flush_threads(), |key| {
            match self.publish_rolled(publishing, key) {
                Ok(()) => {
                    state.forced().remove(key);
                    state.published.fetch_add(1, Ordering::Relaxed);
                    None
                }
                Err(reason) => {
                    state.failed.fetch_add(1, Ordering::Relaxed);
                    Some(reason)
                }
            }
        })
        .into_iter()
        .flatten()
        // ALLOC: error path; one message a failed shard.
        .collect()
    }

    /// Notes every held shard on the quorum log with writes no commit in
    /// its register holds; S3-log shards have no entry in a rolled epoch.
    /// A `first` noting counts each shard; the pass after counts only
    /// those it adds.
    fn note_unpublished(&self, publishing: &Publishing, first: bool) {
        let state = &self.committer.rolled;
        // The handles first: no slot lock is taken under the map's.
        // ALLOC: one handle a held shard, twice a roll.
        let held: Vec<(Key, Arc<Mutex<ShardSlot>>)> = lock(&self.shards)
            .iter()
            .map(|(k, v)| (k.clone(), Arc::clone(v)))
            .collect();
        // ALLOC: one key a held shard with unpublished writes, twice a roll.
        let unpublished: Vec<Key> = held
            .into_iter()
            .filter(|(key, slot)| {
                let held = lock(slot);
                !held.released() && held.ebs() && publishing.unpublished(key, held.acked_seq_no())
            })
            .map(|(key, _)| key)
            .collect();
        let mut forced = state.forced();
        let mut added = 0u64;
        for key in unpublished {
            if forced.insert(key) || first {
                added = added.saturating_add(1);
            }
        }
        drop(forced);
        state.noted.fetch_add(added, Ordering::Relaxed);
    }

    /// Writes `key`'s register now: its staged commit when that holds every
    /// acknowledged write, else a full publish. `Ok` once nothing is left
    /// to do for it.
    fn publish_rolled(&self, publishing: &Publishing, key: &Key) -> Result<(), String> {
        let Some(slot) = self.slot(&key.0, key.1) else {
            return Ok(());
        };
        let acked = {
            let held = lock(&slot);
            if held.released() {
                return Ok(());
            }
            held.acked_seq_no()
        };
        if !publishing.unpublished(key, acked) {
            return Ok(());
        }
        let wrote = if publishing
            .staged_through(key)
            .is_some_and(|through| through >= acked)
        {
            self.checkpoint_one(publishing, key, true)?
        } else {
            let Some(index) = self.names.name_of(&key.0) else {
                return Ok(());
            };
            // Copies short or backing off: refused after quiescing the
            // shard, so asked again at a later pass.
            if !publishing.copies_ready(key, &index) {
                // ALLOC: error path; one message a short shard.
                return Err(format!(
                    "[{}][{}] {}",
                    key.0,
                    key.1,
                    oss_writer::publish::PublishError::CopiesShort
                ));
            }
            self.publish_in_full(publishing, key, &index, &slot)?
        };
        if let (Wrote::Flushed | Wrote::Published, Some(tail)) = (wrote, self.tail.get()) {
            tail.relieved(wrote == Wrote::Flushed);
        }
        Ok(())
    }
}
