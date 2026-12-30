//! A stock primary's replication group: `ReplicationTracker` in primary
//! mode over the applied state's in-sync ids and routing, as
//! `IndexShard.updateShardState` keeps it. It bounds the global checkpoint
//! by every in-sync copy's local checkpoint and names the copies a write
//! is sent to.

use std::collections::BTreeSet;

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::routing::shard::{ShardRouting, state};
use oss_stock_engine::engine::LocalShard;
use oss_stock_engine::seqno::{
    CopyState, InSync, PrimaryContext, ReplicationTracker, RetentionLeases, ShardCopy,
    ShardRoutingTable, TrackerSettings,
};
use oss_stock_wire::shard::ShardId;

use super::super::catalog::view::UUID_KEY;

/// A copy a write is sent to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Target {
    pub(super) allocation_id: String,
    pub(super) node_id: String,
}

/// A primary's tracker, and the routing it last took.
pub(crate) struct Group {
    own: String,
    tracker: ReplicationTracker,
    routing: ShardRoutingTable,
    /// The version of the last applied state looked at.
    followed: i64,
    /// The copies a recovery from this primary is running for.
    sources: BTreeSet<String>,
    /// Whether this relocated copy was reported failed.
    failure_reported: bool,
    /// The relocation target this copy handed its context to.
    handed_to: Option<String>,
}

/// The milliseconds since the epoch, for the tracker's leases.
pub(super) fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// The in-sync ids and routing `state` gives `shard`, if it lists the
/// shard's index under the shard's uuid.
fn routing_of(
    state: &ClusterState,
    shard: &ShardId,
) -> Option<(BTreeSet<String>, ShardRoutingTable)> {
    let metadata = state
        .metadata
        .indices
        .get(&shard.index.name)
        .filter(|m| m.settings.get(UUID_KEY) == Some(shard.index.uuid.as_str()))?;
    // ALLOC: the shard's in-sync ids, once a newer applied state.
    let in_sync = metadata
        .in_sync_allocation_ids
        .get(&shard.id)
        .map(|ids| ids.as_slice().iter().cloned().collect())
        .unwrap_or_default();
    let table = state
        .routing_table
        .indices
        .get(&shard.index.name)
        .filter(|t| t.index.uuid == shard.index.uuid)?
        .shards
        .get(&shard.id)?;
    Some((in_sync, table_routing(&table.shards)))
}

/// The tracker's routing of `copies`, a shard's routing table.
pub(super) fn table_routing(copies: &[ShardRouting]) -> ShardRoutingTable {
    let mut routing = ShardRoutingTable::default();
    for copy in copies {
        let (Some(node), Some(id)) = (&copy.current_node_id, &copy.allocation_id) else {
            routing.unassigned = routing.unassigned.saturating_add(1);
            continue;
        };
        let copy_state = match copy.state {
            state::INITIALIZING => CopyState::Initializing,
            state::RELOCATING => match &id.relocation_id {
                // ALLOC: the target's id, once a relocating copy.
                Some(target) => CopyState::Relocating {
                    target: target.clone(),
                },
                None => CopyState::Started,
            },
            _ => CopyState::Started,
        };
        // ALLOC: one entry a copy, once a newer applied state.
        routing.copies.push(ShardCopy {
            allocation_id: id.id.clone(),
            node_id: node.clone(),
            primary: copy.primary,
            state: copy_state,
        });
        if let (state::RELOCATING, Some(target), Some(to)) =
            (copy.state, &id.relocation_id, &copy.relocating_node_id)
        {
            // Java lists a relocation's target as an initializing copy.
            routing
                .copies
                .push(ShardCopy::initializing(target, to, copy.primary));
        }
    }
    routing
}

