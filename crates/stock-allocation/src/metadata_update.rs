//! The index metadata a round's routing changes imply: in-sync allocation
//! ids and primary terms.
//!
//! Ported from `IndexMetadataUpdater.java` at 3.10.0 (`applyChanges`,
//! `updateInSyncAllocations`, `updatePrimaryTerm`,
//! `removeStaleIdsWithoutRoutings`) with `Metadata.Builder.put`, which
//! raises an updated index's version by one.

use std::collections::{HashMap, HashSet};

use oss_stock_cluster_state::map::Set;
use oss_stock_cluster_state::metadata::Metadata;
use oss_stock_cluster_state::metadata::index::IndexMetadata;
use oss_stock_cluster_state::routing::RoutingTable;
use oss_stock_cluster_state::routing::recovery::RecoverySource;
use oss_stock_cluster_state::routing::shard::{ShardRouting, state};

use crate::changes::{Changes, FORCED_ALLOCATION_ID, Updates};
use crate::copy::ShardId;
use crate::error::AllocationError;
use crate::java_hash::JavaHashSet;

/// `index.number_of_replicas`.
pub const NUMBER_OF_REPLICAS: &str = "index.number_of_replicas";

/// A stale copy to drop from the in-sync set: one with no routing entry
/// (`StaleShard`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleShard {
    /// The shard.
    pub shard: ShardId,
    /// The stale copy's allocation id.
    pub allocation_id: String,
}

/// `getIndexSafe`: the index's metadata, when its name and uuid match.
///
/// # Errors
///
/// [`AllocationError::IndexNotFound`] otherwise.
pub fn index_safe<'a>(
    metadata: &'a Metadata,
    shard: &ShardId,
) -> Result<&'a IndexMetadata, AllocationError> {
    metadata
        .indices
        .get(&shard.index.name)
        .map(|m| &**m)
        .filter(|m| m.settings.get("index.uuid") == Some(shard.index.uuid.as_str()))
        .ok_or_else(|| AllocationError::IndexNotFound {
            index: shard.index.name.clone(),
        })
}

fn replicas(index: &IndexMetadata) -> Result<usize, AllocationError> {
    index
        .settings
        .get(NUMBER_OF_REPLICAS)
        .and_then(|v| v.parse::<usize>().ok())
        .ok_or_else(|| {
            AllocationError::inconsistent(format!(
                "index [{}] has no number of replicas",
                index.name
            ))
        })
}

/// `removeStaleIdsWithoutRoutings`: drops the ids of `stale` from their
/// shards' in-sync sets, never emptying a set. `None` when nothing
/// changed.
///
/// # Errors
///
/// [`AllocationError::IndexNotFound`] for a stale copy of an unknown index.
pub fn remove_stale_ids(
    metadata: &Metadata,
    stale: &[StaleShard],
) -> Result<Option<Metadata>, AllocationError> {
    let mut by_shard: Vec<(ShardId, HashSet<&str>)> = Vec::new();
    for entry in stale {
        index_safe(metadata, &entry.shard)?;
        match by_shard.iter_mut().find(|(s, _)| *s == entry.shard) {
            Some((_, ids)) => {
                ids.insert(&entry.allocation_id);
            }
            None => by_shard.push((
                entry.shard.clone(),
                HashSet::from([entry.allocation_id.as_str()]),
            )),
        }
    }
    let mut updated: HashMap<String, IndexMetadata> = HashMap::new();
    for (shard, ids) in by_shard {
        let index = match updated.get(&shard.index.name) {
            Some(index) => index,
            None => index_safe(metadata, &shard)?,
        };
        let old = in_sync(index, shard.id);
        let remaining: Vec<String> = old
            .iter()
            .filter(|id| !ids.contains(id.as_str()))
            .cloned()
            .collect();
        if remaining.is_empty() {
            continue;
        }
        let mut index = index.clone();
        index
            .in_sync_allocation_ids
            .insert(shard.id, Set::from_vec(remaining));
        updated.insert(shard.index.name.clone(), index);
    }
    Ok(put_all(metadata, updated))
}

/// The in-sync allocation ids of `shard`.
pub(crate) fn in_sync(index: &IndexMetadata, shard: i32) -> Vec<String> {
    index
        .in_sync_allocation_ids
        .get(&shard)
        .map(|s| s.as_slice().to_vec())
        .unwrap_or_default()
}

/// `Metadata.Builder.put(IndexMetadata.Builder)` for each updated index:
/// its version goes up by one.
pub(crate) fn put_all(
    metadata: &Metadata,
    updated: HashMap<String, IndexMetadata>,
) -> Option<Metadata> {
    if updated.is_empty() {
        return None;
    }
    let mut next = metadata.clone();
    for (name, mut index) in updated {
        index.version = index.version.saturating_add(1);
        next.indices.insert(name, std::sync::Arc::new(index));
    }
    // `Metadata.Builder(metadata)` copies the indices into a new map,
    // sized for them, which may iterate in another order.
    let order = JavaHashSet::copied(metadata.indices.iter().map(|(n, _)| n.as_str()));
    let mut indices = oss_stock_cluster_state::map::Map::new();
    for name in order.ordered() {
        if let Some(index) = next.indices.get(name) {
            indices.insert(name.to_owned(), index.clone());
        }
    }
    next.indices = indices;
    Some(next)
}

