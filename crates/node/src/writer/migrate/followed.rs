//! The follower shards whose steps landed on this node
//! (`docs/specs/replication` AC-13): no writer holds a follower shard while
//! it follows, so the janitor learns of it here. A landed step names a new
//! manifest, the files it drops are judged by the janitor's sweeps as a
//! writer's would be, and the shard is forgotten once its follow ends here
//! or its manifest is gone.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use super::super::{HeldShard, WriterRole};

/// A follower shard's index name, and a token that changes with each step
/// landed.
type Entry = (String, Arc<[u8]>);

/// Follower shards by index uuid and number.
#[derive(Default)]
pub(in super::super) struct Followed {
    shards: Mutex<HashMap<(String, u32), Entry>>,
}

impl WriterRole {
    /// A follow step landed into `shard` of the follower `name` (`uuid`) at
    /// `term`: its next janitor pass sweeps the shard. At most one entry a
    /// follower shard whose follow ran on this node.
    pub fn follow_landed(&self, name: &str, uuid: &str, shard: u32, term: u64) {
        // ALLOC: one token a landed step; each step lands at a new term.
        let token: Arc<[u8]> = Arc::from(term.to_be_bytes().as_slice());
        // ALLOC: one entry a follower shard, as above.
        let entry = (name.to_owned(), token);
        self.splits
            .followed
            .shards
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            // ALLOC: as above.
            .insert((uuid.to_owned(), shard), entry);
    }

    /// Tells this node's reader and the follower shard's readers that a
    /// follow step landed `manifest` into `shard` of `name` (`uuid`), as a
    /// writer tells them of a commit it publishes. Sent as a takeover's
    /// commit is, to every reader: a follower has no tail overlay to serve
    /// the commits between.
    pub fn follow_published(&self, name: &str, uuid: &str, shard: u32, manifest: &[u8]) {
        if let Some(sink) = self.commits.get() {
            sink.published(name, uuid, shard, manifest, true);
        }
    }

    /// The follow into the index `uuid` ended here: its shards are a
    /// writer's to sweep now.
    pub fn follow_ended(&self, uuid: &str) {
        self.splits
            .followed
            .shards
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(u, _), _| u != uuid);
    }

    /// Forgets `shard` of the follower `uuid`: its manifest is gone, as
    /// when the follower was deleted, so a sweep has nothing to judge and
    /// the shard is not read again.
    pub(in super::super) fn follow_gone(&self, uuid: &str, shard: u32) {
        self.splits
            .followed
            .shards
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            // ALLOC: one key a lookup, on the pass's rare path.
            .remove(&(uuid.to_owned(), shard));
    }

    /// The follower shards whose steps landed here that no writer here
    /// holds, each with its landed step's token as its newest commit.
    pub fn followed_shards(&self) -> Vec<HeldShard> {
        // Copied out first: no writer lock is taken under this one.
        // ALLOC: one entry a follower shard, as above, once a pass.
        let all: Vec<HeldShard> = self
            .splits
            .followed
            .shards
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|((uuid, shard), (name, token))| HeldShard {
                name: name.clone(),
                uuid: uuid.clone(),
                shard: *shard,
                newest: Some(Arc::clone(token)),
            })
            .collect();
        all.into_iter()
            .filter(|s| !self.held(&s.uuid, s.shard))
            .collect()
    }
}
