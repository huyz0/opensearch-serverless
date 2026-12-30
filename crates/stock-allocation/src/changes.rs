//! What an allocation round changed: whether the routing moved at all, and
//! per shard what the index metadata must learn.
//!
//! Ported from `RoutingNodesChangedObserver.java` and the recording half of
//! `IndexMetadataUpdater.java` at 3.10.0 (`shardInitialized`,
//! `shardStarted`, `shardFailed`, `relocationCompleted`,
//! `removeAllocationId`). [`crate::metadata_update`] applies them.

use std::collections::HashMap;

use oss_stock_cluster_state::routing::recovery::RecoverySource;

use crate::copy::{Copy, ShardId};
use crate::java_hash::JavaHashSet;

/// `ExistingStoreRecoverySource.FORCED_ALLOCATION_ID`.
pub const FORCED_ALLOCATION_ID: &str = "_forced_allocation_";

/// One shard's metadata updates (`IndexMetadataUpdater.Updates`).
#[derive(Debug, Clone, Default)]
pub(crate) struct Updates {
    /// Whether the primary term goes up.
    pub increase_term: bool,
    /// Allocation ids to add to the in-sync set.
    pub added: JavaHashSet,
    /// Allocation ids to take out of it.
    pub removed: JavaHashSet,
    /// The primary initialized from unassigned this round.
    pub initialized_primary: Option<Copy>,
    /// The first active primary failed this round.
    pub first_failed_primary: Option<Copy>,
}

/// The round's observer.
#[derive(Debug, Clone, Default)]
pub struct Changes {
    changed: bool,
    updates: HashMap<ShardId, Updates>,
}

impl Changes {
    /// Whether any copy moved (`routingNodesChanged`).
    pub fn changed(&self) -> bool {
        self.changed
    }

    pub(crate) fn updates(&self) -> &HashMap<ShardId, Updates> {
        &self.updates
    }

    fn shard(&mut self, shard: &ShardId) -> &mut Updates {
        // ALLOC: one entry per shard changed this round.
        self.updates.entry(shard.clone()).or_default()
    }

    /// `shardInitialized`: a primary from unassigned gets a new term.
    pub(crate) fn shard_initialized(&mut self, initialized: &Copy) {
        self.changed = true;
        if initialized.primary() {
            let updates = self.shard(&initialized.shard);
            updates.increase_term = true;
            updates.initialized_primary = Some(initialized.clone());
        }
    }

    /// `shardStarted`: the copy joins the in-sync set, unless it serves
    /// searches only; a forced stale primary drops the forced id.
    pub(crate) fn shard_started(&mut self, initializing: &Copy, started: &Copy) {
        self.changed = true;
        let updates = self.shard(&started.shard);
        if !started.search_only() {
            updates
                .added
                .insert(started.allocation_id().unwrap_or_default());
        }
        let forced = matches!(
            initializing.routing.recovery_source,
            Some(RecoverySource::ExistingStore {
                bootstrap_new_history_uuid: true
            })
        );
        if started.primary() && forced {
            updates.removed.insert(FORCED_ALLOCATION_ID);
        }
    }

    /// `shardFailed`: a failed active primary raises the term.
    pub(crate) fn shard_failed(&mut self, failed: &Copy) {
        self.changed = true;
        if failed.active() && failed.primary() {
            let updates = self.shard(&failed.shard);
            if updates.first_failed_primary.is_none() {
                updates.first_failed_primary = Some(failed.clone());
            }
            updates.increase_term = true;
        }
    }

    /// `relocationCompleted`: the source's id leaves the in-sync set.
    pub(crate) fn relocation_completed(&mut self, source: &Copy) {
        self.changed = true;
        self.remove_allocation_id(source);
    }

    /// `relocationStarted`, `relocationSourceRemoved`, `replicaPromoted`,
    /// `initializedReplicaReinitialized`, `unassignedInfoUpdated`: the
    /// routing moved, the metadata need not.
    pub(crate) fn moved(&mut self) {
        self.changed = true;
    }

    /// `removeAllocationId`: an active copy's id leaves the in-sync set.
    pub(crate) fn remove_allocation_id(&mut self, copy: &Copy) {
        if copy.active() {
            let id = copy.allocation_id().unwrap_or_default().to_owned();
            self.shard(&copy.shard).removed.insert(&id);
        }
    }
}
