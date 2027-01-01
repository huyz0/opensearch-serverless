//! `indices:admin/delete` (`TransportDeleteIndexAction`), made ready for the
//! leader from the state it applied, as a Java manager does for a node that
//! forwarded `DELETE <index>`: a request naming no index refused, a
//! wildcard refused under
//! `action.destructive_requires_name`, the names resolved with no data
//! streams, then the metadata-write blocks checked but those that allow
//! releasing resources (`index.blocks.read_only_allow_delete`). Names that
//! stand for nothing are acknowledged at once. A block is answered as
//! [`super::serve_settings`] answers one.
//!
//! Ported from `server/src/main/java/org/opensearch/action/admin/indices/delete/TransportDeleteIndexAction.java`
//! at 3.10.0, with `DestructiveOperations.failDestructive` and
//! `ClusterBlocks.indicesAllowReleaseResources`.

use oss_stock_cluster_state::customs::common::Index;
use oss_stock_cluster_state::{ClusterState, resolve};
use oss_stock_leader::{AdminOp, AdminTimeouts};
use oss_stock_wire::index_delete::DeleteIndexRequest;
use oss_transport::exception::{ExceptionIndex, RemoteException};
use oss_transport::stream::Input;

use super::serve_health::illegal;
use super::serve_settings::{blocked, options, resolve_error};

/// `DestructiveOperations.REQUIRES_NAME_SETTING`, `false` unless set.
const REQUIRES_NAME: &str = "action.destructive_requires_name";
/// `ClusterBlockLevel.METADATA_WRITE`'s ordinal.
const METADATA_WRITE: i32 = 3;

/// The leader's task for the request in `body` over `state`, dated
/// `wall_ms`; `None` when it names no index, which is acknowledged at once.
///
/// # Errors
///
/// An unreadable request, a wildcard where a name is required, the first
/// resolution error, or a metadata-write block.
pub(super) fn prepare(
    state: &ClusterState,
    body: &[u8],
    wall_ms: i64,
) -> Result<Option<(AdminOp, AdminTimeouts)>, RemoteException> {
    let request = DeleteIndexRequest::read(&mut Input::new(body))
        // ALLOC: one message per refused request.
        .map_err(|e| illegal(format!("an unreadable delete index request: {e}")))?;
    if request.indices.is_empty() {
        // `DeleteIndexRequest.validate()`, which Java runs on the manager too.
        return Err(illegal(
            // ALLOC: one message per refused request.
            "Validation Failed: 1: index / indices is missing;".to_owned(),
        ));
    }
    if requires_name(state) && !each_named(&request.indices) {
        return Err(illegal(
            // ALLOC: one message per refused request.
            "Wildcard expressions or all indices are not allowed".to_owned(),
        ));
    }
    let names =
        resolve::concrete_index_names(state, &options(request.options, false), &request.indices)
            .map_err(|e| resolve_error(state, &e))?;
    blocked(state, &names, |b| {
        b.levels.contains(&METADATA_WRITE) && !b.allow_release_resources
    })?;
    // ALLOC: one name and uuid per resolved index, which the state bounds.
    let indices: Vec<Index> = names
        .into_iter()
        .filter_map(|name| {
            let index = state.metadata.indices.get(&name)?;
            let uuid = index.settings.get("index.uuid");
            // ALLOC: as above.
            let uuid = uuid.unwrap_or(ExceptionIndex::NO_UUID).to_owned();
            Some(Index { name, uuid })
        })
        .collect();
    if indices.is_empty() {
        return Ok(None);
    }
    let timeouts = AdminTimeouts {
        // A negative time-out sets no timer
        // (`PrioritizedOpenSearchThreadPoolExecutor.execute`).
        queue_ms: (request.cluster_manager_timeout.duration >= 0)
            .then(|| millis(request.cluster_manager_timeout.to_millis())),
        ack_ms: millis(request.timeout.to_millis()),
    };
    Ok(Some((AdminOp::delete(indices, wall_ms), timeouts)))
}

/// A negative time-out is none left.
fn millis(ms: i64) -> u64 {
    u64::try_from(ms).unwrap_or(0)
}

/// Whether the cluster settings ask destructive requests to name their
/// indices.
fn requires_name(state: &ClusterState) -> bool {
    let meta = &state.metadata;
    meta.transient_settings
        .get(REQUIRES_NAME)
        .or_else(|| meta.persistent_settings.get(REQUIRES_NAME))
        == Some("true")
}

/// Whether `expressions` name each index: some, with no wildcard and not
/// `_all`.
fn each_named(expressions: &[String]) -> bool {
    !expressions.is_empty() && !expressions.iter().any(|e| e == "_all" || e.contains('*'))
}

#[cfg(test)]
#[path = "serve_delete_tests.rs"]
mod tests;
