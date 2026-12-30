//! Where a replica goes when some node may still hold its files: to the
//! node whose store matches the primary's best (a no-op recovery first,
//! then the highest retained sequence number, then the most bytes alike),
//! and when an initialising replica could recover with no copying
//! elsewhere, its recovery is cancelled for that node.
//!
//! Ported from `ReplicaShardAllocator.java` at 3.10.0
//! (`isResponsibleFor`, `canBeAllocatedToAtLeastOneNode`,
//! `getAllocationDecision`, `findMatchingNodes`, `computeMatchingNode`,
//! `computeMatchingBytes`, `hasMatchingSyncId`,
//! `canPerformOperationBasedRecovery`, `cancelExistingRecoveryForBetterMatch`,
//! `MatchingNode`, `MatchingNodes`) and
//! `ReplicaShardBatchAllocator.getUnassignedShardAllocationDecision`,
//! without explanations. A search replica with no active primary is
//! refused.

use std::cmp::Ordering;
use std::collections::HashMap;

use oss_stock_cluster_state::routing::shard::UnassignedInfo;
use oss_stock_coordination::wire::node_text;
use oss_stock_wire::gateway::{RetentionLease, StoreFileMetadata, StoreFilesEntry};
use oss_transport::node::DiscoveryNode;

use super::Decided;
use super::fetch::{Answer, NodeEntry};
use crate::allocation::RoutingAllocation;
use crate::copy::Copy;
use crate::deciders::Deciders;
use crate::decision::Kind;
use crate::error::AllocationError;
use crate::java_hash::string_hash;
use crate::java_order::{HashOrder, Table};
use crate::unassigned::{plain, reason, status};

/// `INDEX_BLOCKS_SEARCH_ONLY_SETTING`.
const SEARCH_ONLY: &str = "index.blocks.search_only";

/// `isResponsibleFor`: an unassigned replica not of a new index.
pub(super) fn responsible(copy: &Copy) -> bool {
    !copy.primary()
        && copy.unassigned()
        && copy
            .unassigned_info()
            .is_some_and(|i| i.reason != reason::INDEX_CREATED)
}

/// `shouldSkipFetchForRecovery`: only an initialising replica that is
/// not a relocation, and not of a new index, may find a better node.
pub(super) fn skips_recovery(copy: &Copy) -> bool {
    copy.primary()
        || !copy.initializing()
        || copy.relocating_node().is_some()
        || copy
            .unassigned_info()
            .is_some_and(|i| i.reason == reason::INDEX_CREATED)
}

/// `canBeAllocatedToAtLeastOneNode`: yes as soon as one data node says
/// yes, else throttle if one does, else no.
fn anywhere(
    copy: &Copy,
    round: &RoutingAllocation<'_>,
    deciders: &Deciders,
) -> Result<Kind, AllocationError> {
    let mut made = Kind::No;
    for node in super::run::data_nodes(round) {
        let Some(routing) = round.routing_nodes().node(&node.id) else {
            continue;
        };
        match deciders.can_allocate_on(copy, routing, round)?.kind() {
            Kind::Yes => return Ok(Kind::Yes),
            Kind::Throttle => made = Kind::Throttle,
            Kind::No => {}
        }
    }
    Ok(made)
}

/// `AllocationStatus.fromDecision` of a no or a throttle.
fn status_of(kind: Kind) -> u8 {
    if kind == Kind::Throttle {
        status::DECIDERS_THROTTLED
    } else {
        status::DECIDERS_NO
    }
}

/// `getUnassignedShardAllocationDecision` without data: the decision when
/// the copy needs no fetch, `None` when it does.
pub(super) fn without_data(
    copy: &Copy,
    round: &RoutingAllocation<'_>,
    deciders: &Deciders,
) -> Result<Option<Decided>, AllocationError> {
    if !responsible(copy) {
        return Ok(Some(Decided::NotTaken));
    }
    match anywhere(copy, round, deciders)? {
        Kind::Yes => Ok(None),
        other => Ok(Some(Decided::Ignore(status_of(other)))),
    }
}

/// `getUnassignedShardAllocationDecision` with the batch's data, `None`
/// while it is fetched.
pub(super) fn decide(
    copy: &Copy,
    round: &mut RoutingAllocation<'_>,
    deciders: &Deciders,
    data: Option<&[(String, NodeEntry)]>,
) -> Result<Decided, AllocationError> {
    if let Some(decided) = without_data(copy, round, deciders)? {
        return Ok(decided);
    }
    let Some(data) = data else {
        round.set_pending_fetch();
        return Ok(Decided::Ignore(status::FETCHING_SHARD_DATA));
    };
    let stores = stores_of(copy, data);
    let Some(primary) = round.routing_nodes().active_primary(&copy.shard) else {
        return no_primary(copy, round);
    };
    let primary_node = primary.node().unwrap_or_default().to_owned();
    let Some(store) = find(&stores, &primary_node) else {
        return Ok(Decided::NotTaken);
    };
    let primary = Primary::new(&primary_node, store);
    let matches = find_matching(copy, round, deciders, false, &primary, &stores)?;
    if let Some(best) = matches.best {
        let Some(routing) = round.routing_nodes().node(best) else {
            return Err(AllocationError::inconsistent(format!(
                "node [{best}] has no routing"
            )));
        };
        return Ok(
            match deciders.can_allocate_on(copy, routing, round)?.kind() {
                Kind::Throttle => Decided::Ignore(status::DECIDERS_THROTTLED),
                _ => Decided::Yes {
                    node: best.to_owned(),
                    allocation_id: None,
                },
            },
        );
    }
    if matches.nodes.is_empty() && copy.unassigned_info().is_some_and(|i| i.delayed) {
        return Ok(Decided::Ignore(status::DELAYED_ALLOCATION));
    }
    Ok(Decided::NotTaken)
}

