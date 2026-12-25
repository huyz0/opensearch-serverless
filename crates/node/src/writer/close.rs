//! Letting go of one held shard on purpose, with its head given back: what
//! a stock member does when the Java manager moves the copy away. The
//! serverless node lets go of a shard only when it sleeps, hands it over or
//! loses its lease.

use super::pipelined::quiet_slot;
use super::{WriterRole, lock};

impl WriterRole {
    /// Publishes what shard `shard` of index `uuid` holds, lets go of it
    /// and gives its head back, so a successor takes it at once with every
    /// acknowledged write in the commit it opens. Returns whether the head
    /// was given back.
    ///
    /// A shard whose publish fails is let go of with its head kept: its
    /// writes stay in this node's log, which a successor replays once it
    /// takes the head, after this node's lease is revoked or lapses. A
    /// shard not held is a no-op.
    pub fn close_shard(&self, uuid: &str, shard: u32) -> bool {
        let Some(slot) = self.slot(uuid, shard) else {
            return false;
        };
        // ALLOC: one key, once a close.
        let key = (uuid.to_owned(), shard);
        let (Some(index), Some(publishing), Some(opener)) = (
            self.names.name_of(uuid),
            self.publishing.as_ref(),
            self.opener.as_ref(),
        ) else {
            self.release_lost(&key, &slot);
            return false;
        };
        let max_seq_no = lock(&slot).acked_seq_no();
        if publishing.unpublished(&key, max_seq_no) {
            match self.publish_shard(publishing, &key, &index, &slot, false) {
                Ok(Some((done, max_seq_no))) => {
                    if let Some(t) = self.tail.get() {
                        t.published(&key.0, key.1, max_seq_no);
                    }
                    self.staged(&key.0, key.1, &done.manifest);
                }
                Ok(None) => {}
                Err(reason) => {
                    oss_obs::warn!(
                        "a closed shard was not published; its head is kept",
                        index = index.as_str(),
                        shard = shard,
                        why = reason.as_str()
                    );
                    self.release_lost(&key, &slot);
                    return false;
                }
            }
        }
        let (mut held, quiet) = quiet_slot(&slot);
        // QUIESCED: `quiet_slot` above holds the shard's groups back.
        let published = !publishing.unpublished(&key, held.max_seq_no());
        let term = held.term();
        held.release();
        drop(held);
        self.release(uuid, shard, &slot);
        drop(quiet);
        published && opener.give_back(&index, uuid, shard, term)
    }
}