impl Group {
    /// The group of the primary `own` opened at `engine`'s checkpoints,
    /// over `state`, its tracker holding the `leases` the copy held.
    pub(super) fn lead(
        (own, leases): (&str, RetentionLeases),
        engine: &LocalShard<'_>,
        state: &ClusterState,
        shard: &ShardId,
    ) -> Self {
        let stats = engine.seq_no_stats();
        let mut group = Self {
            // ALLOC: the primary's id, once a primary opened.
            own: own.to_owned(),
            tracker: ReplicationTracker::new(
                own,
                TrackerSettings::default(),
                engine.shard().primary_term(),
                stats.global_checkpoint,
            ),
            routing: ShardRoutingTable::default(),
            followed: i64::MIN,
            sources: BTreeSet::new(),
            failure_reported: false,
            handed_to: None,
        };
        group.follow(state, shard);
        if group.tracker.checkpoint_state(own).is_none() {
            // A state that does not list the copy yet: the primary alone.
            let alone = ShardRoutingTable {
                copies: vec![ShardCopy::started(own, "", true)],
                unassigned: 0,
            };
            // ALLOC: the primary's id, once a primary opened.
            let ids = BTreeSet::from([own.to_owned()]);
            group.tracker.update_from_cluster_manager(0, &ids, alone);
        }
        group.tracker.update_retention_leases_on_replica(leases);
        group
            .tracker
            .activate_primary_mode(stats.local_checkpoint, now_millis());
        group
    }

    /// The group of `own`, a primary's relocation target recovered to
    /// `engine`, over `state`, activated with the `context` its source
    /// handed off (`activateWithPrimaryContext`), its tracker holding the
    /// `leases` the copy took as a replica.
    ///
    /// # Errors
    ///
    /// A context that does not track `own` at the local checkpoint
    /// `engine` reached.
    pub(super) fn handed(
        (own, leases): (&str, RetentionLeases),
        engine: &LocalShard<'_>,
        (state, shard): (&ClusterState, &ShardId),
        context: PrimaryContext,
    ) -> Result<Self, String> {
        let stats = engine.seq_no_stats();
        let tracked = context.checkpoints.get(own).map(|c| c.local_checkpoint);
        if tracked != Some(stats.local_checkpoint) {
            // ALLOC: one message a refused context.
            return Err(format!(
                "the context tracks this copy at {tracked:?}, not at its local checkpoint {}",
                stats.local_checkpoint
            ));
        }
        let mut group = Self {
            // ALLOC: the target's id, once a relocation handed off.
            own: own.to_owned(),
            tracker: ReplicationTracker::new(
                own,
                TrackerSettings::default(),
                engine.shard().primary_term(),
                stats.global_checkpoint,
            ),
            routing: ShardRoutingTable::default(),
            followed: i64::MIN,
            sources: BTreeSet::new(),
            failure_reported: false,
            handed_to: None,
        };
        group.follow(state, shard);
        if group.routing.copies.is_empty() {
            // ALLOC: the context's routing, once a relocation handed off.
            group.routing = context.routing.clone();
        }
        group.tracker.update_retention_leases_on_replica(leases);
        group
            .tracker
            .activate_with_primary_context(context, now_millis())
            .map_err(|e| format!("{e:?}"))?;
        Ok(group)
    }

    /// The tracker's retention leases.
    pub(super) fn leases(&self) -> &RetentionLeases {
        self.tracker.retention_leases()
    }

    /// The tracker, for the lease syncs to change its leases.
    pub(super) fn tracker_mut(&mut self) -> &mut ReplicationTracker {
        &mut self.tracker
    }

