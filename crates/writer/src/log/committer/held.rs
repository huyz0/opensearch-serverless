//! The bytes this node's log holds for shards that have not published
//! (docs/specs/ebs-accept, EA-vi design L): each epoch's entries at or
//! above its trim point. Counted by the upkeep, never on a write; on a
//! quorum committer, the epoch being written is rolled once it holds the
//! log's `roll_held_bytes`, so a stuck shard's runs stop growing what its
//! epoch keeps. No request.

use std::sync::atomic::Ordering;

use super::NodeLogCommitter;
use super::backend::Backend;

impl NodeLogCommitter {
    /// The bytes the tracked epochs held for their trim points at the last
    /// upkeep, over-counted by at most one mark an epoch.
    #[must_use]
    pub fn held_bytes(&self) -> u64 {
        self.held.load(Ordering::Relaxed)
    }

    /// Counts the held bytes again, and on a quorum committer asks for the
    /// epoch being written to roll once it holds its log's
    /// `roll_held_bytes`. Returns the count.
    pub fn span_upkeep(&self) -> u64 {
        let (total, current) = {
            let inner = self.lock();
            let mut total = 0u64;
            let mut current = None;
            for (epoch, state) in &inner.epochs {
                let held = state.span.held(state.trim_point(), state.next);
                total = total.saturating_add(held);
                if inner.current == Some(*epoch) && state.writing {
                    current = Some((*epoch, held));
                }
            }
            (total, current)
        };
        self.held.store(total, Ordering::Relaxed);
        if let (Backend::Quorum(log), Some((epoch, held))) = (&self.backend, current) {
            let bound = log.config().roll_held_bytes;
            if bound > 0 && held >= bound {
                log.request_roll(epoch);
            }
        }
        total
    }
}
