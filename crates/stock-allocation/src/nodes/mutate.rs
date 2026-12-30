//! Moving copies: start, fail, relocate, and the steps they share.
//!
//! Ported from `RoutingNodes.java` at 3.10.0: `startShard`, `failShard`,
//! `relocateShard`, `unassignPrimaryAndPromoteActiveReplicaIfExists` and
//! the private steps (`started`, `cancelRelocation`, `remove`,
//! `removeRelocationSource`, `reinitReplica`, `updateAssigned`,
//! `moveToUnassigned`, `movePrimaryToUnassignedAndDemoteToReplica`).

use oss_stock_cluster_state::routing::shard::UnassignedInfo;

use super::{RoutingNodes, Slot};
use crate::changes::Changes;
use crate::copy::{Copy, UNAVAILABLE_SIZE};
use crate::error::AllocationError;
use crate::ids::AllocationIds;
use crate::unassigned::{plain, reason};

impl RoutingNodes {
    /// `startShard`: the initializing copy in `slot` starts. A relocation
    /// target's source goes; a started primary target sends its
    /// initializing replicas back to recover from its new node.
    ///
    /// # Errors
    ///
    /// [`AllocationError::Inconsistent`] when a relocation's other half is
    /// missing.
    pub(crate) fn start_shard(
        &mut self,
        slot: Slot,
        changes: &mut Changes,
        ids: &mut dyn AllocationIds,
    ) -> Result<(), AllocationError> {
        let initializing = self.copy_at(slot)?;
        let started = self.started(slot)?;
        changes.shard_started(&initializing, &started);
        let Some(source_node) = initializing.relocating_node() else {
            return Ok(());
        };
        let source_slot = self
            .slot_on(source_node, &initializing.shard)
            .ok_or_else(|| missing("relocation source", &initializing))?;
        let source = self.copy_at(source_slot)?;
        self.remove(source_slot)?;
        changes.relocation_completed(&source);
        if !started.primary() {
            return Ok(());
        }
        // The list as it was: later steps must not see copies they add.
        let before: Vec<(Slot, Copy)> = self
            .assigned_slots(&started.shard)
            .into_iter()
            .filter_map(|s| self.at(s).cloned().map(|c| (s, c)))
            .collect();
        for (replica_slot, replica) in before {
            if !replica.initializing() || replica.primary() {
                continue;
            }
            if replica.is_relocation_target() {
                let relocation = replica.relocation_id().unwrap_or_default();
                let source_slot = self
                    .by_allocation_id(&replica.shard, relocation)
                    .ok_or_else(|| missing("replica relocation source", &replica))?;
                let source = self.copy_at(source_slot)?;
                let restarted = self.cancel_relocation(source_slot)?;
                self.remove(replica_slot)?;
                // Java tells the observer the target failed as REINITIALIZED
                // ("primary changed"); only an active primary's failure
                // reaches the metadata, so the reason goes nowhere.
                changes.shard_failed(&replica);
                let to = source.relocating_node().unwrap_or_default().to_owned();
                let size = source
                    .routing
                    .expected_shard_size
                    .unwrap_or(UNAVAILABLE_SIZE);
                self.relocate_shard(restarted, &to, size, changes, ids)?;
            } else {
                self.reinit_replica(replica_slot, ids)?;
                changes.moved();
            }
        }
        Ok(())
    }

