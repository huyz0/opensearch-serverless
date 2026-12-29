//! `ReplicationTracker`: on a primary, the local checkpoint of every copy
//! and the global checkpoint they bound; on a replica, the global
//! checkpoint the primary sent. It also keeps the shard's retention leases
//! (`replication_leases.rs`).
//!
//! Java blocks `markAllocationIdAsInSync` until the copy catches up and
//! calls back on a new global checkpoint or lease set. Here it is sans-IO:
//! marking a copy in sync answers [`InSync::Pending`] and a later
//! [`ReplicationTracker::update_local_checkpoint`] completes it; the global
//! checkpoint is read back after each call, and a lease change returns the
//! set to sync. Remote-store, segment-replication and search-only copies
//! are not ported: every copy here is replicated by documents.

use std::collections::{BTreeMap, BTreeSet};

use super::numbers::UNASSIGNED_SEQ_NO;
pub use super::replication_types::{
    CheckpointState, InSync, PrimaryContext, ReplicationGroup, TrackerError, TrackerSettings,
};
use super::retention_lease::RetentionLeases;
use super::routing::ShardRoutingTable;

#[path = "replication_leases.rs"]
mod leases;

pub use leases::{
    MissingLeases, PEER_RECOVERY_RETENTION_LEASE_SOURCE, SafeCommitInfo,
    peer_recovery_retention_lease_id,
};

/// A shard copy's replication tracker.
#[derive(Debug, Clone)]
pub struct ReplicationTracker {
    allocation_id: String,
    settings: TrackerSettings,
    primary_mode: bool,
    operation_primary_term: i64,
    handoff_in_progress: bool,
    relocated: bool,
    applied_cluster_state_version: i64,
    routing: Option<ShardRoutingTable>,
    checkpoints: BTreeMap<String, CheckpointState>,
    global_checkpoint: i64,
    pending_in_sync: BTreeSet<String>,
    group: Option<ReplicationGroup>,
    retention_leases: RetentionLeases,
    has_all_peer_recovery_retention_leases: bool,
    created_missing_retention_leases: bool,
}

impl ReplicationTracker {
    /// A tracker for the copy `allocation_id`, in replica mode.
    pub fn new(
        allocation_id: &str,
        settings: TrackerSettings,
        operation_primary_term: i64,
        global_checkpoint: i64,
    ) -> Self {
        Self {
            allocation_id: allocation_id.to_owned(),
            settings,
            primary_mode: false,
            operation_primary_term,
            handoff_in_progress: false,
            relocated: false,
            applied_cluster_state_version: -1,
            routing: None,
            checkpoints: BTreeMap::new(),
            global_checkpoint,
            pending_in_sync: BTreeSet::new(),
            group: None,
            retention_leases: RetentionLeases::default(),
            has_all_peer_recovery_retention_leases: settings.soft_deletes && settings.index_open,
            created_missing_retention_leases: false,
        }
    }

    /// `getGlobalCheckpoint`.
    pub fn global_checkpoint(&self) -> i64 {
        self.global_checkpoint
    }

    /// `isPrimaryMode`.
    pub fn is_primary_mode(&self) -> bool {
        self.primary_mode
    }

    /// `isRelocated`.
    pub fn is_relocated(&self) -> bool {
        self.relocated
    }

    /// `getOperationPrimaryTerm`.
    pub fn operation_primary_term(&self) -> i64 {
        self.operation_primary_term
    }

    /// `setOperationPrimaryTerm`.
    pub fn set_operation_primary_term(&mut self, term: i64) {
        self.operation_primary_term = term;
    }

    /// `getReplicationGroup`: `None` before a routing table is applied.
    pub fn replication_group(&self) -> Option<&ReplicationGroup> {
        self.group.as_ref()
    }

    /// `getTrackedLocalCheckpointForShard`.
    pub fn checkpoint_state(&self, allocation_id: &str) -> Option<CheckpointState> {
        self.checkpoints.get(allocation_id).copied()
    }

    /// `pendingInSync`: whether a copy waits to turn in sync.
    pub fn pending_in_sync(&self) -> bool {
        !self.pending_in_sync.is_empty()
    }

