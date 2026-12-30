//! Moving copies off nodes they may not stay on (`moveShards`,
//! `decideMove`) and the order the nodes give them up in
//! (`RoutingNodes.nodeInterleavedShardIterator`).

use std::collections::VecDeque;

use super::settings::Movement;
use super::{Local, Tools, local};
use crate::allocation::RoutingAllocation;
use crate::copy::UNAVAILABLE_SIZE;
use crate::decision::Kind;
use crate::error::AllocationError;
use crate::nodes::{RoutingNodes, Slot};
use crate::random::{Randomness, shuffle};

impl Local<'_> {
    /// `moveShards`.
    pub(super) fn move_shards(
        &mut self,
        round: &mut RoutingAllocation<'_>,
        tools: &mut Tools<'_>,
    ) -> Result<(), AllocationError> {
        // ALLOC: the node order, one index per data node.
        for at in self.order.clone() {
            let id = self.nodes[at].id.clone();
            self.check_eligible(round, &id)?;
        }
        let walk = interleaved(round.routing_nodes(), self.settings.movement, tools.random);
        let mut primaries_throttled = false;
        for slot in walk {
            if self.deciders.can_move_any_shard(round)?.kind() != Kind::Yes {
                return Ok(());
            }
            if self.order.len() == self.ineligible.len() {
                return Ok(());
            }
            let Some(copy) = round.routing_nodes().at(slot).cloned() else {
                continue;
            };
            if !local(round, &copy)? {
                continue;
            }
            if self.settings.movement == Movement::PrimaryFirst
                && primaries_throttled
                && !copy.primary()
            {
                return Ok(());
            }
            let away = self.deciders.can_move_away(&copy, round)?.kind();
            if away != Kind::Yes {
                if copy.primary() && away == Kind::Throttle {
                    primaries_throttled = true;
                }
                continue;
            }
            let Some(target) = self.decide_move(round, &copy)? else {
                continue;
            };
            let source = self.model(copy.node().unwrap_or_default())?;
            self.nodes[source].remove(&copy);
            self.total = self.total.saturating_sub(1);
            let target_id = self.nodes[target].id.clone();
            let size = round.cluster_info().shard_size(&copy, UNAVAILABLE_SIZE);
            let target_slot = round.routing_nodes_mut().relocate_shard(
                slot,
                &target_id,
                size,
                tools.changes,
                tools.ids,
            )?;
            let moved = round
                .routing_nodes()
                .at(target_slot)
                .cloned()
                .ok_or_else(|| {
                    AllocationError::inconsistent("a relocation target slot is empty")
                })?;
            self.nodes[target].add(moved, Some(target_slot));
            self.total = self.total.saturating_add(1);
            self.check_eligible(round, &target_id)?;
        }
        Ok(())
    }

    /// `decideMove` without explanations: the model node a started copy
    /// that may not stay must move to, lightest first; `None` when it may
    /// stay or no node takes it.
    fn decide_move(
        &mut self,
        round: &RoutingAllocation<'_>,
        copy: &crate::copy::Copy,
    ) -> Result<Option<usize>, AllocationError> {
        if !local(round, copy)? || !copy.started() {
            return Ok(None);
        }
        let node_id = copy.node().unwrap_or_default();
        let source = self.model(node_id)?;
        let routing = round
            .routing_nodes()
            .node(node_id)
            .ok_or_else(|| AllocationError::inconsistent(format!("no node [{node_id}]")))?;
        if self.deciders.can_remain(copy, routing, round)?.kind() != Kind::No {
            return Ok(None);
        }
        let count = self.order.len();
        self.reset(&copy.shard.index.name, 0, count);
        // ALLOC: the node order, one index per data node.
        for at in self.order.clone() {
            if at == source {
                continue;
            }
            let id = &self.nodes[at].id;
            if self.ineligible.contains(id) {
                continue;
            }
            let target = round
                .routing_nodes()
                .node(id)
                .ok_or_else(|| AllocationError::inconsistent(format!("no node [{id}]")))?;
            if self
                .deciders
                .can_allocate_any_shard_to_node(target, round)?
                .kind()
                != Kind::Yes
            {
                // ALLOC: one entry per node of the round at most.
                self.ineligible.insert(id.clone());
                continue;
            }
            if self.deciders.can_allocate_on(copy, target, round)?.kind() == Kind::Yes {
                return Ok(Some(at));
            }
        }
        Ok(None)
    }
}

