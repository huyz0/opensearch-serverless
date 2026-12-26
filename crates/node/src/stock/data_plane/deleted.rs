//! Whether a state deleted an index: its uuid is gone from the metadata and
//! the graveyard holds it. Absence alone is not proof: a member that missed
//! states, or a state whose metadata was replaced, can lack an index Java
//! never deleted. Docs: /mnt/project-files/stock-mode/m3-stock-delete-options.md.

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::customs::graveyard::{Graveyard, Tombstone};
use oss_stock_cluster_state::customs::value::Value;

/// Whether `state` deleted the index `uuid`: no index of its metadata has
/// that uuid, and its graveyard has a tombstone for it.
pub(crate) fn deleted(state: &ClusterState, uuid: &str) -> bool {
    let live = state
        .metadata
        .indices
        .iter()
        .any(|(_, index)| index.settings.get("index.uuid") == Some(uuid));
    !live && tombstoned(state, uuid)
}

/// Whether `state`'s graveyard has a tombstone for `uuid`.
fn tombstoned(state: &ClusterState, uuid: &str) -> bool {
    tombstone_millis(state, uuid).is_some()
}

/// When `state`'s graveyard says `uuid` was deleted, epoch milliseconds.
pub(crate) fn tombstone_millis(state: &ClusterState, uuid: &str) -> Option<i64> {
    tombstones(state)
        .iter()
        .find(|t| t.index.uuid == uuid)
        .map(|t| t.delete_date_millis)
}

/// `state`'s tombstones, oldest first: Java keeps the last 500.
pub(crate) fn tombstones(state: &ClusterState) -> &[Tombstone] {
    state
        .metadata
        .customs
        .get(Graveyard::NAME)
        .and_then(|c| c.as_any().downcast_ref::<Graveyard>())
        .map_or(&[], |g| g.tombstones.as_slice())
}

#[cfg(test)]
#[path = "deleted_tests.rs"]
mod tests;