    /// Whether `allocation_id` waits to turn in sync.
    pub fn is_pending_in_sync(&self, allocation_id: &str) -> bool {
        self.pending_in_sync.contains(allocation_id)
    }

    /// `getInSyncGlobalCheckpoints`: what each in-sync copy knows.
    pub fn in_sync_global_checkpoints(&self) -> BTreeMap<String, i64> {
        self.checkpoints
            .iter()
            .filter(|(_, c)| c.in_sync && c.replicated)
            .map(|(id, c)| (id.clone(), c.global_checkpoint))
            .collect()
    }

    /// `updateGlobalCheckpointOnReplica`: only forwards. Whether it moved.
    pub fn update_global_checkpoint_on_replica(&mut self, global_checkpoint: i64) -> bool {
        let moved = global_checkpoint > self.global_checkpoint;
        self.global_checkpoint = self.global_checkpoint.max(global_checkpoint);
        moved
    }

    /// `updateGlobalCheckpointForShard`: what a copy reports knowing.
    pub fn update_global_checkpoint_for_shard(
        &mut self,
        allocation_id: &str,
        global_checkpoint: i64,
    ) {
        if let Some(c) = self.checkpoints.get_mut(allocation_id) {
            c.global_checkpoint = c.global_checkpoint.max(global_checkpoint);
        }
    }

    /// `activatePrimaryMode`: this copy, in sync, becomes the primary at
    /// `local_checkpoint`.
    pub fn activate_primary_mode(&mut self, local_checkpoint: i64, now_millis: i64) {
        self.primary_mode = true;
        let own = self.allocation_id.clone();
        if let Some(c) = self.checkpoints.get_mut(&own) {
            c.local_checkpoint = c.local_checkpoint.max(local_checkpoint);
        }
        self.update_global_checkpoint_on_primary();
        self.add_peer_recovery_retention_lease_for_sole_primary(now_millis);
    }

    /// `updateFromClusterManager`: applies a newer cluster state's in-sync
    /// ids and routing; an older or equal version changes nothing.
    pub fn update_from_cluster_manager(
        &mut self,
        cluster_state_version: i64,
        in_sync_ids: &BTreeSet<String>,
        routing: ShardRoutingTable,
    ) {
        if cluster_state_version <= self.applied_cluster_state_version {
            return;
        }
        let initializing: BTreeSet<String> =
            routing.initializing_ids().map(str::to_owned).collect();
        let before = self.checkpoints.len();
        self.checkpoints
            .retain(|id, _| in_sync_ids.contains(id) || initializing.contains(id));
        let removed = self.checkpoints.len() != before;
        if self.primary_mode {
            for id in &initializing {
                let in_sync = in_sync_ids.contains(id);
                self.checkpoints
                    .entry(id.clone())
                    .or_insert_with(|| CheckpointState::new(in_sync, in_sync));
            }
            if removed {
                let checkpoints = &self.checkpoints;
                self.pending_in_sync
                    .retain(|id| checkpoints.contains_key(id));
            }
        } else {
            for id in &initializing {
                self.checkpoints
                    .insert(id.clone(), CheckpointState::new(false, false));
            }
            for id in in_sync_ids {
                self.checkpoints
                    .insert(id.clone(), CheckpointState::new(true, true));
            }
        }
        self.applied_cluster_state_version = cluster_state_version;
        self.routing = Some(routing);
        self.update_group();
        // Java recomputes only when copies left; recomputing is idempotent.
        if self.primary_mode {
            self.update_global_checkpoint_on_primary();
        }
    }

    /// `initiateTracking`: operations are now sent to the copy.
    ///
    /// # Errors
    ///
    /// [`TrackerError::Untracked`] for an unknown copy.
    pub fn initiate_tracking(&mut self, allocation_id: &str) -> Result<(), TrackerError> {
        self.state_mut(allocation_id)?.tracked = true;
        self.update_group();
        Ok(())
    }