/// The copies in the order `nodeInterleavedShardIterator` hands them out,
/// as they stand when it starts: one from each node in turn. Java draws a
/// shuffle of the nodes whatever the strategy, and walks the shuffled
/// order only when there is no preference; otherwise primaries (or
/// replicas) of every node come out before any other copy.
pub(crate) fn interleaved(
    nodes: &RoutingNodes,
    movement: Movement,
    random: &mut dyn Randomness,
) -> Vec<Slot> {
    let ids = nodes.node_ids_in_java_order();
    // ALLOC: the node ids, one per data node.
    let mut shuffled = ids.clone();
    shuffle(&mut shuffled, random);
    let per_node = |order: &[String]| -> Vec<VecDeque<Slot>> {
        // ALLOC: each node's slots, one per assigned copy.
        order.iter().map(|id| nodes.slots_on(id).into()).collect()
    };
    let primary = |slot: Slot| nodes.at(slot).is_some_and(crate::copy::Copy::primary);
    match movement {
        Movement::NoPreference => round_robin(per_node(&shuffled)),
        Movement::PrimaryFirst => preferring(per_node(&ids), true, primary),
        Movement::ReplicaFirst => preferring(per_node(&ids), false, primary),
    }
}

fn round_robin(mut queue: Vec<VecDeque<Slot>>) -> Vec<Slot> {
    let mut out = Vec::new();
    // ALLOC: one index per node.
    let mut live: VecDeque<usize> = (0..queue.len()).collect();
    while let Some(at) = live.pop_front() {
        if let Some(slot) = queue[at].pop_front() {
            // ALLOC: one entry per assigned copy.
            out.push(slot);
            live.push_back(at);
        }
    }
    out
}

/// `buildIteratorForMovementStrategy`: the node iterators in a queue;
/// each turn takes the next copy of the front node; a preferred copy
/// sends the node to the back, any other copy waits with its node in a
/// second queue (for replicas first, a node waits once per primary it
/// passes). Once no node has a preferred copy left, the waiting copies
/// come out, then the waiting nodes' remaining copies in turn.
fn preferring(
    mut nodes: Vec<VecDeque<Slot>>,
    primaries: bool,
    primary: impl Fn(Slot) -> bool,
) -> Vec<Slot> {
    let mut out = Vec::new();
    // ALLOC: one index per node.
    let mut queue: VecDeque<usize> = (0..nodes.len()).collect();
    let mut waiting: VecDeque<Slot> = VecDeque::new();
    let mut parked: VecDeque<usize> = VecDeque::new();
    'next: loop {
        while let Some(at) = queue.pop_front() {
            if primaries {
                if let Some(slot) = nodes[at].pop_front() {
                    if primary(slot) {
                        queue.push_back(at);
                        out.push(slot);
                        continue 'next;
                    }
                    waiting.push_back(slot);
                    parked.push_back(at);
                }
            } else {
                while let Some(slot) = nodes[at].pop_front() {
                    if !primary(slot) {
                        queue.push_back(at);
                        out.push(slot);
                        continue 'next;
                    }
                    waiting.push_back(slot);
                    parked.push_back(at);
                }
            }
        }
        if let Some(slot) = waiting.pop_front() {
            out.push(slot);
            continue;
        }
        while let Some(&at) = parked.front() {
            if let Some(slot) = nodes[at].pop_front() {
                parked.rotate_left(1);
                out.push(slot);
                continue 'next;
            }
            parked.pop_front();
        }
        return out;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_robin_takes_one_per_node_in_turn() {
        let walk = round_robin(vec![
            VecDeque::from([1, 2, 3]),
            VecDeque::new(),
            VecDeque::from([4]),
        ]);
        assert_eq!(walk, [1, 4, 2, 3]);
    }

    #[test]
    fn primaries_first_then_waiting_replicas_then_the_rest() {
        // Even slots are primaries; each node lists primaries first.
        let nodes = vec![VecDeque::from([0, 2, 1, 3]), VecDeque::from([4, 5, 7])];
        let walk = preferring(nodes, true, |s| s % 2 == 0);
        assert_eq!(walk, [0, 4, 2, 5, 1, 7, 3]);
    }

    #[test]
    fn replicas_first_park_every_primary_passed() {
        let nodes = vec![VecDeque::from([0, 2, 1, 3]), VecDeque::from([4, 5])];
        let walk = preferring(nodes, false, |s| s % 2 == 0);
        assert_eq!(walk, [1, 5, 3, 0, 2, 4]);
    }
}
