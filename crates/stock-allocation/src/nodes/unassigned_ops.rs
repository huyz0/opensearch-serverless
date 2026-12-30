//! The unassigned list's own steps (`RoutingNodes.UnassignedShards`):
//! shuffle, sort, drain, add back, initialize a drained copy, ignore.
//!
//! Ported from `RoutingNodes.java` at 3.10.0 (`shuffle`, `sort`,
//! `drain`, `add`, `ignoreShard` and `initializeShard`).

use std::cmp::Ordering;

use super::{RoutingNodes, Slot};
use crate::changes::Changes;
use crate::copy::Copy;
use crate::error::AllocationError;
use crate::ids::AllocationIds;
use crate::random::{Randomness, shuffle};

impl RoutingNodes {
    /// `unassigned().shuffle()`.
    pub(crate) fn shuffle_unassigned(&mut self, random: &mut dyn Randomness) {
        shuffle(&mut self.unassigned, random);
    }

    /// `unassigned().sort(comparator)`: a stable sort.
    pub(crate) fn sort_unassigned_by(&mut self, compare: impl FnMut(&Copy, &Copy) -> Ordering) {
        self.unassigned.sort_by(compare);
    }

    /// `unassigned().drain()`: every unassigned copy, in order; the list
    /// is left empty (the ignored ones stay ignored).
    pub(crate) fn drain_unassigned(&mut self) -> Vec<Copy> {
        std::mem::take(&mut self.unassigned)
    }

    /// `unassigned().add(shard)`.
    pub(crate) fn push_unassigned(&mut self, copy: Copy) {
        // ALLOC: one entry per copy drained and handed back.
        self.unassigned.push(copy);
    }

    /// `UnassignedIterator.remove`: the copy at `at` leaves the list.
    pub(crate) fn take_unassigned(&mut self, at: usize) -> Copy {
        self.unassigned.remove(at)
    }

    /// `ignoreShard`: the copy waits for a later round. A primary records
    /// `status` as its last allocation status.
    pub(crate) fn ignore_shard(&mut self, copy: Copy, status: u8, changes: &mut Changes) {
        let mut copy = copy;
        if copy.primary()
            && let Some(info) = copy.routing.unassigned_info.as_mut()
            && info.last_allocation_status != status
        {
            info.last_allocation_status = status;
            changes.moved();
        }
        // ALLOC: one entry per copy a round ignores.
        self.ignored.push(copy);
    }

    /// `initializeShard`: an unassigned copy no longer in the list starts
    /// recovering on `node`, under `existing` as its allocation id or a
    /// new one.
    ///
    /// # Errors
    ///
    /// [`AllocationError::Inconsistent`] when `node` is not in the round.
    pub(crate) fn initialize_shard(
        &mut self,
        unassigned: &Copy,
        node: &str,
        existing: Option<&str>,
        size: i64,
        changes: &mut Changes,
        ids: &mut dyn AllocationIds,
    ) -> Result<Slot, AllocationError> {
        if !self.nodes.contains_key(node) {
            return Err(AllocationError::inconsistent(format!(
                "no node [{node}] to put {} on",
                unassigned.shard
            )));
        }
        let new_id = if existing.is_some() {
            String::new()
        } else {
            ids.next_id()
        };
        let initialized = unassigned.initialize(node, existing, new_id, size);
        let slot = self.place(initialized.clone())?;
        self.inactive_shards = self.inactive_shards.saturating_add(1);
        if initialized.primary() {
            self.inactive_primaries = self.inactive_primaries.saturating_add(1);
        }
        self.recovery(&initialized, true)?;
        self.assigned_add(&initialized.shard, slot);
        changes.shard_initialized(&initialized);
        Ok(slot)
    }
}