    /// `markAllocationIdAsInSync`: the copy reached `local_checkpoint`; it
    /// is in sync now, or once it reaches the global checkpoint.
    ///
    /// # Errors
    ///
    /// [`TrackerError::Untracked`] for an unknown copy.
    pub fn mark_allocation_id_as_in_sync(
        &mut self,
        allocation_id: &str,
        local_checkpoint: i64,
    ) -> Result<InSync, TrackerError> {
        if !self.primary_mode || self.handoff_in_progress {
            return Err(TrackerError::Refused(format!(
                "only a primary not handing off marks copies in sync, not for {allocation_id}"
            )));
        }
        let global = self.global_checkpoint;
        let pending = self.pending_in_sync.contains(allocation_id);
        let c = self.state_mut(allocation_id)?;
        // A copy in sync already is marked again: a recovery that failed
        // after marking it is tried again, as Java allows.
        if !c.tracked || pending {
            return Err(TrackerError::Refused(format!(
                "shard copy {allocation_id} must be tracked and not waiting to mark it in sync"
            )));
        }
        c.local_checkpoint = c.local_checkpoint.max(local_checkpoint);
        if c.replicated && c.local_checkpoint < global {
            self.pending_in_sync.insert(allocation_id.to_owned());
            return Ok(InSync::Pending);
        }
        c.in_sync = true;
        self.update_group();
        self.update_global_checkpoint_on_primary();
        Ok(InSync::Done)
    }

    /// The `finally` of an interrupted `markAllocationIdAsInSync`: the copy
    /// stops waiting, and no longer holds the global checkpoint. Java leaves
    /// the global checkpoint until the next local checkpoint moves it;
    /// recomputing it here keeps Java's own `invariant()` true meanwhile.
    pub fn cancel_in_sync(&mut self, allocation_id: &str) {
        if self.pending_in_sync.remove(allocation_id) {
            self.update_global_checkpoint_on_primary();
        }
    }

    /// `updateLocalCheckpoint`, on a primary: a copy's new local
    /// checkpoint; a pending copy that reaches the global checkpoint turns
    /// in sync. Java recomputes the global checkpoint only when it can
    /// move; recomputing is idempotent, so it always does here.
    ///
    /// Answers whether a copy waiting to turn in sync did; one a cluster
    /// state dropped is gone from [`Self::checkpoint_state`] instead.
    pub fn update_local_checkpoint(&mut self, allocation_id: &str, local_checkpoint: i64) -> bool {
        if !self.primary_mode {
            return false;
        }
        let global = self.global_checkpoint;
        let Some(c) = self.checkpoints.get_mut(allocation_id) else {
            return false;
        };
        c.local_checkpoint = c.local_checkpoint.max(local_checkpoint);
        let turned = c.local_checkpoint >= global && self.pending_in_sync.remove(allocation_id);
        if turned {
            c.in_sync = true;
            self.update_group();
        }
        self.update_global_checkpoint_on_primary();
        turned
    }

    /// `startRelocationHandoff`: freezes the group for the target.
    ///
    /// # Errors
    ///
    /// [`TrackerError::Untracked`] when the target left the group.
    pub fn start_relocation_handoff(
        &mut self,
        target: &str,
    ) -> Result<PrimaryContext, TrackerError> {
        if !self.checkpoints.contains_key(target) {
            return Err(TrackerError::Untracked(target.to_owned()));
        }
        self.handoff_in_progress = true;
        Ok(PrimaryContext {
            cluster_state_version: self.applied_cluster_state_version,
            checkpoints: self.checkpoints.clone(),
            routing: self.routing.clone().unwrap_or_default(),
        })
    }

    /// `abortRelocationHandoff`.
    pub fn abort_relocation_handoff(&mut self) {
        self.handoff_in_progress = false;
    }

    /// Whether a relocation handoff is under way.
    pub fn is_handoff_in_progress(&self) -> bool {
        self.handoff_in_progress
    }

    /// `completeRelocationHandoff`: this copy is no longer the primary.
    pub fn complete_relocation_handoff(&mut self) {
        self.primary_mode = false;
        self.handoff_in_progress = false;
        self.relocated = true;
        for c in self.checkpoints.values_mut() {
            c.local_checkpoint = UNASSIGNED_SEQ_NO;
            c.global_checkpoint = UNASSIGNED_SEQ_NO;
        }
    }