/// `applyChanges`: each changed shard's in-sync set and primary term
/// against the routing table after the round. `None` when no index
/// changed.
///
/// # Errors
///
/// [`AllocationError::IndexNotFound`] for a change to an unknown index;
/// [`AllocationError::Inconsistent`] for an index without its replica
/// count or a shard the table lacks.
pub fn apply_changes(
    metadata: &Metadata,
    table: &RoutingTable,
    changes: &Changes,
) -> Result<Option<Metadata>, AllocationError> {
    let mut updated: HashMap<String, IndexMetadata> = HashMap::new();
    for (shard, updates) in changes.updates() {
        let old = index_safe(metadata, shard)?;
        let mut index = updated.remove(&shard.index.name);
        let copies = table_copies(table, shard)?;
        if let Some(ids) = in_sync_after(old, shard, updates, copies)? {
            let target = index.get_or_insert_with(|| old.clone());
            target
                .in_sync_allocation_ids
                .insert(shard.id, Set::from_vec(ids));
        }
        if updates.increase_term {
            let term = old.primary_terms.get(&shard.id).copied().unwrap_or(0);
            let target = index.get_or_insert_with(|| old.clone());
            target
                .primary_terms
                .insert(shard.id, term.saturating_add(1));
        }
        if let Some(index) = index {
            updated.insert(shard.index.name.clone(), index);
        }
    }
    Ok(put_all(metadata, updated))
}

fn table_copies<'a>(
    table: &'a RoutingTable,
    shard: &ShardId,
) -> Result<&'a [ShardRouting], AllocationError> {
    table
        .indices
        .get(&shard.index.name)
        .and_then(|t| t.shards.get(&shard.id))
        .map(|s| s.shards.as_slice())
        .ok_or_else(|| AllocationError::inconsistent(format!("no routing for {shard}")))
}

/// `updateInSyncAllocations`: the shard's in-sync set after the round, or
/// `None` to leave it.
fn in_sync_after(
    index: &IndexMetadata,
    shard: &ShardId,
    updates: &Updates,
    copies: &[ShardRouting],
) -> Result<Option<Vec<String>>, AllocationError> {
    let old = in_sync(index, shard.id);
    if let Some(primary) = &updates.initialized_primary {
        let id = primary.allocation_id().unwrap_or_default();
        if !old.is_empty() && !old.iter().any(|o| o == id) {
            // A forced empty or stale primary.
            return Ok(Some(match &primary.routing.recovery_source {
                Some(RecoverySource::EmptyStore) => Vec::new(),
                Some(RecoverySource::ExistingStore {
                    bootstrap_new_history_uuid: true,
                }) => vec![FORCED_ALLOCATION_ID.to_owned()],
                _ => vec![id.to_owned()],
            }));
        }
    }
    let mut ids = JavaHashSet::from_ordered(old.iter().map(String::as_str));
    for added in updates.added.ordered() {
        ids.insert(added);
    }
    for removed in updates.removed.ordered() {
        ids.remove(removed);
    }
    let max = replicas(index)?.saturating_add(1);
    if ids.len() > old.len() && ids.len() > max {
        // Trim to the copies with a routing entry first, then Java's order.
        let routed: HashSet<&str> = copies
            .iter()
            .filter(|c| c.current_node_id.is_some() && !c.search_only)
            .filter_map(|c| c.allocation_id.as_ref().map(|a| a.id.as_str()))
            .collect();
        let mut ordered = ids.ordered();
        ordered.sort_by_key(|id| !routed.contains(id));
        // `Collectors.toSet()`: a default set the kept ids are added to.
        let mut kept = JavaHashSet::new();
        for id in ordered.into_iter().take(max) {
            kept.insert(id);
        }
        ids = kept;
    }
    let active = copies
        .iter()
        .any(|c| c.state == state::STARTED || c.state == state::RELOCATING);
    if !active && let Some(failed) = &updates.first_failed_primary {
        // Keep the failed primary's id while no copy is active.
        ids.insert(failed.allocation_id().unwrap_or_default());
    }
    if ids.is_empty() {
        return Ok(None);
    }
    // `putInSyncAllocationIds` keeps `new HashSet<>(ids)`, sized afresh.
    let stored = JavaHashSet::from_ordered(ids.ordered().into_iter());
    Ok(Some(
        stored.ordered().into_iter().map(str::to_owned).collect(),
    ))
}

#[cfg(test)]
#[path = "metadata_update_tests.rs"]
mod tests;
