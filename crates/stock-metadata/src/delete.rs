//! Delete indices from a cluster state (`MetadataDeleteIndexService`).
//!
//! Ported from `deleteIndices(ClusterState, Set<Index>)` in
//! `server/src/main/java/org/opensearch/cluster/metadata/MetadataDeleteIndexService.java`
//! at 3.10.0, with `SnapshotsService.snapshottingIndices` and
//! `RestoreService.updateRestoreStateWithDeletedIndices`. Each index must
//! still be there with the same uuid; a data stream's write index is
//! refused and its other backing indices leave the stream; an index a
//! full (not partial) snapshot in progress covers refuses the whole
//! delete. The routing, index blocks and metadata of each go, a tombstone
//! for each is added to the graveyard, oldest purged past the cap, and a
//! restore of a deleted index's shards fails them. The versions are left
//! to the leader (`patchVersions`), and so is the reroute Java runs last.
//! Indices are taken in the order Java's `HashSet` holds them, which
//! decides the tombstones' order and which refusal comes first.

use std::sync::Arc;

use oss_stock_cluster_state::customs::common::{Index, ShardId};
use oss_stock_cluster_state::customs::data_streams::DataStreams;
use oss_stock_cluster_state::customs::graveyard::{Graveyard, Tombstone};
use oss_stock_cluster_state::customs::in_progress::{Restores, ShardRestore};
use oss_stock_cluster_state::customs::snapshots::Snapshots;
use oss_stock_cluster_state::customs::value::Value;
use oss_stock_cluster_state::metadata::index::IndexMetadata;
use oss_stock_cluster_state::{ClusterState, Custom, Map};

use crate::error::{Cause, Failure, Kind};
use crate::java_hash::set_order;

/// `cluster.indices.tombstones.size`'s default.
pub const MAX_TOMBSTONES: usize = 500;

/// `IndexMetadata.INDEX_UUID_NA_VALUE`, the uuid of an index without one.
const NO_UUID: &str = "_na_";
/// `RestoreInProgress.State`: started, success, failure.
const RESTORE_STARTED: u8 = 1;
const RESTORE_SUCCESS: u8 = 2;
const RESTORE_FAILURE: u8 = 3;
/// `new HashSet<>()`'s capacity.
const DEFAULT_CAPACITY: usize = 16;

/// `state` without `indices`, as `deleteIndices` leaves it before its
/// reroute: the graveyard's new tombstones are dated `now_ms` and at most
/// `max_tombstones` are kept (`cluster.indices.tombstones.size`).
///
/// `indices` are in the order `TransportDeleteIndexAction` resolved them
/// (`concreteIndices`), repeats included: Java's set of them, and so the
/// tombstones' order, depends on it. This is the delete index action's
/// task; the alias action's `remove_index` and the data stream delete
/// build their sets otherwise. The caller answers a request that resolved
/// to no index without a task, as Java does.
///
/// # Errors
///
/// Java's refusals: an index gone or with another uuid
/// ([`Kind::IndexNotFound`]), a data stream's write index
/// ([`Kind::IllegalArgument`]), an index a snapshot in progress covers
/// ([`Kind::SnapshotInProgress`]).
pub fn delete_indices(
    state: &ClusterState,
    indices: &[Index],
    now_ms: i64,
    max_tombstones: usize,
) -> Result<ClusterState, Failure> {
    // `Sets.newHashSet(request.indices())`: `new HashSet<>(n)`.
    let ordered = set_order(indices, indices.len());
    let streams = typed::<DataStreams>(&state.metadata.customs);
    // ALLOC: one entry per deleted backing index.
    let mut backing: Vec<&Index> = Vec::new();
    for index in &ordered {
        let metadata = index_safe(state, index)?;
        if let Some(stream) = streams.and_then(|s| parent(s, &metadata.name)) {
            if stream
                .indices
                .last()
                .is_some_and(|w| w.name == metadata.name)
            {
                return Err(Failure::new(
                    Kind::IllegalArgument,
                    // ALLOC: one message per refused delete.
                    format!(
                        "index [{}] is the write index for data stream [{}] and cannot be deleted",
                        index.name, stream.name
                    ),
                ));
            }
            backing.push(index);
        }
    }
    snapshotting(state, &ordered)?;
    // ALLOC: one shared copy of the state; indices stay shared.
    let mut next = state.clone();
    for index in &ordered {
        next.routing_table.indices.remove(&index.name);
        next.blocks.indices.remove(&index.name);
        next.metadata.indices.remove(&index.name);
    }
    if let Some(streams) = streams.filter(|_| !backing.is_empty()) {
        remove_backing(&mut next.metadata.customs, streams, &backing);
    }
    bury(&mut next.metadata.customs, &ordered, now_ms, max_tombstones);
    fail_restores(&mut next.customs, &ordered);
    Ok(next)
}

/// `Metadata.getIndexSafe`: the index by name, if its uuid matches.
fn index_safe<'s>(
    state: &'s ClusterState,
    index: &Index,
) -> Result<&'s Arc<IndexMetadata>, Failure> {
    let Some(metadata) = state.metadata.indices.get(&index.name) else {
        return Err(Failure::index_not_found(index, None));
    };
    let uuid = metadata.settings.get("index.uuid").unwrap_or(NO_UUID);
    if uuid == index.uuid {
        return Ok(metadata);
    }
    Err(Failure::index_not_found(
        index,
        Some(Cause {
            class: "IllegalStateException",
            // ALLOC: one message per refused delete.
            message: format!(
                "index uuid doesn't match expected: [{}] but got: [{uuid}]",
                index.uuid
            ),
        }),
    ))
}