    /// `failShard`: the assigned copy in `slot` fails with `info`. A
    /// primary first fails its initializing replicas; a relocation loses
    /// its other half; a failed primary hands over to the active replica
    /// on the oldest version, if any.
    ///
    /// # Errors
    ///
    /// [`AllocationError::Inconsistent`] when a relocation's other half or
    /// a node is missing.
    pub(crate) fn fail_shard(
        &mut self,
        slot: Slot,
        info: &UnassignedInfo,
        nanos: i64,
        changes: &mut Changes,
    ) -> Result<(), AllocationError> {
        let failed = self.copy_at(slot)?;
        if failed.primary() {
            let before: Vec<Copy> = self
                .assigned_copies(&failed.shard)
                .into_iter()
                .cloned()
                .collect();
            for replica in before {
                if replica.primary() || !replica.initializing() {
                    continue;
                }
                let id = replica.allocation_id().unwrap_or_default();
                let replica_slot = self
                    .by_allocation_id(&replica.shard, id)
                    .ok_or_else(|| missing("initializing replica", &replica))?;
                let primary_failed = plain(
                    reason::PRIMARY_FAILED,
                    "primary failed while replica initializing".to_owned(),
                    info.unassigned_time_millis,
                    false,
                );
                self.fail_shard(replica_slot, &primary_failed, nanos, changes)?;
            }
        }
        if failed.relocating() {
            let target_slot = self
                .by_allocation_id(&failed.shard, failed.relocation_id().unwrap_or_default())
                .ok_or_else(|| missing("relocation target", &failed))?;
            if failed.primary() {
                let target = self.copy_at(target_slot)?;
                self.remove(target_slot)?;
                changes.shard_failed(&target);
            } else {
                self.remove_relocation_source(target_slot)?;
                changes.moved();
            }
        }
        if failed.initializing() {
            if failed.relocating_node().is_none() {
                if failed.primary() {
                    self.unassign_primary_and_promote(slot, &failed, info, nanos, changes)?;
                } else {
                    self.move_to_unassigned(slot, &failed, info.clone(), nanos)?;
                }
            } else {
                let source_slot = self
                    .by_allocation_id(&failed.shard, failed.relocation_id().unwrap_or_default())
                    .ok_or_else(|| missing("relocation source", &failed))?;
                self.cancel_relocation(source_slot)?;
                self.remove(slot)?;
            }
        } else if failed.primary() {
            self.unassign_primary_and_promote(slot, &failed, info, nanos, changes)?;
        } else if failed.relocating() {
            self.remove(slot)?;
        } else {
            self.move_to_unassigned(slot, &failed, info.clone(), nanos)?;
        }
        changes.shard_failed(&failed);
        Ok(())
    }

    fn unassign_primary_and_promote(
        &mut self,
        slot: Slot,
        failed: &Copy,
        info: &UnassignedInfo,
        nanos: i64,
        changes: &mut Changes,
    ) -> Result<(), AllocationError> {
        match self.active_replica_with_oldest_version(failed) {
            None => self.move_to_unassigned(slot, failed, info.clone(), nanos),
            Some(replica) => {
                self.remove(slot)?;
                let demoted = failed
                    .move_to_unassigned(info.clone(), nanos)
                    .move_unassigned_from_primary();
                // ALLOC: one unassigned copy per failed copy.
                self.unassigned.push(demoted);
                let promoted = self.copy_at(replica)?.move_active_replica_to_primary();
                self.update_assigned(replica, promoted);
                changes.moved();
                Ok(())
            }
        }
    }

    /// `activeReplicaWithOldestVersion`: among active, non-search replicas
    /// whose node is in the round, the first on the oldest version; a node
    /// the cluster no longer has counts as oldest.
    fn active_replica_with_oldest_version(&self, failed: &Copy) -> Option<Slot> {
        let mut best: Option<(Slot, Option<oss_transport::version::WireVersion>)> = None;
        for slot in self.assigned_slots(&failed.shard) {
            let Some(copy) = self.at(slot) else { continue };
            if copy.primary() || !copy.active() || copy.search_only() {
                continue;
            }
            let Some(node) = copy.node().and_then(|n| self.nodes.get(n)) else {
                continue;
            };
            let version = node.node.as_ref().map(|d| d.version);
            if best.as_ref().is_none_or(|(_, v)| version < *v) {
                best = Some((slot, version));
            }
        }
        best.map(|(slot, _)| slot)
    }

