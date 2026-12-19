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
    /// call; taken with the next batch.
    pub fn unreached(&self, ids: &[NodeId]) {
        if ids.is_empty() {
            return;
        }
        let mut q = self
            .shared
            .queues
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for id in ids {
            if q.unreached.len() < MOST_UNREACHED && !q.unreached.contains(id) {
                // ALLOC: at most MOST_UNREACHED ids, taken with the next batch.
                q.unreached.push(*id);
            }
        }
    }
}

// Puts what callers could not reach ahead of the calls of the batch.
pub(super) fn ahead(inputs: &mut Vec<Input>, unreached: Vec<NodeId>) {
    if !unreached.is_empty() {
        inputs.push(Input::LeaderUnreached { unreached });
    }
}
