//! The publish pass: which held shards are due, and publishing them, at
//! once when packs are on so that their blobs share a pack.

use std::sync::{Arc, Mutex};

use super::bounded::run_bounded;
use super::publishing::Key;
use super::slot::ShardSlot;
use super::{PublishPass, Publishing, WriterRole, lock};

/// What the pass did for one shard.
type Done = Option<Result<(), String>>;

impl WriterRole {
    /// Publishes each held shard the lazy policy finds due, remembering the
    /// manifest as its newest commit, then writes the registers of staged
    /// commits at their checkpoint age, of shards the tail reports pressed
    /// and, after a roll past a failing peer, of every shard holding writes
    /// the rolled epoch keeps on two copies. A shard that fails stays due
    /// and the pass goes on.
    pub fn publish_due(&self) -> PublishPass {
        let Some(publishing) = &self.publishing else {
            return PublishPass::default();
        };
        let mut pass = self.publish_held(publishing);
        pass.failed.extend(self.checkpoint_staged(publishing));
        pass.failed.extend(self.relieve_pressed(publishing));
        pass.failed.extend(self.publish_after_roll(publishing));
        self.log_tick();
        pass
    }

    /// Publishes the held shards the lazy policy finds due, at most
    /// `pass_threads` at once, and counts them.
    pub(super) fn publish_held(&self, publishing: &Publishing) -> PublishPass {
        // ALLOC: one handle a held shard, once a pass.
        let held: Vec<(Key, Arc<Mutex<ShardSlot>>)> = lock(&self.shards)
            .iter()
            .map(|(k, v)| (k.clone(), Arc::clone(v)))
            .collect();
        let threads = publishing.pass_threads();
        // With one thread each shard decides for itself, as the pass always
        // did; with more, only due shards are handed to threads.
        let work: Vec<_> = if threads > 1 {
            held.into_iter()
                .filter(|(key, slot)| self.due_now(publishing, key, slot))
                .collect()
        } else {
            held
        };
        let mut pass = PublishPass::default();
        for done in run_bounded(&work, threads, |(key, slot)| {
            self.publish_one(publishing, key, slot)
        }) {
            match done {
                None => {}
                Some(Ok(())) => pass.published = pass.published.saturating_add(1),
                Some(Err(reason)) => pass.failed.push(reason),
            }
        }
        pass
    }

    /// Whether `key` is due now and its slot is neither failed nor going:
    /// the first check of [`Self::publish_shard`], and the pass's prefilter.
    pub(super) fn due_now(
        &self,
        publishing: &Publishing,
        key: &Key,
        slot: &Arc<Mutex<ShardSlot>>,
    ) -> bool {
        let held = lock(slot);
        // A sealed slot's commit cannot land: no pass asks until a lift.
        !(held.failed()
            || held.released()
            || held.sealed()
            || !publishing.due(key, held.acked_seq_no()))
    }

    fn publish_one(
        &self,
        publishing: &Publishing,
        key: &Key,
        slot: &Arc<Mutex<ShardSlot>>,
    ) -> Done {
        let index = self.names.name_of(&key.0)?;
        match self.publish_shard(publishing, key, &index, slot, true) {
            Ok(None) => None,
            Ok(Some((done, max_seq_no))) => {
                // Staged before the tail drops what the commit holds, so a
                // reader opening in between finds one or the other.
                self.staged(&key.0, key.1, &done.manifest);
                // A unit grown past its size splits.
                self.offer_split(&index, &key.0, key.1, &done.manifest);
                // A staged commit is not in the register: the tail keeps its
                // records until a register write holds them.
                if !done.staged
                    && let Some(t) = self.tail.get()
                {
                    t.published(&key.0, key.1, max_seq_no);
                }
                Some(Ok(()))
            }
            // ALLOC: error path; one message a failed shard.
            Err(reason) => Some(Err(format!("[{}][{}] {reason}", key.0, key.1))),
        }
    }
}
