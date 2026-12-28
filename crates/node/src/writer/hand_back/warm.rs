//! The warm move: the holder publishes what a shard owes while its writes
//! go on, and asks the new owner to prepare the shard, before the pause.
//! Docs: docs/specs/placement-warm-move.

use std::sync::{Arc, Mutex};

use oss_format::ShardHead;

use super::super::publishing::Publishing;
use super::super::{Key, PrepareOutcome, ShardSlot, WriterRole, lock};

/// What a prepare left the move to do.
pub(super) enum Warm {
    /// The new owner prepared the shard: its process's ephemeral id.
    Ready(String),
    /// The new owner does not know the action: the shard moves cold.
    Cold,
    /// The new owner refused, the call failed, or the publish did: the
    /// shard does not move this pass.
    Skip,
}

impl WriterRole {
    /// Publishes what the shard owes, if anything: answers the register
    /// generation published, `Ok(None)` when nothing was owed or the
    /// commit was staged.
    ///
    /// # Errors
    ///
    /// The publish failing.
    pub(super) fn publish_owed(
        &self,
        publishing: &Publishing,
        (key, name): (&Key, &str),
        slot: &Arc<Mutex<ShardSlot>>,
    ) -> Result<Option<u64>, String> {
        let max_seq_no = lock(slot).acked_seq_no();
        if !publishing.unpublished(key, max_seq_no) {
            return Ok(None);
        }
        let Some((done, max_seq_no)) = self.publish_shard(publishing, key, name, slot, false)?
        else {
            return Ok(None);
        };
        if let Some(t) = self.tail.get() {
            t.published(&key.0, key.1, max_seq_no);
        }
        self.staged(&key.0, key.1, &done.manifest);
        Ok((!done.staged).then_some(done.generation))
    }

    /// The first half of a warm move, while the shard's writes go on: its
    /// owed commit published, and the new owner `to` asked to prepare it.
    pub(super) fn warm_prepare(
        &self,
        (key, name): (&Key, &str),
        to: &str,
        slot: &Arc<Mutex<ShardSlot>>,
    ) -> Warm {
        let generation = match &self.publishing {
            Some(publishing) => match self.publish_owed(publishing, (key, name), slot) {
                Ok(generation) => generation.unwrap_or(0),
                Err(e) => {
                    waits(
                        key,
                        to,
                        "its publish before the move failed",
                        &format!("{e:?}"),
                    );
                    return Warm::Skip;
                }
            },
            None => 0,
        };
        let term = lock(slot).term();
        let generation = i64::try_from(generation).unwrap_or(i64::MAX);
        // The readers this node pushes the shard to go with it, so `to`
        // pushes its commits to them too.
        let readers = self.open_readers(name, key.1);
        match self
            .routes
            .prepare_remote(to, (name, &key.0), key.1, term, generation, readers)
        {
            PrepareOutcome::Ready(ephemeral_id) => Warm::Ready(ephemeral_id),
            PrepareOutcome::Unsupported => Warm::Cold,
            PrepareOutcome::Refused(why) => {
                waits(key, to, "the new owner refused to prepare it", &why);
                Warm::Skip
            }
            PrepareOutcome::Failed(why) => {
                waits(key, to, "asking the new owner to prepare it failed", &why);
                Warm::Skip
            }
        }
    }

    /// Tells the new owner `to` that the shard's head, as `head` (the one
    /// written, or `None` when the shard was given back), was handed to it,
    /// with the register at `generation` (-1 unknown): it opens the shard
    /// from its standby before the writes held back reach it, reading
    /// neither the head nor the register. Its answer changes nothing here:
    /// a shard it did not open opens on its next write.
    pub(super) fn tell_handed(
        &self,
        (key, name): (&Key, &str),
        to: &str,
        head: Option<ShardHead>,
        generation: i64,
    ) {
        if let Some(head) = head.and_then(|h| h.to_bytes().ok()) {
            self.routes
                .handed_remote(to, (name, &key.0), key.1, &head, generation);
        }
    }

    /// The node this node handed shard `shard` of index `uuid` to within
    /// the last `HANDED_KEEP_MILLIS`, from memory: no head is read.
    pub(in crate::writer) fn handed_lately(&self, uuid: &str, shard: u32) -> Option<String> {
        let handed = lock(&self.hand_back.handed);
        if handed.is_empty() {
            return None;
        }
        let now = super::now_millis();
        // ALLOC: one key a lookup, only once something was handed back.
        handed
            .get(&(uuid.to_owned(), shard))
            .filter(|(_, until)| *until > now)
            .map(|(to, _)| to.clone())
    }
}

/// Logs why the shard `key` stays on this node this pass instead of moving
/// to `to`: it is tried again after a back-off that doubles each time, so a
/// join that never takes its share says why. At most [`PER_PASS`](super::PER_PASS) lines a
/// refresh.
pub(super) fn waits(key: &Key, to: &str, why: &str, detail: &str) {
    oss_obs::info!(
        "a busy shard stays for now",
        index_uuid = key.0.as_str(),
        shard = key.1,
        to = to,
        why = why,
        detail = detail
    );
}