    /// `UnassignedIterator.initialize` with `initializeShard`: the
    /// unassigned copy at `position` starts recovering on `node`, under
    /// `existing` as its allocation id or a new one.
    ///
    /// # Errors
    ///
    /// [`AllocationError::Inconsistent`] when there is no such unassigned
    /// copy or `node` is not in the round.
    pub fn initialize_unassigned(
        &mut self,
        position: usize,
        node: &str,
        existing: Option<&str>,
        size: i64,
        changes: &mut Changes,
        ids: &mut dyn AllocationIds,
    ) -> Result<Slot, AllocationError> {
        if position >= self.unassigned.len() || !self.nodes.contains_key(node) {
            return Err(AllocationError::inconsistent(format!(
                "no unassigned copy {position} to put on [{node}]"
            )));
        }
        let unassigned = self.unassigned.remove(position);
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

    /// `relocateShard`: the started copy in `slot` starts moving to `to`.
    ///
    /// # Errors
    ///
    /// [`AllocationError::Inconsistent`] when `to` is not in the round.
    pub fn relocate_shard(
        &mut self,
        slot: Slot,
        to: &str,
        size: i64,
        changes: &mut Changes,
        ids: &mut dyn AllocationIds,
    ) -> Result<Slot, AllocationError> {
        self.relocating = self.relocating.saturating_add(1);
        let source = self.copy_at(slot)?.relocate(to, size, ids.next_id());
        let target = source
            .relocation_target()
            .ok_or_else(|| missing("relocation target", &source))?;
        self.update_assigned(slot, source);
        let target_slot = self.place(target.clone())?;
        self.assigned_add(&target.shard, target_slot);
        self.recovery(&target, true)?;
        changes.moved();
        Ok(target_slot)
    }

    /// `started`.
    fn started(&mut self, slot: Slot) -> Result<Copy, AllocationError> {
        let copy = self.copy_at(slot)?;
        if copy.relocating_node().is_none() {
            self.inactive_shards = self.inactive_shards.saturating_sub(1);
            if copy.primary() {
                self.inactive_primaries = self.inactive_primaries.saturating_sub(1);
            }
        }
        self.recovery(&copy, false)?;
        let started = copy.move_to_started();
        self.update_assigned(slot, started.clone());
        Ok(started)
    }

    /// `cancelRelocation`: the copy in `slot` stays where it is.
    fn cancel_relocation(&mut self, slot: Slot) -> Result<Slot, AllocationError> {
        self.relocating = self.relocating.saturating_sub(1);
        let cancelled = self.copy_at(slot)?.cancel_relocation();
        self.update_assigned(slot, cancelled);
        Ok(slot)
    }

    /// `remove`: the copy in `slot` leaves its node and the shard's list.
    fn remove(&mut self, slot: Slot) -> Result<(), AllocationError> {
        let mut copy = self.copy_at(slot)?;
        if let Some(node) = copy.node().and_then(|n| self.nodes.get_mut(n)) {
            node.take(&copy.shard);
        }
        if copy.initializing() && copy.relocating_node().is_none() {
            self.inactive_shards = self.inactive_shards.saturating_sub(1);
            if copy.primary() {
                self.inactive_primaries = self.inactive_primaries.saturating_sub(1);
            }
        } else if copy.relocating() {
            self.cancel_relocation(slot)?;
            copy = self.copy_at(slot)?;
        }
        self.assigned_remove(&copy.shard, slot);
        if copy.initializing() {
            self.recovery(&copy, false)?;
        }
        if let Some(entry) = self.slots.get_mut(slot) {
            *entry = None;
        }
        Ok(())
    }

    /// `removeRelocationSource`: a replica target recovers on its own.
    fn remove_relocation_source(&mut self, slot: Slot) -> Result<(), AllocationError> {
        let moved = self.copy_at(slot)?.remove_relocation_source();
        self.update_assigned(slot, moved);
        self.inactive_shards = self.inactive_shards.saturating_add(1);
        Ok(())
    }

    /// `reinitReplica`: a new allocation id for an initializing replica.
    fn reinit_replica(
        &mut self,
        slot: Slot,
        ids: &mut dyn AllocationIds,
    ) -> Result<(), AllocationError> {
        let again = self.copy_at(slot)?.reinitialize_replica(ids.next_id());
        self.update_assigned(slot, again);
        Ok(())
    }

    /// `updateAssigned`: the copy in `slot` becomes `copy`, on the same
    /// node and in the same place in its shard's list.
    pub(crate) fn update_assigned(&mut self, slot: Slot, copy: Copy) {
        // `RoutingNode.update` does nothing for a copy already taken off.
        if let Some(node) = copy.node().and_then(|n| self.nodes.get_mut(n))
            && node.shards.contains_key(&copy.shard)
        {
            node.bucket_put(&copy.shard, copy.primary());
        }
        if let Some(entry) = self.slots.get_mut(slot) {
            *entry = Some(copy);
        }
    }

    /// `moveToUnassigned`, of `copy` as it was before it was removed.
    fn move_to_unassigned(
        &mut self,
        slot: Slot,
        copy: &Copy,
        info: UnassignedInfo,
        nanos: i64,
    ) -> Result<(), AllocationError> {
        self.remove(slot)?;
        // ALLOC: one unassigned copy per failed copy.
        self.unassigned.push(copy.move_to_unassigned(info, nanos));
        Ok(())
    }
}

fn missing(what: &str, copy: &Copy) -> AllocationError {
    AllocationError::inconsistent(format!(
        "no {what} for {} [{}]",
        copy.shard,
        copy.allocation_id().unwrap_or_default()
    ))
}