    /// `activateWithPrimaryContext`: the relocation target takes over.
    ///
    /// # Errors
    ///
    /// [`TrackerError::Untracked`] when the context lacks this copy.
    pub fn activate_with_primary_context(
        &mut self,
        context: PrimaryContext,
        now_millis: i64,
    ) -> Result<(), TrackerError> {
        if !context.checkpoints.contains_key(&self.allocation_id) {
            return Err(TrackerError::Untracked(self.allocation_id.clone()));
        }
        // Re-applied after the context: what this copy last saw.
        let last_version = self.applied_cluster_state_version;
        let last_in_sync: BTreeSet<String> = self
            .checkpoints
            .iter()
            .filter(|(_, c)| c.in_sync)
            .map(|(id, _)| id.clone())
            .collect();
        let last_routing = self.routing.clone();
        self.primary_mode = true;
        self.applied_cluster_state_version = context.cluster_state_version;
        self.checkpoints = context.checkpoints;
        self.routing = Some(context.routing);
        self.update_group();
        self.update_global_checkpoint_on_primary();
        if let Some(routing) = last_routing {
            self.update_from_cluster_manager(last_version, &last_in_sync, routing);
        }
        self.add_peer_recovery_retention_lease_for_sole_primary(now_millis);
        Ok(())
    }

    fn state_mut(&mut self, allocation_id: &str) -> Result<&mut CheckpointState, TrackerError> {
        self.checkpoints
            .get_mut(allocation_id)
            .ok_or_else(|| TrackerError::Untracked(allocation_id.to_owned()))
    }

    /// `computeGlobalCheckpoint`: the least in-sync local checkpoint, or
    /// `fallback` while a copy is pending or one is unknown. With no in-sync
    /// copy at all, which Java asserts never happens on a primary, it is
    /// `fallback` too, not Java's `Long.MAX_VALUE`.
    fn compute_global_checkpoint(&self, fallback: i64) -> i64 {
        if !self.pending_in_sync.is_empty() {
            return fallback;
        }
        let mut min = i64::MAX;
        for c in self
            .checkpoints
            .values()
            .filter(|c| c.in_sync && c.replicated)
        {
            if c.local_checkpoint == UNASSIGNED_SEQ_NO {
                return fallback;
            }
            min = min.min(c.local_checkpoint);
        }
        if min == i64::MAX {
            return fallback;
        }
        min
    }

    /// `updateGlobalCheckpointOnPrimary`.
    fn update_global_checkpoint_on_primary(&mut self) {
        self.global_checkpoint = self.compute_global_checkpoint(self.global_checkpoint);
    }

    /// `updateReplicationGroupAndNotify` over `calculateReplicationGroup`.
    fn update_group(&mut self) {
        let Some(routing) = self.routing.as_ref() else {
            return;
        };
        let ids = |f: fn(&CheckpointState) -> bool| -> BTreeSet<String> {
            self.checkpoints
                .iter()
                .filter(|(_, c)| f(c))
                .map(|(id, _)| id.clone())
                .collect()
        };
        let in_sync = ids(|c| c.in_sync);
        let tracked = ids(|c| c.tracked);
        let unavailable_in_sync = in_sync
            .iter()
            .filter(|id| routing.get(id).is_none())
            .cloned()
            .collect();
        // Java's order: each copy, then its relocation target.
        let targets = routing
            .shards()
            .flat_map(|c| std::iter::once(c).chain(routing.target_of(c)))
            .filter(|c| tracked.contains(&c.allocation_id))
            .map(|c| c.allocation_id.clone())
            .collect();
        let version = self
            .group
            .as_ref()
            .map_or(0, |g| g.version.saturating_add(1));
        self.group = Some(ReplicationGroup {
            in_sync,
            tracked,
            unavailable_in_sync,
            targets,
            version,
        });
    }
}

#[cfg(test)]
#[path = "replication_tests.rs"]
mod tests;
