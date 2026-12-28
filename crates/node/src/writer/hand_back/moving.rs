//! One busy shard moved to the writer placement names: published, its head
//! handed over (or given back) under one quiesce, its writes pointed there.

use super::super::{HandOver, Key, ShardOpener, WriterRole, lock, now_millis};
use super::Moved;
use super::warm::{Warm, waits};

impl WriterRole {
    /// Publishes the shard and hands its head to `to` (or, when `to` did not
    /// prepare it, gives it back) under one quiesce, then points its writes
    /// at `to`. A prepare refused or failed leaves the shard here this pass.
    /// A head that may not have gone leaves the shard asleep, so its next
    /// write reads the head again.
    pub(super) fn move_one(
        &self,
        opener: &dyn ShardOpener,
        key: &Key,
        name: &str,
        to: &str,
    ) -> Moved {
        let Some(slot) = lock(&self.shards).get(key).cloned() else {
            return Moved::Gone;
        };
        if self.splits.is_moving(&key.0, key.1) {
            waits(key, to, "it is splitting", "");
            return Moved::Failed;
        }
        // Before the pause: publish what the shard owes and have the new
        // owner restore it.
        let warm = self.warm_prepare((key, name), to, &slot);
        if matches!(warm, Warm::Skip) {
            return Moved::Failed;
        }
        // The head is read before the pause, so the pause is its swap
        // alone: only this node writes the head while it holds it.
        let read = match &warm {
            Warm::Ready(_) => {
                let term = lock(&slot).term();
                opener.hand_over_read((name, &key.0, key.1), term, to)
            }
            Warm::Cold | Warm::Skip => None,
        };
        // Held across the publish and the hand-over: no group stages between
        // them, so a busy shard is not left owing a commit at the check.
        let pipe = lock(&slot).pipeline();
        let _held_back = pipe.quiesce();
        if let Some(publishing) = &self.publishing
            && let Err(e) = self.publish_owed(publishing, (key, name), &slot)
        {
            waits(
                key,
                to,
                "its publish under the quiesce failed",
                &format!("{e:?}"),
            );
            return Moved::Failed;
        }
        // Held from here to the release: a publish that took its snapshot
        // first lands before the head moves, and one after finds the slot
        // released, so this node writes no commit after its hand-over.
        let gate = self.publishing.as_ref().map(|p| p.gate(key, name));
        let (mut held, quiet) = super::super::pipelined::quiet_slot(&slot);
        if held.asleep() || held.released() || held.failed() {
            return Moved::Gone;
        }
        if self
            .publishing
            .as_ref()
            // QUIESCED: `quiet_slot` above holds the shard's groups back.
            .is_some_and(|p| p.unpublished(key, held.max_seq_no()))
        {
            waits(
                key,
                to,
                "writes are still unpublished after the quiesce",
                "",
            );
            return Moved::Failed;
        }
        // The head goes first, under the slot's lock: no group of the shard
        // runs until the slot says where its writes go.
        let term = held.term();
        let handed = match (&warm, read) {
            // The swap is conditional on the head as read: one written since
            // is not swapped.
            (Warm::Ready(ephemeral), Some(read)) => opener.hand_over(read, (to, ephemeral)),
            _ => HandOver::Cannot,
        };
        // A head that cannot be handed over is given back, as before.
        let head = match handed {
            HandOver::Done(head) => Some(Some(head)),
            HandOver::Unknown => None,
            HandOver::Cannot => opener.give_back(name, &key.0, key.1, term).then_some(None),
        };
        let Some(head) = head else {
            // The release may have landed before its answer was lost: sleep
            // the shard, as a hand-off does, so its next write wakes it by
            // reading the head.
            held.sleep();
            drop(held);
            self.remember_asleep(key, term, now_millis());
            self.release(&key.0, key.1, &slot);
            return Moved::Gone;
        };
        // Read before the release forgets the shard's publisher.
        let generation = self
            .publishing
            .as_ref()
            .and_then(|p| p.last_generation(key))
            .and_then(|g| i64::try_from(g).ok())
            .unwrap_or(-1);
        // ALLOC: one id a shard handed back.
        held.move_to(to.to_owned());
        drop(held);
        self.remember_handed(key, to);
        self.release(&key.0, key.1, &slot);
        // Released: a publish now finds the slot let go. The gate, node-wide
        // without packs, is not held across the call below.
        drop(gate);
        // Told while the shard's writes are still held back.
        self.tell_handed((key, name), to, head, generation);
        drop(quiet);
        Moved::Done
    }
}
