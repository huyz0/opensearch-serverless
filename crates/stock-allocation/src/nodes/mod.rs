//! The routing table turned inside out: the copies on each node, every
//! copy of each shard, and the unassigned ones (`RoutingNodes`).
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/routing/RoutingNodes.java`
//! and `RoutingNode.java` at 3.10.0. Java tells copies apart by object
//! identity; here an assigned copy lives in a slot whose number stays its
//! own for the whole round (slots are never reused, so a list of slots
//! taken before a change still names the same copies after it).

mod mutate;
mod recoveries;
mod unassigned_ops;

use std::collections::HashMap;

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::routing::shard::ShardRouting;
use oss_transport::node::DiscoveryNode;

use crate::copy::{Copy, ShardId};
use crate::delay::DelayClock;
use crate::error::AllocationError;
use crate::java_hash::JavaHashSet;

pub use self::recoveries::Recoveries;

/// The number of an assigned copy's slot.
pub type Slot = usize;

/// One node's copies (`RoutingNode`).
#[derive(Debug, Clone)]
pub struct RoutingNode {
    /// The node id.
    pub id: String,
    /// The node, when the cluster still has it.
    pub node: Option<DiscoveryNode>,
    shards: HashMap<ShardId, Slot>,
    /// Each shard's bucket (primary or not) and place in it: Java keeps
    /// a node's copies in two insertion-ordered maps, primaries first.
    buckets: HashMap<ShardId, (bool, u64)>,
    next_place: u64,
}

impl RoutingNode {
    fn new(id: &str, node: Option<DiscoveryNode>) -> Self {
        Self {
            id: id.to_owned(),
            node,
            shards: HashMap::new(),
            buckets: HashMap::new(),
            next_place: 0,
        }
    }

    /// `BucketedShards.put`: a copy keeps its place unless it moves
    /// between the primary and replica maps, which puts it last.
    fn bucket_put(&mut self, shard: &ShardId, primary: bool) {
        if self.buckets.get(shard).is_some_and(|(p, _)| *p == primary) {
            return;
        }
        // ALLOC: one entry per copy on the node.
        self.buckets
            .insert(shard.clone(), (primary, self.next_place));
        self.next_place = self.next_place.saturating_add(1);
    }

    /// Takes the copy of `shard` off the node.
    fn take(&mut self, shard: &ShardId) {
        self.shards.remove(shard);
        self.buckets.remove(shard);
    }

    /// The slots in Java's order: primaries, then replicas, each in the
    /// order they were put.
    fn ordered_slots(&self) -> Vec<Slot> {
        let mut keyed: Vec<(bool, u64, Slot)> = self
            .shards
            .iter()
            .map(|(shard, slot)| {
                let bucket = self.buckets.get(shard).copied();
                debug_assert!(bucket.is_some(), "{shard} on a node without a bucket");
                let (primary, place) = bucket.unwrap_or((false, 0));
                (!primary, place, *slot)
            })
            .collect();
        keyed.sort_unstable();
        keyed.into_iter().map(|(_, _, s)| s).collect()
    }

    /// How many copies it holds.
    pub fn len(&self) -> usize {
        self.shards.len()
    }

    /// Whether it holds none.
    pub fn is_empty(&self) -> bool {
        self.shards.is_empty()
    }
}

/// `RoutingNodes`, built for one allocation round.
#[derive(Debug, Clone)]
pub struct RoutingNodes {
    slots: Vec<Option<Copy>>,
    nodes: HashMap<String, RoutingNode>,
    /// The node ids as Java's `HashMap` of them holds them: removing one
    /// never shrinks its table, so the order is kept, not rebuilt.
    node_ids: JavaHashSet,
    assigned: HashMap<ShardId, Vec<Slot>>,
    unassigned: Vec<Copy>,
    ignored: Vec<Copy>,
    inactive_primaries: usize,
    inactive_shards: usize,
    relocating: usize,
    recoveries: Recoveries,
}

impl RoutingNodes {
    /// `new RoutingNodes(clusterState, false)`: every data node, then each
    /// copy where the routing table puts it. A relocating copy adds its
    /// target on the target node. An unassigned copy is unassigned since
    /// the nanos `delays` keeps for it, else since `read_nanos`: Java
    /// resets the time of a state it reads to its own clock.
    ///
    /// # Errors
    ///
    /// [`AllocationError::Inconsistent`] when two copies of a shard share a
    /// node, or a peer recovery has no primary.
    pub fn new(
        state: &ClusterState,
        delays: &DelayClock,
        read_nanos: i64,
    ) -> Result<Self, AllocationError> {
        let mut nodes = Self {
            slots: Vec::new(),
            // ALLOC: one entry per node in the state.
            nodes: HashMap::with_capacity(state.nodes.nodes.len()),
            node_ids: JavaHashSet::new(),
            assigned: HashMap::new(),
            unassigned: Vec::new(),
            ignored: Vec::new(),
            inactive_primaries: 0,
            inactive_shards: 0,
            relocating: 0,
            recoveries: Recoveries::default(),
        };
        for (id, node) in state.nodes.nodes.iter() {
            if node.roles.iter().any(|r| r.can_contain_data) {
                nodes.add_node(id, Some(node.clone()));
            }
        }
        for (_, table) in state.routing_table.indices.iter() {
            for (_, shard_table) in table.shards.iter() {
                let shard = ShardId::new(&table.index, shard_table.shard_id);
                let table_primary = shard_table
                    .shards
                    .iter()
                    .rev()
                    .find(|r| r.primary)
                    .map(|r| copy_of(&shard, r, delays, read_nanos));
                for routing in &shard_table.shards {
                    let copy = copy_of(&shard, routing, delays, read_nanos);
                    nodes.add_from_table(state, copy, table_primary.as_ref())?;
                }
            }
        }
        Ok(nodes)
    }

    fn add_from_table(
        &mut self,
        state: &ClusterState,
        copy: Copy,
        table_primary: Option<&Copy>,
    ) -> Result<(), AllocationError> {
        let Some(node) = copy.node().map(str::to_owned) else {
            self.unassigned.push(copy);
            return Ok(());
        };
        self.ensure_node(state, &node);
        let target = copy.relocation_target();
        let initializing = copy.initializing();
        let primary = copy.primary();
        let slot = self.place(copy.clone())?;
        self.assigned_add(&copy.shard, slot);
        if let Some(target) = target {
            self.relocating = self.relocating.saturating_add(1);
            let to = target.node().unwrap_or_default().to_owned();
            self.ensure_node(state, &to);
            self.update_recovery_counts(&target, true, table_primary)?;
            let target_slot = self.place(target.clone())?;
            self.assigned_add(&target.shard, target_slot);
        } else if initializing {
            if primary {
                self.inactive_primaries = self.inactive_primaries.saturating_add(1);
            }
            self.inactive_shards = self.inactive_shards.saturating_add(1);
            self.update_recovery_counts(&copy, true, table_primary)?;
        }
        Ok(())
    }

    /// `nodesToShards.computeIfAbsent` for a node the table names.
    fn ensure_node(&mut self, state: &ClusterState, id: &str) {
        self.node_ids.compute_if_absent(id);
        if !self.nodes.contains_key(id) {
            // ALLOC: one entry per node the table names.
            self.nodes.insert(
                id.to_owned(),
                RoutingNode::new(id, state.nodes.nodes.get(id).cloned()),
            );
        }
    }

    /// `nodesToShards.put` for a data node of the cluster.
    fn add_node(&mut self, id: &str, node: Option<DiscoveryNode>) {
        // ALLOC: one entry per node of the cluster.
        self.nodes.insert(id.to_owned(), RoutingNode::new(id, node));
        self.node_ids.insert(id);
    }

    /// Puts `copy` in a new slot on its node (`RoutingNode.add`).
    fn place(&mut self, copy: Copy) -> Result<Slot, AllocationError> {
        let slot = self.slots.len();
        let node_id = copy.node().unwrap_or_default().to_owned();
        let node = self
            .nodes
            .get_mut(&node_id)
            .ok_or_else(|| AllocationError::inconsistent(format!("no routing node [{node_id}]")))?;
        if node.shards.contains_key(&copy.shard) {
            return Err(AllocationError::inconsistent(format!(
                "Trying to add a shard {} to a node [{node_id}] where it already exists",
                copy.shard
            )));
        }
        node.shards.insert(copy.shard.clone(), slot);
        node.bucket_put(&copy.shard, copy.primary());
        // ALLOC: one slot per copy placed this round.
        self.slots.push(Some(copy));
        Ok(slot)
    }

    fn assigned_add(&mut self, shard: &ShardId, slot: Slot) {
        // ALLOC: one entry per assigned copy.
        self.assigned.entry(shard.clone()).or_default().push(slot);
    }

    fn assigned_remove(&mut self, shard: &ShardId, slot: Slot) {
        if let Some(list) = self.assigned.get_mut(shard) {
            list.retain(|s| *s != slot);
        }
    }

    /// The copy in `slot`.
    pub fn at(&self, slot: Slot) -> Option<&Copy> {
        self.slots.get(slot).and_then(Option::as_ref)
    }

    fn copy_at(&self, slot: Slot) -> Result<Copy, AllocationError> {
        self.at(slot)
            .cloned()
            .ok_or_else(|| AllocationError::inconsistent(format!("no copy in slot {slot}")))
    }

    /// The slots of a shard's assigned copies, relocation targets included,
    /// in Java's list order.
    pub(crate) fn assigned_slots(&self, shard: &ShardId) -> Vec<Slot> {
        self.assigned.get(shard).cloned().unwrap_or_default()
    }

    /// `assignedShards(shardId)`.
    pub fn assigned_copies(&self, shard: &ShardId) -> Vec<&Copy> {
        self.assigned
            .get(shard)
            .map(|slots| slots.iter().filter_map(|s| self.at(*s)).collect())
            .unwrap_or_default()
    }

    /// `getByAllocationId`: the slot of the assigned copy with that id.
    pub fn by_allocation_id(&self, shard: &ShardId, id: &str) -> Option<Slot> {
        self.assigned
            .get(shard)?
            .iter()
            .copied()
            .find(|s| self.at(*s).is_some_and(|c| c.allocation_id() == Some(id)))
    }

    /// The copy with that allocation id, when one is assigned.
    pub fn copy_by_allocation_id(&self, shard: &ShardId, id: &str) -> Option<&Copy> {
        self.by_allocation_id(shard, id).and_then(|s| self.at(s))
    }

    /// The node `id`, when it is in the round.
    pub fn node(&self, id: &str) -> Option<&RoutingNode> {
        self.nodes.get(id)
    }

    /// The copy of `shard` on node `id` (`RoutingNode.getByShardId`).
    pub(crate) fn slot_on(&self, id: &str, shard: &ShardId) -> Option<Slot> {
        self.nodes.get(id)?.shards.get(shard).copied()
    }

    /// How many nodes the round has (`size()`).
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// The nodes in the order Java's `HashMap` of them iterates.
    pub(crate) fn node_ids_in_java_order(&self) -> Vec<String> {
        self.node_ids
            .ordered()
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    /// The copies on node `id` in `RoutingNode`'s order: primaries, then
    /// replicas, each in the order they were put on the node.
    pub(crate) fn slots_on(&self, id: &str) -> Vec<Slot> {
        self.nodes
            .get(id)
            .map(RoutingNode::ordered_slots)
            .unwrap_or_default()
    }

    /// `numberOfOwningShards` and `numberOfOwningPrimaryShards` of node
    /// `id`, or their `ForIndex` forms: copies not relocating away.
    pub fn owning_counts(&self, id: &str, index: Option<&str>) -> (usize, usize) {
        let Some(node) = self.nodes.get(id) else {
            return (0, 0);
        };
        node.shards
            .iter()
            .filter(|(shard, _)| index.is_none_or(|name| shard.index.name == name))
            .filter_map(|(_, slot)| self.at(*slot))
            .filter(|c| !c.relocating())
            .fold((0, 0), |(all, primaries), c| {
                (
                    all.saturating_add(1),
                    primaries.saturating_add(usize::from(c.primary())),
                )
            })
    }

    /// Takes node `id` out of the round (the dead-node iterator's remove).
    pub(crate) fn remove_node(&mut self, id: &str) {
        self.nodes.remove(id);
        self.node_ids.remove(id);
    }

    /// The unassigned copies.
    pub fn unassigned(&self) -> &[Copy] {
        &self.unassigned
    }

    /// The unassigned copies, to update in place.
    pub(crate) fn unassigned_mut(&mut self) -> &mut [Copy] {
        &mut self.unassigned
    }

    /// The unassigned copies this round ignored.
    pub fn ignored(&self) -> &[Copy] {
        &self.ignored
    }

    /// Every assigned copy except relocation targets, node by node in
    /// Java's map order, each node's in its own order: the routing table's
    /// assigned entries (`RoutingTable.Builder.updateNodes`).
    pub(crate) fn table_copies(&self) -> Vec<&Copy> {
        let mut copies = Vec::new();
        for id in self.node_ids.ordered() {
            for slot in self.slots_on(id) {
                if let Some(copy) = self.at(slot).filter(|c| !c.is_relocation_target()) {
                    // ALLOC: one reference per assigned copy.
                    copies.push(copy);
                }
            }
        }
        copies
    }

    /// `hasInactivePrimaries`, `hasInactiveShards` and
    /// `getRelocatingShardCount`, as counted while copies moved.
    pub fn counts(&self) -> (usize, usize, usize) {
        (
            self.inactive_primaries,
            self.inactive_shards,
            self.relocating,
        )
    }

    /// `activePrimary`: the shard's active primary.
    pub fn active_primary(&self, shard: &ShardId) -> Option<&Copy> {
        self.assigned_copies(shard)
            .into_iter()
            .find(|c| c.primary() && c.active())
    }

    /// `allReplicasActive`: at least `replicas` + 1 assigned copies, all
    /// active.
    pub fn all_replicas_active(&self, shard: &ShardId, replicas: i32) -> bool {
        let copies = self.assigned_copies(shard);
        let wanted = usize::try_from(replicas).unwrap_or(0).saturating_add(1);
        !copies.is_empty() && copies.len() >= wanted && copies.iter().all(|c| c.active())
    }

    /// The recovery counts per node.
    pub fn recoveries(&self) -> &Recoveries {
        &self.recoveries
    }
}

fn copy_of(shard: &ShardId, routing: &ShardRouting, delays: &DelayClock, read_nanos: i64) -> Copy {
    let nanos = routing
        .unassigned_info
        .as_ref()
        .and_then(|info| delays.nanos(shard, routing.primary, info))
        .unwrap_or(read_nanos);
    Copy {
        shard: shard.clone(),
        routing: routing.clone(),
        unassigned_nanos: nanos,
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