    /// Takes `state`'s in-sync ids and routing, when newer than the last
    /// one looked at. The primary itself counts in sync before the manager
    /// lists it, which it does once it reports the copy started, as Java's
    /// primary only activates once started. A state whose routing does not
    /// hold this copy as the primary is not this group's, and is passed
    /// over.
    pub(super) fn follow(&mut self, state: &ClusterState, shard: &ShardId) {
        if state.version <= self.followed {
            return;
        }
        self.followed = state.version;
        self.tracker
            .update_settings(super::lease_sync::tracker_settings(state, shard));
        let routed = routing_of(state, shard).filter(|(_, r)| {
            r.copies
                .iter()
                .any(|c| c.allocation_id == self.own && c.primary)
        });
        if let Some((mut in_sync, routing)) = routed {
            // ALLOC: the primary's id, once a newer applied state.
            in_sync.insert(self.own.clone());
            // ALLOC: the shard's routing, once a newer applied state.
            self.routing = routing.clone();
            self.tracker
                .update_from_cluster_manager(state.version, &in_sync, routing);
        }
    }

    /// Whether the group is in primary mode: not yet handed off to a
    /// relocation target.
    pub(super) fn is_primary_mode(&self) -> bool {
        self.tracker.is_primary_mode()
    }

    /// Whether this primary handed its context to a relocation target.
    pub(super) fn is_relocated(&self) -> bool {
        self.tracker.is_relocated()
    }

    /// Freezes the group for the relocation target `target` and answers
    /// the context to hand it (`startRelocationHandoff`).
    ///
    /// # Errors
    ///
    /// The target not tracked.
    pub(super) fn start_handoff(&mut self, target: &str) -> Result<PrimaryContext, String> {
        if self.tracker.pending_in_sync() {
            // Java drains these under its permits; here they wait apart.
            return Err("a copy is still being marked in sync".to_owned());
        }
        self.tracker
            .start_relocation_handoff(target)
            // ALLOC: one message a refused handoff.
            .map_err(|e| format!("{e:?}"))
    }

    /// The handoff taken by `target`: this copy is no longer the primary.
    pub(super) fn complete_handoff(&mut self, target: &str) {
        self.tracker.complete_relocation_handoff();
        // ALLOC: the target's id, once a handoff.
        self.handed_to = Some(target.to_owned());
    }

    /// Whether a handoff is under way.
    pub(super) fn is_handing_off(&self) -> bool {
        self.tracker.is_handoff_in_progress()
    }

    /// The relocation target this copy handed its context to.
    pub(super) fn handed_to(&self) -> Option<&str> {
        self.handed_to.as_deref()
    }

    /// A failure report that did not reach the manager: owed again.
    pub(super) fn owe_failure_report(&mut self) {
        self.failure_reported = false;
    }

    /// Whether this copy's failure is still to be reported: true once.
    pub(super) fn take_failure_report(&mut self) -> bool {
        !std::mem::replace(&mut self.failure_reported, true)
    }

    /// The handoff failed: this copy stays the primary.
    pub(super) fn abort_handoff(&mut self) {
        self.tracker.abort_relocation_handoff();
    }

    /// This primary's allocation id.
    pub(super) fn own(&self) -> &str {
        &self.own
    }

