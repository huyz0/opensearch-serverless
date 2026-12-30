//! Moving copies from heavy to light nodes (`balance`,
//! `balanceByWeights`, `buildWeightOrderedIndices`, `tryRelocateShard`).

use std::cmp::{Ordering, Reverse};

use super::sorter::{ByWeight, by_spread};
use super::{Local, Tools};
use crate::copy::UNAVAILABLE_SIZE;

use crate::allocation::RoutingAllocation;
use crate::deciders::pool::{Pool, index_pool};
use crate::decision::Kind;
use crate::error::AllocationError;
use crate::java_hash::JavaHashSet;

/// `absDelta`.
fn abs_delta(lower: f32, higher: f32) -> f32 {
    (higher - lower).abs()
}

/// `lessThan`: deltas just above the threshold count as within it.
fn less_than(delta: f32, threshold: f32) -> bool {
    delta <= threshold + 0.001
}

impl Local<'_> {
    /// `balance`: nothing while rebalancing is not allowed or with a
    /// single node.
    pub(super) fn balance(
        &mut self,
        round: &mut RoutingAllocation<'_>,
        tools: &mut Tools<'_>,
    ) -> Result<(), AllocationError> {
        if round.pending_fetch() {
            return Ok(());
        }
        if self.deciders.can_rebalance(round)?.kind() != Kind::Yes {
            return Ok(());
        }
        if self.nodes.len() < 2 {
            return Ok(());
        }
        self.balance_by_weights(round, tools)
    }

    /// `balanceByWeights`: per index, widest spread first, moves a copy
    /// from the heaviest node to the lightest that may take it, until the
    /// spread is within the threshold.
    fn balance_by_weights(
        &mut self,
        round: &mut RoutingAllocation<'_>,
        tools: &mut Tools<'_>,
    ) -> Result<(), AllocationError> {
        let threshold = self.settings.threshold;
        for index in self.weight_ordered_indices(round)? {
            let metadata = round.state().metadata.indices.get(&index).ok_or_else(|| {
                AllocationError::IndexNotFound {
                    index: index.clone(),
                }
            })?;
            let mut relevant = 0;
            for i in 0..self.order.len() {
                let at = self.order[i];
                let node = &self.nodes[at];
                let takes = node.index(&index).is_some() || {
                    let routing = round.routing_nodes().node(&node.id).ok_or_else(|| {
                        AllocationError::inconsistent(format!("no node [{}]", node.id))
                    })?;
                    self.deciders
                        .can_allocate_index_on(metadata, routing, round)?
                        .kind()
                        != Kind::No
                };
                if takes {
                    // Java swaps the nodes alone; the weights follow on reset.
                    self.order.swap(i, relevant);
                    relevant = relevant.saturating_add(1);
                }
            }
            if relevant < 2 {
                continue;
            }
            self.reset(&index, 0, relevant);
            let mut low = 0;
            let mut high = relevant.saturating_sub(1);
            loop {
                let (min, max) = (self.order[low], self.order[high]);
                if self.nodes[max].shards_of(&index) > 0 {
                    let delta = abs_delta(self.sorted[low], self.sorted[high]);
                    let stop = less_than(delta, threshold);
                    let skip = stop
                        && low > 0
                        && high > 1
                        && abs_delta(self.sorted[0], self.sorted[high.saturating_sub(1)])
                            > threshold;
                    if stop && !skip {
                        break;
                    }
                    // Java skips only a delta of at most one, so a NaN delta tries.
                    let worth = !matches!(
                        delta.partial_cmp(&1.0),
                        Some(Ordering::Less | Ordering::Equal)
                    );
                    if !stop && worth && self.try_relocate(round, tools, min, max, &index)? {
                        self.sorted[low] = self.sorter_weight(self.order[low]);
                        self.sorted[high] = self.sorter_weight(self.order[high]);
                        ByWeight::new(&mut self.order, &mut self.sorted).sort(0, relevant);
                        low = 0;
                        high = relevant.saturating_sub(1);
                        continue;
                    }
                }
                if low.saturating_add(1) < high {
                    low = low.saturating_add(1);
                } else if low > 0 {
                    low = 0;
                    high = high.saturating_sub(1);
                } else {
                    break;
                }
            }
        }
        Ok(())
    }

    /// `buildWeightOrderedIndices`: the routing table's local-only
    /// indices, in the order Java's map of them iterates, sorted by the
    /// spread of their nodes' weights, widest first.
    fn weight_ordered_indices(
        &mut self,
        round: &RoutingAllocation<'_>,
    ) -> Result<Vec<String>, AllocationError> {
        let table = &round.state().routing_table;
        let mut names = JavaHashSet::new();
        for (name, _) in table.indices.iter() {
            names.insert(name);
        }
        let mut indices = Vec::new();
        for name in names.ordered() {
            let metadata = round.state().metadata.indices.get(name).ok_or_else(|| {
                AllocationError::IndexNotFound {
                    index: name.to_owned(),
                }
            })?;
            if index_pool(metadata) == Pool::LocalOnly {
                // ALLOC: one entry per index of the routing table.
                indices.push(name.to_owned());
            }
        }
        let count = self.order.len();
        // ALLOC: one delta per index of the routing table.
        let mut deltas = Vec::with_capacity(indices.len());
        for name in &indices {
            self.reset(name, 0, count);
            // `delta()`: the whole array's spread.
            deltas.push(self.sorted[count.saturating_sub(1)] - self.sorted[0]);
        }
        by_spread(&mut indices, &mut deltas);
        Ok(indices)
    }

    /// `tryRelocateShard`: the heaviest node's started copies of `index`,
    /// highest shard number first (primaries first when primaries are to
    /// balance), each until one may move to the lightest node. A
    /// throttled move counts in the model only and ends the attempt.
    fn try_relocate(
        &mut self,
        round: &mut RoutingAllocation<'_>,
        tools: &mut Tools<'_>,
        min: usize,
        max: usize,
        index: &str,
    ) -> Result<bool, AllocationError> {
        let Some(model) = self.nodes[max].index(index) else {
            return Ok(false);
        };
        let mut candidates: Vec<_> = model
            .copies()
            .iter()
            .filter(|c| c.copy.started())
            .cloned()
            // ALLOC: the copies of one index on one node.
            .collect();
        candidates.sort_by_key(|c| Reverse(c.copy.shard.id));
        if self.settings.prefer_primary_balance {
            candidates.sort_by_key(|c| !c.copy.primary());
        }
        let min_id = self.nodes[min].id.clone();
        for candidate in candidates {
            let copy = &candidate.copy;
            let rebalance = self.deciders.can_rebalance_copy(copy, round)?;
            if rebalance.kind() == Kind::No {
                continue;
            }
            let target = round
                .routing_nodes()
                .node(&min_id)
                .ok_or_else(|| AllocationError::inconsistent(format!("no node [{min_id}]")))?;
            let allocate = self.deciders.can_allocate_on(copy, target, round)?;
            if allocate.kind() == Kind::No {
                continue;
            }
            let name = &copy.shard.index.name;
            if self.settings.prefer_primary_balance
                && !self.settings.prefer_primary_rebalance
                && copy.primary()
                && self.nodes[max]
                    .primaries_of(name)
                    .saturating_sub(self.nodes[min].primaries_of(name))
                    < 2
            {
                continue;
            }
            if self.settings.prefer_primary_rebalance
                && copy.primary()
                && self.nodes[max]
                    .primaries()
                    .saturating_sub(self.nodes[min].primaries())
                    < 2
            {
                continue;
            }
            // `Decision.Multi` of the two: a throttle unless both say yes.
            let both_yes = allocate.kind() == Kind::Yes && rebalance.kind() == Kind::Yes;
            self.nodes[max].remove(copy);
            self.total = self.total.saturating_sub(1);
            let size = round.cluster_info().shard_size(copy, UNAVAILABLE_SIZE);
            if both_yes {
                let slot = candidate.slot.ok_or_else(|| {
                    AllocationError::inconsistent("a started model copy without a slot")
                })?;
                round.routing_nodes_mut().relocate_shard(
                    slot,
                    &min_id,
                    size,
                    tools.changes,
                    tools.ids,
                )?;
                let source = round.routing_nodes().at(slot).cloned().ok_or_else(|| {
                    AllocationError::inconsistent("a relocation source slot is empty")
                })?;
                self.nodes[min].add(source, Some(slot));
                self.total = self.total.saturating_add(1);
                return Ok(true);
            }
            let counted = copy.relocate(&min_id, size, String::new());
            self.nodes[min].add(counted, None);
            self.total = self.total.saturating_add(1);
            return Ok(false);
        }
        Ok(false)
    }
}
