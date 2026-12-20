//! What a caller says it could not reach, passed to the replica ahead of
//! its call: a quiet follower whose leader is among them campaigns at once
//! ([ADR 0909] P5).
//!
//! [ADR 0909]: ../../../../../docs/adr/0909-state-groups-sit-on-subsets-and-idle-groups-go-quiet.md

use std::sync::PoisonError;

use oss_state::{Input, NodeId};

use super::Service;

/// The most members a caller may name: a group's voters and learners.
pub const MOST_UNREACHED: usize = 16;

impl Service {
    /// Tells the replica that a caller could not reach `ids` before this
    /// call, and told `place` other members so first; taken with the next
    /// batch, at the earliest place any caller gave.
    pub fn unreached(&self, ids: &[NodeId], place: u32) {
        if ids.is_empty() {
            return;
        }
        let mut q = self
            .shared
            .queues
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        q.unreached.1 = if q.unreached.0.is_empty() {
            place
        } else {
            q.unreached.1.min(place)
        };
        let q = &mut q.unreached;
        for id in ids {
            if q.0.len() < MOST_UNREACHED && !q.0.contains(id) {
                // ALLOC: at most MOST_UNREACHED ids, taken with the next batch.
                q.0.push(*id);
            }
        }
    }
}

// Puts what callers could not reach ahead of the calls of the batch.
pub(super) fn ahead(inputs: &mut Vec<Input>, (unreached, place): (Vec<NodeId>, u32)) {
    if !unreached.is_empty() {
        inputs.push(Input::LeaderUnreached { unreached, place });
    }
}
