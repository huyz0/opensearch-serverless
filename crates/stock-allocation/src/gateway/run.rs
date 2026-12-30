//! A round of the gateway allocators: primaries batch by batch, then
//! replicas, each batch fetched before its copies are decided.
//!
//! Ported from `AllocationService.allocateAllUnassignedShards` and
//! `ShardsBatchGatewayAllocator.java` at 3.10.0 (`beforeAllocation`,
//! `innerAllocateUnassignedBatch` with `BatchRunnableExecutor`'s shuffle,
//! `fetchDataAndCleanIneligibleShards`, `applyStartedShards`,
//! `applyFailedShards`) with `PrimaryShardBatchAllocator.allocateUnassignedBatch`,
//! `ReplicaShardBatchAllocator.allocateUnassignedBatch`'s decisions made
//! without data, and `BaseGatewayShardAllocator.executeDecision`. A
//! replica the deciders let go somewhere needs the store fetch, which is
//! not ported yet: such a round is refused.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use oss_stock_cluster_state::routing::recovery::RecoverySource;
use oss_stock_wire::shard::{Index as WireIndex, ShardId as WireShardId};
use oss_transport::version::WireVersion;

use super::fetch::Fetched;
use super::primary::{self, Decided};
use super::{Fetch, FetchKind, GatewayCache};
use crate::allocation::RoutingAllocation;
use crate::balancer::Tools;
use crate::copy::{Copy, ShardId, UNAVAILABLE_SIZE};
use crate::deciders::Deciders;
use crate::decision::Kind;
use crate::error::AllocationError;
use crate::random::shuffle;
use crate::unassigned::{reason, status};

/// `cluster.allocator.existing_shards_allocator.batch_enabled`.
const BATCH_MODE: &str = "cluster.allocator.existing_shards_allocator.batch_enabled";
/// 2.14.0, the first version every node must run for batch mode.
const BATCH_MIN_VERSION: u32 = 2_140_099;

/// `allocateExistingUnassignedShards` in batch mode: `beforeAllocation`,
/// the primaries' batches, then the replicas'.
///
/// # Errors
///
/// [`AllocationError::Unsupported`] when batch mode is off, for a primary
/// restored from a snapshot, or for a replica that needs its store fetch.
pub(crate) fn allocate_existing(
    round: &mut RoutingAllocation<'_>,
    deciders: &Deciders,
    tools: &mut Tools<'_>,
    gateway: &mut GatewayCache,
) -> Result<(), AllocationError> {
    if !batch_mode(round)? {
        return refuse_single_shard_mode(round);
    }
    gateway.ensure_primary_recency(round);
    for primary in [true, false] {
        let mut ids = gateway.create_and_update(round, primary)?;
        shuffle(&mut ids, tools.random);
        for id in ids {
            if primary {
                primary_batch(round, deciders, tools, gateway, &id)?;
            } else {
                replica_batch(round, deciders, tools, gateway, &id)?;
            }
        }
    }
    Ok(())
}

/// `applyStartedShards`: a started copy's shard leaves both batches.
pub(crate) fn applied_started(cache: &mut GatewayCache, started: &[ShardId]) {
    for shard in started {
        cache.remove_from_both(shard);
    }
}

/// `applyFailedShards`: a failed copy's shard leaves both batches.
pub(crate) fn applied_failed(cache: &mut GatewayCache, failed: &[ShardId]) {
    applied_started(cache, failed);
}

/// `isBatchModeEnabled`: the node setting, and every node on 2.14 or
/// later.
fn batch_mode(round: &RoutingAllocation<'_>) -> Result<bool, AllocationError> {
    let on = match round.settings().get(BATCH_MODE) {
        None | Some("true") => true,
        Some("false") => false,
        Some(other) => {
            return Err(AllocationError::setting(
                BATCH_MODE,
                format!("Failed to parse value [{other}] as only [true] or [false] are allowed."),
            ));
        }
    };
    let oldest = round
        .state()
        .nodes
        .nodes
        .iter()
        .map(|(_, n)| n.version.id())
        .min()
        .unwrap_or(WireVersion::SHELL.id());
    Ok(on && oldest >= BATCH_MIN_VERSION)
}

/// One shard at a time (`GatewayAllocator`) is not ported: a round in
/// that mode is refused when some unassigned copy is one it would take,
/// and otherwise leaves every copy to the balancer, as it would.
fn refuse_single_shard_mode(round: &RoutingAllocation<'_>) -> Result<(), AllocationError> {
    let taken = round.routing_nodes().unassigned().iter().any(|c| {
        primary::responsible(c)
            || (!c.primary()
                && c.unassigned_info()
                    .is_some_and(|i| i.reason != reason::INDEX_CREATED))
    });
    if taken {
        Err(AllocationError::unsupported(
            "gateway allocation",
            "one shard at a time (batch mode off or a node before 2.14)",
        ))
    } else {
        Ok(())
    }
}