    /// The in-sync copies the routing no longer assigns, which the manager
    /// must mark stale before a write is acknowledged without them.
    pub(super) fn unavailable_in_sync(&self) -> Vec<String> {
        self.tracker
            .replication_group()
            .map(|g| g.unavailable_in_sync.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// The primary's own processed operations reached `local_checkpoint`:
    /// the global checkpoint it now allows.
    pub(super) fn advance(&mut self, local_checkpoint: i64) -> i64 {
        let own = self.own.clone();
        self.tracker.update_local_checkpoint(&own, local_checkpoint);
        self.tracker.global_checkpoint()
    }

    /// Whether another in-sync copy knows a global checkpoint older than
    /// the primary's (`getInSyncGlobalCheckpoints`), which a sync would
    /// move. The primary's own is its translog's, which it syncs itself.
    pub(super) fn lags(&self) -> bool {
        let global_checkpoint = self.tracker.global_checkpoint();
        self.tracker
            .in_sync_global_checkpoints()
            .iter()
            .any(|(id, known)| *id != self.own && *known < global_checkpoint)
    }

    /// A copy answered at `local_checkpoint`, knowing `global_checkpoint`:
    /// the global checkpoint it now allows.
    pub(super) fn answered(
        &mut self,
        allocation_id: &str,
        local_checkpoint: i64,
        global_checkpoint: i64,
    ) -> i64 {
        self.tracker
            .update_local_checkpoint(allocation_id, local_checkpoint);
        self.tracker
            .update_global_checkpoint_for_shard(allocation_id, global_checkpoint);
        self.tracker.global_checkpoint()
    }

    /// The copies a write is sent to, and how many copies of the shard it
    /// skips: unassigned ones and assigned ones not tracked yet.
    pub(super) fn targets(&self) -> (Vec<Target>, usize) {
        let tracked = self
            .tracker
            .replication_group()
            .map(|g| g.targets.clone())
            .unwrap_or_default();
        // ALLOC: one target a copy of the group, once a write.
        let targets: Vec<Target> = self
            .routing
            .copies
            .iter()
            .filter(|c| c.allocation_id != self.own && tracked.contains(&c.allocation_id))
            .map(|c| Target {
                allocation_id: c.allocation_id.clone(),
                node_id: c.node_id.clone(),
            })
            .collect();
        let assigned_others = self
            .routing
            .copies
            .iter()
            .filter(|c| c.allocation_id != self.own)
            .count();
        let skipped = self
            .routing
            .unassigned
            .saturating_add(assigned_others.saturating_sub(targets.len()));
        (targets, skipped)
    }

    /// Whether `allocation_id` is a copy recovering into this group on
    /// `node`: initializing there in the routing last taken, and known to
    /// the tracker.
    pub(super) fn recovering(&self, allocation_id: &str, node: &str) -> bool {
        self.routing.copies.iter().any(|c| {
            c.allocation_id == allocation_id
                && c.node_id == node
                && c.state == CopyState::Initializing
        }) && self.tracker.checkpoint_state(allocation_id).is_some()
    }

    /// Registers a recovery from this primary to `allocation_id`; `false`
    /// when one runs for it already.
    pub(super) fn begin_source(&mut self, allocation_id: &str) -> bool {
        // ALLOC: the copy's id, once a recovery.
        self.sources.insert(allocation_id.to_owned())
    }

    /// The recovery to `allocation_id` ended.
    pub(super) fn end_source(&mut self, allocation_id: &str) {
        self.sources.remove(allocation_id);
    }

    /// Starts sending writes to the recovering copy `allocation_id`.
    ///
    /// # Errors
    ///
    /// The tracker no longer knowing the copy.
    pub(super) fn initiate_tracking(&mut self, allocation_id: &str) -> Result<(), String> {
        self.tracker
            .initiate_tracking(allocation_id)
            // ALLOC: one message a refused recovery.
            .map_err(|e| format!("{e:?}"))
    }

    /// Marks the recovered copy `allocation_id`, at `local_checkpoint`, in
    /// sync: `true` once it is, `false` while it catches up with the global
    /// checkpoint.
    ///
    /// # Errors
    ///
    /// The tracker no longer knowing the copy, or refusing.
    pub(super) fn mark_in_sync(
        &mut self,
        allocation_id: &str,
        local_checkpoint: i64,
    ) -> Result<bool, String> {
        self.tracker
            .mark_allocation_id_as_in_sync(allocation_id, local_checkpoint)
            .map(|done| done == InSync::Done)
            // ALLOC: one message a refused recovery.
            .map_err(|e| format!("{e:?}"))
    }

    /// Whether `allocation_id` is in sync; `None` once the tracker dropped
    /// it.
    pub(super) fn in_sync(&self, allocation_id: &str) -> Option<bool> {
        self.tracker
            .checkpoint_state(allocation_id)
            .map(|c| c.in_sync)
    }

    /// Stops waiting for `allocation_id` to turn in sync.
    pub(super) fn cancel_in_sync(&mut self, allocation_id: &str) {
        self.tracker.cancel_in_sync(allocation_id);
    }
}