/// No active primary although a node would take the replica: Java
/// places a search replica of a search-only index on the first node that
/// says yes, which is not ported, and fails any other.
fn no_primary(copy: &Copy, round: &RoutingAllocation<'_>) -> Result<Decided, AllocationError> {
    let search_only = round.index(&copy.shard)?.settings.get(SEARCH_ONLY) == Some("true");
    if copy.search_only() && search_only {
        return Err(AllocationError::unsupported(
            "gateway allocation",
            format!("search replica of {} with no active primary", copy.shard),
        ));
    }
    Err(AllocationError::inconsistent(format!(
        "replica of {} may be allocated with no active primary",
        copy.shard
    )))
}

/// `cancelExistingRecoveryForBetterMatch`: the unassigned info to fail
/// the initialising replica `copy` with when another node could recover
/// it with no copying and its own node could not.
pub(super) fn better_match(
    copy: &Copy,
    round: &RoutingAllocation<'_>,
    deciders: &Deciders,
    data: &[(String, NodeEntry)],
    millis: i64,
) -> Result<Option<UnassignedInfo>, AllocationError> {
    let Some(primary) = round.routing_nodes().active_primary(&copy.shard) else {
        return Ok(None);
    };
    let primary_node = primary.node().unwrap_or_default().to_owned();
    let stores = stores_of(copy, data);
    let Some(store) = find(&stores, &primary_node) else {
        return Ok(None);
    };
    let primary = Primary::new(&primary_node, store);
    let matches = find_matching(copy, round, deciders, true, &primary, &stores)?;
    let Some(best) = matches.best else {
        return Ok(None);
    };
    let current = copy.node().unwrap_or_default();
    let noop = matches
        .nodes
        .iter()
        .any(|(node, m)| *node == best && m.noop);
    if best == current || !noop || operation_based(primary.store, &stores, current) {
        return Ok(None);
    }
    let text = |id: &str| discovery(round, id).map(node_text).unwrap_or_default();
    let mut info = plain(
        reason::REALLOCATED_REPLICA,
        format!(
            "existing allocation of replica to [{}] cancelled, can perform a noop recovery on [{}]",
            text(current),
            text(best)
        ),
        millis,
        false,
    );
    if let Some(previous) = copy.unassigned_info() {
        info.failed_node_ids = previous.failed_node_ids.clone();
    }
    Ok(Some(info))
}

fn discovery<'s>(round: &RoutingAllocation<'s>, id: &str) -> Option<&'s DiscoveryNode> {
    round.state().nodes.nodes.get(id)
}

/// One node's store as the decisions read it (`StoreFilesMetadata`): an
/// answer with no files and no failure is the cache's empty answer.
struct Store<'d> {
    files: &'d [StoreFileMetadata],
    user_data: &'d [(String, String)],
    leases: &'d [RetentionLease],
}

impl<'d> Store<'d> {
    fn of(entry: &'d StoreFilesEntry) -> Self {
        let snapshot = &entry.store.snapshot;
        if snapshot.files.is_empty() && entry.exception.is_none() {
            return Self {
                files: &[],
                user_data: &[],
                leases: &[],
            };
        }
        Self {
            files: &snapshot.files,
            user_data: &snapshot.commit_user_data,
            leases: &entry.store.leases,
        }
    }

    fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// `syncId`: the commit's `sync_id`.
    fn sync_id(&self) -> Option<&'d str> {
        self.user_data
            .iter()
            .find(|(k, _)| k == "sync_id")
            .map(|(_, v)| v.as_str())
    }

    /// `getPeerRecoveryRetentionLeaseRetainingSeqNo`: what the lease of
    /// node `id` retains, -1 without one.
    fn retaining(&self, id: &str) -> i64 {
        self.leases
            .iter()
            .find(|l| l.id.strip_prefix("peer_recovery/") == Some(id))
            .map_or(-1, |l| l.retaining_sequence_number)
    }
}

/// The active primary's node and store, its files by name
/// (`metadataSnapshot.asMap()`).
struct Primary<'p, 'd> {
    node: &'p str,
    store: &'p Store<'d>,
    files: HashMap<&'d str, &'d StoreFileMetadata>,
}

impl<'p, 'd> Primary<'p, 'd> {
    fn new(node: &'p str, store: &'p Store<'d>) -> Self {
        // ALLOC: one entry per file of the primary's store.
        let files = store.files.iter().map(|f| (f.name.as_str(), f)).collect();
        Self { node, store, files }
    }
}

