//! Letting go of one held shard on purpose, with its head given back: what
//! a stock member does when the Java manager moves the copy away. The
//! serverless node lets go of a shard only when it sleeps, hands it over,
//! is evicted for room or loses its lease; this is eviction's give-back for
//! a named shard, with what it holds published first.

use super::pipelined::quiet_slot;
use super::{WriterRole, lock};

/// What [`WriterRole::close_shard`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Closed {
    /// The shard was let go of and its head given back: a successor takes
    /// it at once, every acknowledged write in its register.
    GivenBack,
    /// This node neither held the shard nor kept it asleep.
    NotHeld,
    /// The shard is still held, its head this node's: something was not
    /// published yet, a write raced the close, or the shard is failing,
    /// splitting or pinned. Closing again later may give it back.
    Kept(String),
    /// The shard was let go of but the head was not given back (it moved,
    /// or the answer was lost): it is remembered asleep, so this node's next
    /// write reads the head again, and a successor takes it once this
    /// node's lease is revoked or lapses, replaying this node's log.
    Released,
}

impl WriterRole {
    /// Publishes shard `shard` of index `uuid` in full (a publish not only
    /// due writes its register, staged commits included), then, with its groups held back and
    /// nothing acknowledged left unpublished, gives its head back and lets
    /// go of it. A shard that cannot be closed so is kept held and named
    /// why; a shard asleep here has its head given back at its term.
    pub fn close_shard(&self, uuid: &str, shard: u32) -> Closed {
        let Some(slot) = self.slot(uuid, shard) else {
            return self.close_asleep(uuid, shard);
        };
        // ALLOC: one key, once a close.
        let key = (uuid.to_owned(), shard);
        let (Some(index), Some(publishing), Some(opener)) = (
            self.names.name_of(uuid),
            self.publishing.as_ref(),
            self.opener.as_ref(),
        ) else {
            return Closed::Kept("this node does not publish or open shards".to_owned());
        };
        if self.pinned(uuid) || self.splits.is_moving(uuid, shard) {
            return Closed::Kept("the shard is pinned or splitting".to_owned());
        }
        let max_seq_no = lock(&slot).acked_seq_no();
        if publishing.unpublished(&key, max_seq_no) {
            match self.publish_shard(publishing, &key, &index, &slot, false) {
                Ok(Some((done, max_seq_no))) => {
                    if !done.staged
                        && let Some(t) = self.tail.get()
                    {
                        t.published(&key.0, key.1, max_seq_no);
                    }
                    self.staged(&key.0, key.1, &done.manifest);
                }
                Ok(None) => {}
                Err(reason) => return Closed::Kept(reason),
            }
        }
        let (mut held, quiet) = quiet_slot(&slot);
        if held.asleep()
            || held.released()
            || held.failed()
            // QUIESCED: `quiet_slot` above holds the shard's groups back.
            || publishing.unpublished(&key, held.max_seq_no())
        {
            return Closed::Kept(
                "a write raced the close, or the shard is failing or let go of".to_owned(),
            );
        }
        held.sleep();
        let term = held.term();
        // The head goes first, while the shard's groups are held back, as
        // eviction does: a write queued behind the close finds the shard
        // asleep and reads the head again.
        let given = opener.give_back(&index, uuid, shard, term);
        drop(held);
        if !given {
            self.remember_asleep(&key, term, super::now_millis());
        }
        self.release(uuid, shard, &slot);
        drop(quiet);
        if given {
            Closed::GivenBack
        } else {
            Closed::Released
        }
    }

    /// The head of a shard asleep here given back at the term it slept at.
    fn close_asleep(&self, uuid: &str, shard: u32) -> Closed {
        let (Some(index), Some(opener)) = (self.names.name_of(uuid), self.opener.as_ref()) else {
            return Closed::NotHeld;
        };
        let Some(slept) = self.take_asleep(uuid, shard) else {
            return Closed::NotHeld;
        };
        if opener.give_back(&index, uuid, shard, slept.term) {
            Closed::GivenBack
        } else {
            Closed::Released
        }
    }
}
