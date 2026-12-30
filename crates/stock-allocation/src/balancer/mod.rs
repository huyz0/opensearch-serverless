//! The balanced allocator (`BalancedShardsAllocator` with its
//! `LocalShardsBalancer`): places unassigned copies on the lightest node
//! that takes them, moves copies off nodes they may not stay on, then
//! moves copies from heavy to light nodes until every index is within
//! the threshold.
//!
//! Ported from `allocator/BalancedShardsAllocator.java` and
//! `allocator/LocalShardsBalancer.java` at 3.10.0. Not ported:
//! `RemoteShardsBalancer` (a round refuses indices in the remote-capable
//! pool), the explain mode (`decideShardAllocation`), the allocator
//! timeout, and cluster info: every expected size is unavailable until
//! the disk deciders bring it.

mod model;
mod moves;
mod rebalance;
pub(crate) mod settings;
mod sorter;
mod unassigned;
mod weights;

use std::collections::{HashMap, HashSet};

pub(crate) use self::unassigned::{java_cmp, priorities, priority_cmp};

use self::model::ModelNode;
use self::settings::BalancerSettings;
use self::sorter::ByWeight;
use self::weights::{Averages, Weights};
use crate::allocation::RoutingAllocation;
use crate::changes::Changes;
use crate::copy::{Copy, UNAVAILABLE_SIZE};
use crate::deciders::Deciders;
use crate::deciders::pool::{Pool, index_pool};
use crate::error::AllocationError;
use crate::ids::AllocationIds;
use crate::java_hash::JavaHashSet;
use crate::metadata_update::index_safe;
use crate::random::Randomness;
use crate::unassigned::status;

/// What a balancer step moves copies with.
pub(crate) struct Tools<'t> {
    pub changes: &'t mut Changes,
    pub ids: &'t mut dyn AllocationIds,
    pub random: &'t mut dyn Randomness,
}

/// `BalancedShardsAllocator.allocate`.
///
/// # Errors
///
/// A decider's error, a setting that does not parse, or
/// [`AllocationError::Unsupported`] when an index is in the
/// remote-capable pool.
pub(crate) fn allocate(
    round: &mut RoutingAllocation<'_>,
    deciders: &Deciders,
    tools: &mut Tools<'_>,
) -> Result<(), AllocationError> {
    if round.routing_nodes().node_count() == 0 {
        fail_new_primaries(round, tools.changes);
        return Ok(());
    }
    if let Some((name, _)) = round
        .state()
        .metadata
        .indices
        .iter()
        .find(|(_, index)| index_pool(index) == Pool::RemoteCapable)
    {
        return Err(AllocationError::unsupported(
            "allocation of remote-capable indices",
            format!("[{name}] is a remote snapshot index"),
        ));
    }
    let settings = BalancerSettings::read(round.settings())?;
    let mut local = Local::new(round, deciders, settings)?;
    local.allocate_unassigned(round, tools)?;
    local.move_shards(round, tools)?;
    local.balance(round, tools)?;
    Ok(())
}

/// `failAllocationOfNewPrimaries`: with no node at all, every primary
/// not yet tried is marked as refused by the deciders.
fn fail_new_primaries(round: &mut RoutingAllocation<'_>, changes: &mut Changes) {
    for copy in round.routing_nodes_mut().unassigned_mut() {
        if !copy.primary() {
            continue;
        }
        if let Some(info) = copy
            .routing
            .unassigned_info
            .as_mut()
            .filter(|i| i.last_allocation_status == status::NO_ATTEMPT)
        {
            info.last_allocation_status = status::DECIDERS_NO;
            changes.moved();
        }
    }
}

/// `LocalShardsBalancer`: the model of the round's nodes and the sorter
/// over it.
pub(crate) struct Local<'d> {
    deciders: &'d Deciders,
    settings: BalancerSettings,
    weights: Weights,
    /// The model nodes, in the order Java's map of them iterates.
    nodes: Vec<ModelNode>,
    by_id: HashMap<String, usize>,
    /// `sorter.modelNodes`: model node numbers, as the last sort left them.
    order: Vec<usize>,
    /// `sorter.weights`, place by place with `order`.
    sorted: Vec<f32>,
    /// The index the sorter last weighed for.
    sorting: String,
    total: i32,
    avg_primaries: f32,
    /// Per index: its primaries, and its copies of every kind.
    sizes: HashMap<String, (i32, i32)>,
    /// `inEligibleTargetNode`: nodes that take no copy at all.
    ineligible: HashSet<String>,
}