fn data_nodes<'s>(round: &RoutingAllocation<'s>) -> Vec<&'s oss_transport::node::DiscoveryNode> {
    round
        .state()
        .nodes
        .nodes
        .iter()
        .map(|(_, n)| n)
        .filter(|n| n.roles.iter().any(|r| r.can_contain_data))
        .collect()
}

/// `PrimaryShardBatchAllocator.allocateUnassignedBatch`.
fn primary_batch(
    round: &mut RoutingAllocation<'_>,
    deciders: &Deciders,
    tools: &mut Tools<'_>,
    gateway: &mut GatewayCache,
    id: &str,
) -> Result<(), AllocationError> {
    let Some(batch) = gateway.started.by_id.get(id) else {
        return Ok(());
    };
    let copies: Vec<Copy> = batch.shards.values().map(|s| s.copy.clone()).collect();
    let batched: HashSet<ShardId> = copies.iter().map(|c| c.shard.clone()).collect();
    let mut ineligible: Vec<ShardId> = Vec::new();
    for copy in &copies {
        if !primary::responsible(copy) {
            ineligible.push(copy.shard.clone());
        } else if matches!(
            copy.routing.recovery_source,
            Some(RecoverySource::Snapshot(_))
        ) {
            return Err(AllocationError::unsupported(
                "gateway allocation",
                format!("{} restores from a snapshot", copy.shard),
            ));
        }
    }
    let data = fetch(
        round,
        gateway,
        FetchKind::Started,
        id,
        &ineligible,
        copies.len(),
    )?;
    let ineligible: HashSet<ShardId> = ineligible.into_iter().collect();
    walk(round, tools, |round, copy| {
        if !copy.primary() || !batched.contains(&copy.shard) {
            return Ok(None);
        }
        if ineligible.contains(&copy.shard) {
            return Ok(Some(Decided::NotTaken));
        }
        let pending = round.pending_fetch();
        let decided = primary::decide(copy, round, deciders, data.as_deref(), pending)?;
        if data.is_none() {
            round.set_pending_fetch();
        }
        refuse_auto_restore(copy, &decided, round)?;
        Ok(Some(decided))
    })
}

/// `maybeAutoRestoreFromRemoteStore` is not ported: a primary it would
/// turn into a remote-store recovery is refused.
fn refuse_auto_restore(
    copy: &Copy,
    decided: &Decided,
    round: &RoutingAllocation<'_>,
) -> Result<(), AllocationError> {
    if !matches!(decided, Decided::Ignore(status::NO_VALID_SHARD_COPY))
        || !matches!(
            copy.routing.recovery_source,
            Some(RecoverySource::ExistingStore { .. })
        )
        || copy.unassigned_info().is_some_and(|i| i.delayed)
    {
        return Ok(());
    }
    let index = round.index(&copy.shard)?;
    let on = |key: &str| index.settings.get(key) == Some("true");
    if index.state == 0
        && on("index.remote_store.enabled")
        && on("index.remote_store.fencing.enabled")
        && on("index.remote_store.auto_restore.enabled")
    {
        return Err(AllocationError::unsupported(
            "gateway allocation",
            format!("{} would restore from the remote store", copy.shard),
        ));
    }
    Ok(())
}

/// `ReplicaShardBatchAllocator.allocateUnassignedBatch` for the replicas
/// it decides without data; one it would fetch for is refused.
fn replica_batch(
    round: &mut RoutingAllocation<'_>,
    deciders: &Deciders,
    tools: &mut Tools<'_>,
    gateway: &mut GatewayCache,
    id: &str,
) -> Result<(), AllocationError> {
    let Some(batch) = gateway.store.by_id.get(id) else {
        return Ok(());
    };
    let copies: Vec<Copy> = batch.shards.values().map(|s| s.copy.clone()).collect();
    let batched: HashMap<ShardId, Copy> = copies
        .iter()
        .map(|c| (c.shard.clone(), c.clone()))
        .collect();
    let mut decided: HashMap<ShardId, Decided> = HashMap::new();
    for copy in &copies {
        decided.insert(copy.shard.clone(), without_data(copy, round, deciders)?);
    }
    let ineligible: Vec<ShardId> = decided.keys().cloned().collect();
    fetch(
        round,
        gateway,
        FetchKind::Store,
        id,
        &ineligible,
        copies.len(),
    )?;
    walk(round, tools, |round, copy| {
        let Some(batched) = batched.get(&copy.shard).filter(|_| !copy.primary()) else {
            return Ok(None);
        };
        let same = batched == copy;
        match decided.get(&copy.shard) {
            Some(d) if same => Ok(Some(d.clone())),
            _ => without_data(copy, round, deciders).map(Some),
        }
    })
}

