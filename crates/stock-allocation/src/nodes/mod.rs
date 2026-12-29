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
}

impl RoutingNode {
    fn new(id: &str, node: Option<DiscoveryNode>) -> Self {
        Self {
            id: id.to_owned(),
            node,
            shards: HashMap::new(),
        }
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
    /// Node ids in the order they were added, for Java's map order.
    node_order: Vec<String>,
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
            nodes: HashMap::new(),
            node_order: Vec::new(),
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

    fn ensure_node(&mut self, state: &ClusterState, id: &str) {
        if !self.nodes.contains_key(id) {
            self.add_node(id, state.nodes.nodes.get(id).cloned());
        }
    }

    fn add_node(&mut self, id: &str, node: Option<DiscoveryNode>) {
        // ALLOC: one entry per node of the cluster.
        self.nodes.insert(id.to_owned(), RoutingNode::new(id, node));
        self.node_order.push(id.to_owned());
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

    /// The nodes in the order Java's `HashMap` of them iterates.
    pub(crate) fn node_ids_in_java_order(&self) -> Vec<String> {
        // `nodesToShards` is a `new HashMap<>()` the nodes were put into.
        let mut set = JavaHashSet::new();
        for id in &self.node_order {
            set.insert(id);
        }
        set.ordered().into_iter().map(str::to_owned).collect()
    }

    /// The copies on node `id`, primaries first, then by index and shard.
    pub(crate) fn slots_on(&self, id: &str) -> Vec<Slot> {
        let Some(node) = self.nodes.get(id) else {
            return Vec::new();
        };
        let mut slots: Vec<(bool, &str, i32, Slot)> = node
            .shards
            .iter()
            .map(|(shard, slot)| {
                let primary = self.at(*slot).is_some_and(Copy::primary);
                (!primary, shard.index.name.as_str(), shard.id, *slot)
            })
            .collect();
        slots.sort_unstable();
        slots.into_iter().map(|(_, _, _, s)| s).collect()
    }

    /// Takes node `id` out of the round (the dead-node iterator's remove).
    pub(crate) fn remove_node(&mut self, id: &str) {
        self.nodes.remove(id);
        self.node_order.retain(|n| n != id);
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

    /// Every assigned copy except relocation targets, node by node: the
    /// routing table's assigned entries (`RoutingTable.Builder.updateNodes`).
    pub fn table_copies(&self) -> impl Iterator<Item = &Copy> {
        self.slots
            .iter()
            .filter_map(Option::as_ref)
            .filter(|c| !c.is_relocation_target())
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