impl<'d> Local<'d> {
    fn new(
        round: &RoutingAllocation<'_>,
        deciders: &'d Deciders,
        settings: BalancerSettings,
    ) -> Result<Self, AllocationError> {
        let routing = round.routing_nodes();
        let mut sizes = HashMap::new();
        let mut all_primaries: i32 = 0;
        for (name, index) in round.state().metadata.indices.iter() {
            let int = |key: &str| -> i32 {
                index
                    .settings
                    .get(key)
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0)
            };
            let primaries = int("index.number_of_shards");
            let copies = int(crate::metadata_update::NUMBER_OF_REPLICAS)
                .wrapping_add(int("index.number_of_search_replicas"))
                .wrapping_add(1);
            all_primaries = all_primaries.wrapping_add(primaries);
            // ALLOC: one entry per index of the state.
            sizes.insert(name.clone(), (primaries, primaries.wrapping_mul(copies)));
        }
        let mut ids = JavaHashSet::new();
        let walk = routing.node_ids_in_java_order();
        for id in &walk {
            ids.insert(id);
        }
        // ALLOC: one model node per data node.
        let mut nodes: Vec<ModelNode> = ids.ordered().into_iter().map(ModelNode::new).collect();
        let by_id: HashMap<String, usize> = nodes
            .iter()
            .enumerate()
            // ALLOC: one entry per data node.
            .map(|(i, n)| (n.id.clone(), i))
            .collect();
        let mut total: i32 = 0;
        for id in &walk {
            let Some(&at) = by_id.get(id) else { continue };
            for slot in routing.slots_on(id) {
                let Some(copy) = routing.at(slot) else {
                    continue;
                };
                // A relocating copy's target stands for it.
                if local(round, copy)? && !copy.relocating() {
                    nodes[at].add(copy.clone(), Some(slot));
                    total = total.saturating_add(1);
                }
            }
        }
        let count = nodes.len();
        Ok(Self {
            deciders,
            weights: Weights::new(&settings),
            settings,
            // ALLOC: one index and one weight per data node.
            order: (0..count).collect(),
            sorted: vec![0.0; count],
            sorting: String::new(),
            nodes,
            by_id,
            total,
            avg_primaries: all_primaries as f32 / count as f32,
            sizes,
            ineligible: HashSet::new(),
        })
    }

    /// `sorter.reset(index, from, to)`: weighs the nodes in `from..to`
    /// for `index` and sorts them, lightest first.
    fn reset(&mut self, index: &str, from: usize, to: usize) {
        index.clone_into(&mut self.sorting);
        for i in from..to {
            self.sorted[i] = self.sorter_weight(self.order[i]);
        }
        ByWeight::new(&mut self.order, &mut self.sorted).sort(from, to);
    }

    /// `sorter.weight(node)`: the rebalance weight for the sorter's index.
    fn sorter_weight(&self, node: usize) -> f32 {
        self.weights
            .rebalance(self, &self.nodes[node], &self.sorting)
    }

    /// The model node of `id`.
    fn model(&self, id: &str) -> Result<usize, AllocationError> {
        self.by_id
            .get(id)
            .copied()
            .ok_or_else(|| AllocationError::inconsistent(format!("no model of node [{id}]")))
    }

    /// `checkAndAddInEligibleTargetNode`.
    fn check_eligible(
        &mut self,
        round: &RoutingAllocation<'_>,
        id: &str,
    ) -> Result<(), AllocationError> {
        let node = round
            .routing_nodes()
            .node(id)
            .ok_or_else(|| AllocationError::inconsistent(format!("no node [{id}]")))?;
        let decision = self.deciders.can_allocate_any_shard_to_node(node, round)?;
        if decision.kind() != crate::decision::Kind::Yes {
            // ALLOC: one entry per node of the round at most.
            self.ineligible.insert(id.to_owned());
        }
        Ok(())
    }
}

impl Averages for Local<'_> {
    fn shards(&self) -> f32 {
        let nodes = i32::try_from(self.nodes.len()).unwrap_or(i32::MAX).max(1);
        // Java divides the ints first.
        self.total.checked_div(nodes).unwrap_or(0) as f32
    }

    fn shards_of(&self, index: &str) -> f32 {
        let total = self.sizes.get(index).map_or(0, |s| s.1);
        total as f32 / self.nodes.len() as f32
    }

    fn primaries(&self) -> f32 {
        self.avg_primaries
    }

    fn primaries_of(&self, index: &str) -> f32 {
        let primaries = self.sizes.get(index).map_or(0, |s| s.0);
        primaries as f32 / self.nodes.len() as f32
    }
}

/// Whether `copy` is in the local-only pool (`getShardPool`).
fn local(round: &RoutingAllocation<'_>, copy: &Copy) -> Result<bool, AllocationError> {
    Ok(index_pool(index_safe(&round.state().metadata, &copy.shard)?) == Pool::LocalOnly)
}

/// `DiskThresholdDecider.getExpectedShardSize` and
/// `clusterInfo.getShardSize` with no cluster info: unavailable.
const EXPECTED_SIZE: i64 = UNAVAILABLE_SIZE;
