//! A stock primary's replication group: `ReplicationTracker` in primary
//! mode over the applied state's in-sync ids and routing, as
//! `IndexShard.updateShardState` keeps it. It bounds the global checkpoint
//! by every in-sync copy's local checkpoint and names the copies a write
//! is sent to.

use std::collections::BTreeSet;

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::routing::shard::state;
use oss_stock_engine::engine::LocalShard;
use oss_stock_engine::seqno::{
    CopyState, ReplicationTracker, ShardCopy, ShardRoutingTable, TrackerSettings,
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
}

/// The milliseconds since the epoch, for the tracker's leases.
fn now_millis() -> i64 {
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
    let mut routing = ShardRoutingTable::default();
    for copy in &table.shards {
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
    Some((in_sync, routing))
}

impl Group {
    /// The group of the primary `own` opened at `engine`'s checkpoints,
    /// over `state`.
    pub(super) fn lead(
        own: &str,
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
        group
            .tracker
            .activate_primary_mode(stats.local_checkpoint, now_millis());
        group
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
}