/// Each node's store of the copy's shard, in the data's order.
fn stores_of<'d>(copy: &Copy, data: &'d [(String, NodeEntry)]) -> Vec<(&'d str, Store<'d>)> {
    // ALLOC: one borrowed view per node that answered.
    data.iter()
        .filter_map(|(node, entry)| match entry.answers.get(&copy.shard) {
            Some(Answer::Store(e)) => Some((node.as_str(), Store::of(e))),
            _ => None,
        })
        .collect()
}

fn find<'s, 'd>(stores: &'s [(&'d str, Store<'d>)], node: &str) -> Option<&'s Store<'d>> {
    stores.iter().find(|(n, _)| *n == node).map(|(_, s)| s)
}

/// `hasMatchingSyncId`.
fn same_sync_id(primary: &Store<'_>, replica: &Store<'_>) -> bool {
    primary.sync_id().is_some() && primary.sync_id() == replica.sync_id()
}

/// `canPerformOperationBasedRecovery` onto node `target`.
fn operation_based(primary: &Store<'_>, stores: &[(&str, Store<'_>)], target: &str) -> bool {
    match find(stores, target) {
        Some(store) if !store.is_empty() => {
            same_sync_id(primary, store) || primary.retaining(target) >= 0
        }
        _ => false,
    }
}

/// `MatchingNode`.
#[derive(Debug, Clone, Copy)]
struct Matching {
    bytes: i64,
    retaining: i64,
    noop: bool,
}

impl Matching {
    /// `computeMatchingNode`.
    fn of(primary: &Primary<'_, '_>, node: &str, replica: &Store<'_>) -> Self {
        let for_primary = primary.store.retaining(primary.node);
        let retaining = primary.store.retaining(node);
        let noop =
            (retaining >= for_primary && for_primary >= 0) || same_sync_id(primary.store, replica);
        // `computeMatchingBytes`: the replica's files the primary has alike.
        let bytes = replica
            .files
            .iter()
            .filter(|f| {
                primary
                    .files
                    .get(f.name.as_str())
                    .is_some_and(|p| same_file(p, f))
            })
            .fold(0i64, |sum, f| sum.saturating_add(f.length));
        Self {
            bytes,
            retaining,
            noop,
        }
    }

    fn any(&self) -> bool {
        self.noop || self.retaining >= 0 || self.bytes > 0
    }

    /// `MatchingNode.COMPARATOR`.
    fn cmp(&self, other: &Self) -> Ordering {
        self.noop
            .cmp(&other.noop)
            .then(self.retaining.cmp(&other.retaining))
            .then(self.bytes.cmp(&other.bytes))
    }
}

/// `StoreFileMetadata.isSame`.
fn same_file(a: &StoreFileMetadata, b: &StoreFileMetadata) -> bool {
    a.length == b.length && a.checksum == b.checksum && a.hash == b.hash
}

/// `MatchingNodes`: the nodes the deciders do not refuse, in the data's
/// order, and the best of them.
struct Matches<'d> {
    nodes: Vec<(&'d str, Matching)>,
    best: Option<&'d str>,
}

/// `findMatchingNodes`. The best is the first of the highest in the order
/// of a fresh `HashMap<DiscoveryNode, _>` of the matching nodes, as
/// `Stream.max` keeps the first of equals.
fn find_matching<'d>(
    copy: &Copy,
    round: &RoutingAllocation<'_>,
    deciders: &Deciders,
    skip_failed: bool,
    primary: &Primary<'_, '_>,
    stores: &[(&'d str, Store<'d>)],
) -> Result<Matches<'d>, AllocationError> {
    let failed = copy.unassigned_info().map(|i| i.failed_node_ids.as_slice());
    // ALLOC: one entry per node that answered.
    let mut nodes: Vec<(&'d str, Matching)> = Vec::new();
    // The matching nodes' places in `nodes`, in Java's map order.
    let mut order: HashOrder<usize> = HashOrder::new(Table::Hash);
    for (node, store) in stores {
        if skip_failed && failed.is_some_and(|f| f.iter().any(|id| id == node)) {
            continue;
        }
        if store.is_empty() {
            continue;
        }
        let Some(routing) = round.routing_nodes().node(node) else {
            continue;
        };
        if deciders.can_allocate_on(copy, routing, round)?.kind() == Kind::No {
            continue;
        }
        let ephemeral = discovery(round, node).map_or("", |n| n.ephemeral_id.as_str());
        order.insert(string_hash(ephemeral), nodes.len());
        nodes.push((node, Matching::of(primary, node, store)));
    }
    let mut best: Option<(&'d str, Matching)> = None;
    for at in order.ordered() {
        let Some((node, m)) = nodes.get(*at).filter(|(_, m)| m.any()) else {
            continue;
        };
        if best.is_none_or(|(_, b)| m.cmp(&b) == Ordering::Greater) {
            best = Some((node, *m));
        }
    }
    Ok(Matches {
        nodes,
        best: best.map(|(n, _)| n),
    })
}

#[cfg(test)]
#[path = "replica_tests.rs"]
mod tests;
