//! What a snapshot-recovering primary's copy reads: the snapshot the
//! routing table names for it and the repository it is in.

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::customs::repositories::Repositories;
use oss_stock_cluster_state::routing::recovery::{RecoverySource, SnapshotSource};
use oss_stock_wire::shard::ShardId;

use super::super::super::catalog::marker::{Storage, marked};
use super::super::plan::Assigned;

/// What a copy reads and where it lands.
pub(super) struct Order {
    /// The index and shard copied into.
    pub(super) shard: ShardId,
    /// The allocation id of the primary the copy is for.
    pub(super) allocation_id: String,
    /// The repository's type, `fs` or `s3`.
    pub(super) kind: String,
    /// The repository's `location`, `bucket` and `base_path`.
    pub(super) place: [String; 3],
    /// The index's id in the repository.
    pub(super) index_id: String,
    /// The snapshot's uuid.
    pub(super) snapshot_uuid: String,
}

/// The snapshot `assigned` recovers from, when it is an initializing
/// primary the routing table shows recovering from one.
pub(super) fn snapshot_of<'s>(
    state: &'s ClusterState,
    assigned: &Assigned,
) -> Option<&'s SnapshotSource> {
    if !assigned.copy.primary || !assigned.initializing || assigned.relocation_target {
        return None;
    }
    let shard = state
        .routing_table
        .indices
        .get(&assigned.shard.index.name)?
        .shards
        .get(&assigned.shard.id)?;
    shard.shards.iter().find_map(|copy| {
        let ours = copy
            .allocation_id
            .as_ref()
            .is_some_and(|a| a.id == assigned.copy.allocation_id);
        match &copy.recovery_source {
            Some(RecoverySource::Snapshot(source)) if ours => Some(source.as_ref()),
            _ => None,
        }
    })
}

/// What copying `source` into `assigned`'s shard reads, or why it cannot.
pub(super) fn order(
    state: &ClusterState,
    assigned: &Assigned,
    source: &SnapshotSource,
) -> Result<Order, String> {
    // An ebs index keeps its files on node disks, published once holders in
    // other zones keep them; a copy lands files in the bucket.
    let name = &assigned.shard.index.name;
    match state
        .metadata
        .indices
        .get(name)
        .map(|index| marked(&index.settings))
    {
        Some(Ok(Some(Storage::Ebs))) => {
            return Err(format!(
                "a snapshot restores only into a hybrid index, and [{name}] is ebs"
            ));
        }
        Some(Err(why)) => {
            return Err(format!(
                "a snapshot restores only into a hybrid index, and [{name}]'s storage marker is unreadable: {why}"
            ));
        }
        _ => {}
    }
    if source.searchable || source.remote_store_shallow_copy {
        return Err(format!(
            "a hybrid copy restores only a full snapshot, and [{}] of [{}] is searchable or a remote-store shallow copy",
            source.snapshot_name, source.repository
        ));
    }
    if source.index.shard_path_type != 0 {
        return Err(format!(
            "the snapshot [{}] uses a shard layout a Rust node does not read",
            source.snapshot_name
        ));
    }
    let repository = state
        .metadata
        .customs
        .get("repositories")
        .and_then(|c| c.as_any().downcast_ref::<Repositories>())
        .and_then(|r| r.repositories.iter().find(|r| r.name == source.repository))
        .ok_or_else(|| format!("the repository [{}] is not registered", source.repository))?;
    if repository.crypto.is_some() {
        return Err(format!(
            "the repository [{}] is encrypted, which a Rust node does not read",
            source.repository
        ));
    }
    let setting = |key: &str| repository.settings.get(key).unwrap_or_default().to_owned();
    Ok(Order {
        shard: assigned.shard.clone(),
        allocation_id: assigned.copy.allocation_id.clone(),
        kind: repository.kind.clone(),
        place: [setting("location"), setting("bucket"), setting("base_path")],
        index_id: source.index.id.clone(),
        snapshot_uuid: source.snapshot_uuid.clone(),
    })
}
