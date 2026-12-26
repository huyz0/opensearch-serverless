//! Whether a state deleted an index: its uuid is gone from the metadata and
//! the graveyard holds it. Absence alone is not proof: a member that missed
//! states, or a state whose metadata was replaced, can lack an index Java
//! never deleted. Docs: /mnt/project-files/stock-mode/m3-stock-delete-options.md.

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::customs::graveyard::Graveyard;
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
    state
        .metadata
        .customs
        .get(Graveyard::NAME)
        .and_then(|c| c.as_any().downcast_ref::<Graveyard>())
        .is_some_and(|g| g.tombstones.iter().any(|t| t.index.uuid == uuid))
}

#[cfg(test)]
#[path = "deleted_tests.rs"]
mod tests;
