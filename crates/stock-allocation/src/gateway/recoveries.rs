//! Between the primaries and the replicas: an initialising replica whose
//! node must copy files is cancelled when another node holds a copy that
//! could recover with no copying.
//!
//! Ported from `ShardsBatchGatewayAllocator.afterPrimariesBeforeReplicas`
//! and `ReplicaShardBatchAllocator.processExistingRecoveries` at 3.10.0.

use std::collections::HashMap;

use oss_stock_cluster_state::routing::shard::UnassignedInfo;

use super::{FetchKind, GatewayCache, replica, run};
use crate::allocation::RoutingAllocation;
use crate::balancer::Tools;
use crate::copy::{Copy, ShardId};
use crate::deciders::Deciders;
use crate::error::AllocationError;

/// `processExistingRecoveries` over the replicas' batches as the last
/// round left them, when some copy is not active: each batch with an
/// initialising replica that may find a better node is fetched, and
/// once its data is in, those replicas whose better node can recover
/// with no copying fail as `REALLOCATED_REPLICA`, all after the search.
pub(super) fn process_existing(
    round: &mut RoutingAllocation<'_>,
    deciders: &Deciders,
    tools: &mut Tools<'_>,
    gateway: &mut GatewayCache,
    millis: i64,
) -> Result<(), AllocationError> {
    if round.routing_nodes().counts().1 == 0 {
        return Ok(());
    }
    let initializing = initializing_replicas(round);
    // ALLOC: one entry per replica batch, one copy per batched shard.
    let batches: Vec<(String, Vec<Copy>)> = gateway
        .store
        .ids()
        .into_iter()
        .filter_map(|id| {
            let batch = gateway.store.by_id.get(&id)?;
            let copies = batch
                .order
                .ordered()
                .into_iter()
                .filter_map(|s| batch.shards.get(s).map(|b| b.copy.clone()))
                .collect();
            Some((id, copies))
        })
        .collect();
    let mut cancels: Vec<(Copy, UnassignedInfo)> = Vec::new();
    for (id, copies) in batches {
        // ALLOC: one reference per batched shard.
        let eligible: Vec<&Copy> = copies
            .iter()
            .filter(|c| !c.primary() && initializing.contains_key(&c.shard))
            .filter(|c| !replica::skips_recovery(c))
            .collect();
        if eligible.is_empty() {
            continue;
        }
        let Some(data) = run::fetch(round, gateway, FetchKind::Store, &id, &[], eligible.len())?
        else {
            continue;
        };
        for shard in eligible {
            for init in initializing.get(&shard.shard).into_iter().flatten() {
                if let Some(info) = replica::better_match(init, round, deciders, &data, millis)? {
                    // ALLOC: one entry per cancelled recovery.
                    cancels.push((init.clone(), info));
                }
            }
        }
    }
    for (copy, info) in cancels {
        let slot = copy
            .allocation_id()
            .and_then(|id| round.routing_nodes().by_allocation_id(&copy.shard, id))
            .ok_or_else(|| {
                AllocationError::inconsistent(format!(
                    "the initialising replica of {} to cancel is gone",
                    copy.shard
                ))
            })?;
        let nanos = round.nanos();
        round
            .routing_nodes_mut()
            .fail_shard(slot, &info, nanos, tools.changes)?;
    }
    Ok(())
}

/// The initialising replicas, relocation targets too, of each shard, in
/// the order Java lists them (`shardsWithState(INITIALIZING)`: node by
/// node, a shard at most once a node).
fn initializing_replicas(round: &RoutingAllocation<'_>) -> HashMap<ShardId, Vec<Copy>> {
    let nodes = round.routing_nodes();
    let mut by_shard: HashMap<ShardId, Vec<Copy>> = HashMap::new();
    for id in nodes.node_ids_in_java_order() {
        for slot in nodes.slots_on(&id) {
            if let Some(copy) = nodes.at(slot).filter(|c| !c.primary() && c.initializing()) {
                // ALLOC: one entry per initialising replica.
                by_shard
                    .entry(copy.shard.clone())
                    .or_default()
                    .push(copy.clone());
            }
        }
    }
    by_shard
}