/// `getUnassignedShardAllocationDecision` without data.
fn without_data(
    copy: &Copy,
    round: &RoutingAllocation<'_>,
    deciders: &Deciders,
) -> Result<Decided, AllocationError> {
    let responsible = !copy.primary()
        && copy.unassigned()
        && copy
            .unassigned_info()
            .is_some_and(|i| i.reason != reason::INDEX_CREATED);
    if !responsible {
        return Ok(Decided::NotTaken);
    }
    let mut made = Kind::No;
    for node in data_nodes(round) {
        let Some(routing) = round.routing_nodes().node(&node.id) else {
            continue;
        };
        match deciders.can_allocate_on(copy, routing, round)?.kind() {
            Kind::Yes => {
                return Err(AllocationError::unsupported(
                    "gateway allocation",
                    format!("replica of {} needs the store fetch", copy.shard),
                ));
            }
            Kind::Throttle => made = Kind::Throttle,
            Kind::No => {}
        }
    }
    Ok(Decided::Ignore(if made == Kind::Throttle {
        status::DECIDERS_THROTTLED
    } else {
        status::DECIDERS_NO
    }))
}

/// `fetchDataAndCleanIneligibleShards`: the ineligible shards leave the
/// batch; what is left is fetched. `None` while any node is asked.
fn fetch(
    round: &mut RoutingAllocation<'_>,
    gateway: &mut GatewayCache,
    kind: FetchKind,
    id: &str,
    ineligible: &[ShardId],
    batched: usize,
) -> Result<Option<Vec<(String, super::fetch::NodeEntry)>>, AllocationError> {
    let primary = kind == FetchKind::Started;
    for shard in ineligible {
        gateway.batches_mut(primary).remove_shard(shard);
    }
    let eligible = batched.saturating_sub(ineligible.len());
    let batches = gateway.batches_mut(primary);
    let Some(batch) = batches.by_id.get_mut(id) else {
        return Ok(None);
    };
    if batch.shards.is_empty() && eligible == 0 {
        return Ok(None);
    }
    // ALLOC: one entry per batched shard, shared by every node's request.
    let shards: Arc<[(WireShardId, String)]> = batch
        .order
        .ordered()
        .into_iter()
        .filter_map(|s| batch.shards.get(s).map(|b| (wire(s), b.data_path.clone())))
        .collect();
    let ignored: Vec<(ShardId, Vec<String>)> = batch
        .shards
        .keys()
        .map(|s| (s.clone(), round.ignored_nodes(s)))
        .filter(|(_, nodes)| !nodes.is_empty())
        .collect();
    let mut asked = None;
    let mut reroute = false;
    let nodes = data_nodes(round);
    let all: HashSet<&str> = round
        .state()
        .nodes
        .nodes
        .iter()
        .map(|(id, _)| id.as_str())
        .collect();
    let fetched = batch
        .fetch
        .fetch_data(&all, &nodes, ignored, &mut asked, &mut reroute);
    gateway.reroute |= reroute;
    if let Some((fetch_round, ids)) = asked {
        for node in ids {
            // ALLOC: one request per data node not yet asked for the batch;
            // the shard list is shared.
            gateway.outbox.push(Fetch {
                node,
                kind,
                batch: id.to_owned(),
                round: fetch_round,
                shards: Arc::clone(&shards),
            });
        }
    }
    Ok(match fetched {
        Fetched::Waiting => None,
        Fetched::Data(data) => {
            // `FetchResult.processAllocation`: keep each shard off the
            // nodes it was kept off while the fetch ran.
            for (shard, nodes) in &data.ignored {
                for node in nodes {
                    round.ignore_shard_for_node(shard, node);
                }
            }
            Some(data.nodes)
        }
    })
}

/// Walks the unassigned copies as Java's iterator does, carrying out each
/// decision `decide` makes (`executeDecision`).
fn walk(
    round: &mut RoutingAllocation<'_>,
    tools: &mut Tools<'_>,
    mut decide: impl FnMut(
        &mut RoutingAllocation<'_>,
        &Copy,
    ) -> Result<Option<Decided>, AllocationError>,
) -> Result<(), AllocationError> {
    let mut at = 0;
    while let Some(copy) = round.routing_nodes().unassigned().get(at).cloned() {
        match decide(round, &copy)? {
            None | Some(Decided::NotTaken) => at = at.saturating_add(1),
            Some(Decided::Yes {
                node,
                allocation_id,
            }) => {
                let taken = round.routing_nodes_mut().take_unassigned(at);
                round.routing_nodes_mut().initialize_shard(
                    &taken,
                    &node,
                    Some(&allocation_id),
                    UNAVAILABLE_SIZE,
                    tools.changes,
                    tools.ids,
                )?;
            }
            Some(Decided::Ignore(why)) => {
                let taken = round.routing_nodes_mut().take_unassigned(at);
                round
                    .routing_nodes_mut()
                    .ignore_shard(taken, why, tools.changes);
            }
        }
    }
    Ok(())
}

fn wire(shard: &ShardId) -> WireShardId {
    WireShardId {
        index: WireIndex {
            name: shard.index.name.clone(),
            uuid: shard.index.uuid.clone(),
        },
        id: shard.id,
    }
}