/// The data stream `name` backs, if any (`getParentDataStream`).
fn parent<'s>(
    streams: &'s DataStreams,
    name: &str,
) -> Option<&'s oss_stock_cluster_state::customs::data_streams::DataStream> {
    streams
        .data_streams
        .iter()
        .map(|(_, stream)| stream)
        .find(|stream| stream.indices.iter().any(|i| i.name == name))
}

/// `SnapshotsService.snapshottingIndices`: refuses when a snapshot in
/// progress that is not partial covers one of `indices`.
fn snapshotting(state: &ClusterState, indices: &[Index]) -> Result<(), Failure> {
    let Some(snapshots) = typed::<Snapshots>(&state.customs) else {
        return Ok(());
    };
    // ALLOC: the covered indices, at most those deleted.
    let mut covered: Vec<Index> = Vec::new();
    for entry in snapshots.entries.iter().filter(|e| !e.partial) {
        for id in &entry.indices {
            let Some(metadata) = state.metadata.indices.get(&id.name) else {
                continue;
            };
            let index = Index {
                // ALLOC: the name and uuid of one covered index.
                name: metadata.name.clone(),
                uuid: metadata
                    .settings
                    .get("index.uuid")
                    .unwrap_or(NO_UUID)
                    .to_owned(),
            };
            if indices.contains(&index) {
                covered.push(index);
            }
        }
    }
    if covered.is_empty() {
        return Ok(());
    }
    // `new HashSet<>()` printed by `AbstractCollection.toString`.
    // ALLOC: one name per covered index.
    let names: Vec<String> = set_order(&covered, DEFAULT_CAPACITY)
        .iter()
        .map(shown)
        .collect();
    Err(Failure::new(
        Kind::SnapshotInProgress,
        // ALLOC: one message per refused delete.
        format!(
            "Cannot delete indices that are being snapshotted: [{}]. Try again after snapshot finishes or cancel the currently running snapshot.",
            names.join(", ")
        ),
    ))
}

/// `Index.toString`: the uuid left out when unknown.
fn shown(index: &Index) -> String {
    if index.uuid == NO_UUID {
        // ALLOC: one name for a refusal's message.
        return format!("[{}]", index.name);
    }
    // ALLOC: one name for a refusal's message.
    format!("[{}/{}]", index.name, index.uuid)
}

/// Takes each deleted backing index out of its data stream
/// (`DataStream.removeBackingIndex`).
fn remove_backing(
    customs: &mut Map<String, Box<dyn Custom>>,
    streams: &DataStreams,
    backing: &[&Index],
) {
    // ALLOC: one copy of the data streams per delete of a backing index.
    let mut streams = streams.clone();
    for (_, stream) in streams.data_streams.iter_mut() {
        stream.indices.retain(|i| !backing.contains(&i));
    }
    customs.insert(DataStreams::NAME.to_owned(), Box::new(streams));
}

/// Adds a tombstone for each index, dated `now_ms`, and keeps the newest
/// `max` (`IndexGraveyard.Builder.addTombstones` then `build`).
fn bury(customs: &mut Map<String, Box<dyn Custom>>, indices: &[Index], now_ms: i64, max: usize) {
    // ALLOC: one copy of the graveyard, which `max` bounds.
    let mut graveyard = typed::<Graveyard>(customs).cloned().unwrap_or_default();
    // ALLOC: one tombstone per deleted index.
    graveyard
        .tombstones
        .extend(indices.iter().map(|index| Tombstone {
            index: index.clone(),
            delete_date_millis: now_ms,
        }));
    let purged = graveyard.tombstones.len().saturating_sub(max);
    graveyard.tombstones.drain(..purged);
    customs.insert(Graveyard::NAME.to_owned(), Box::new(graveyard));
}

/// Fails the restoring shards of deleted indices and moves each restore
/// touched to its overall state.
fn fail_restores(customs: &mut Map<String, Box<dyn Custom>>, indices: &[Index]) {
    let Some(restores) = typed::<Restores>(customs) else {
        return;
    };
    let deleted = |shard: &ShardId| indices.contains(&shard.index);
    if !restores
        .entries
        .iter()
        .any(|(_, e)| e.shards.iter().any(|(s, _)| deleted(s)))
    {
        return;
    }
    // ALLOC: one copy of the restores in progress, when one is touched.
    let mut next = restores.clone();
    for (_, entry) in next.entries.iter_mut() {
        let mut touched = false;
        for (shard, status) in entry.shards.iter_mut() {
            if deleted(shard) {
                *status = ShardRestore {
                    node_id: None,
                    state: RESTORE_FAILURE,
                    // ALLOC: one reason per failed shard.
                    reason: Some("index was deleted".to_owned()),
                };
                touched = true;
            }
        }
        if touched {
            entry.state = overall(entry.shards.iter().map(|(_, s)| s.state));
        }
    }
    customs.insert(Restores::NAME.to_owned(), Box::new(next));
}

/// `RestoreService.overallState(STARTED, shards)`.
fn overall(states: impl Iterator<Item = u8>) -> u8 {
    let mut failed = false;
    for state in states {
        if state < RESTORE_SUCCESS {
            return RESTORE_STARTED;
        }
        failed |= state == RESTORE_FAILURE;
    }
    if failed {
        RESTORE_FAILURE
    } else {
        RESTORE_SUCCESS
    }
}

/// The custom of type `T`, when the map holds one.
fn typed<T: Value>(customs: &Map<String, Box<dyn Custom>>) -> Option<&T> {
    customs
        .get(T::NAME)
        .and_then(|c| c.as_any().downcast_ref::<T>())
}

#[cfg(test)]
#[path = "delete_tests.rs"]
mod tests;
