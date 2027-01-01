//! `cluster:monitor/state` (`TransportClusterStateAction`), served by a
//! leading member from the state it applied, as a Java manager answers a
//! node that forwarded `GET _cluster/state`. A Java node answers that
//! request itself while the term check says its own state is current, so
//! it reaches this node only when the Java node is behind.
//!
//! The parts asked for are kept (`oss_stock_cluster_state::view`), and
//! named indices resolve as the Java's `IndexNameExpressionResolver` does,
//! only when the routing table or the metadata is asked for, as Java
//! resolves them only then. No block is checked, as Java checks none for
//! this action. A wait for a metadata version the applied state already
//! has is answered, and one with no time left answers that it ran out, as
//! Java's observer does at once; a wait for a later version with time left
//! is refused by name, as this node does not hold a request open for the
//! next state yet. A `local` request, which a node sends to one it names
//! (a remote cluster's sniff does), is answered only while this node
//! leads, where Java answers it from any node's applied state. Resolution
//! failures are Java's exceptions without their `opensearch.index`
//! metadata, as for `indices:monitor/settings/get`.
//!
//! Ported from `server/src/main/java/org/opensearch/action/admin/cluster/state/TransportClusterStateAction.java`
//! at 3.10.0 (`clusterManagerOperation`).

use std::sync::Arc;

use oss_stock_cluster_state::view::{Parts, view};
use oss_stock_cluster_state::{ClusterState, CustomRegistry, StateError, WireCtx, resolve};
use oss_stock_wire::cluster_state::{ACTION, ClusterStateRequest, write_response};
use oss_stock_wire::common::TimeValue;
use oss_transport::WireError;
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};
use oss_transport::version::WireVersion;

use super::super::committed::Committed;
use super::serve_health::{illegal, not_leading};
use super::serve_settings::{named, options, resolve_error};
use super::{Answering, Unserved};

/// Answers forwarded cluster state requests while this node leads.
pub(crate) struct StateRead {
    pub(crate) mode: Arc<Answering>,
    pub(crate) committed: Arc<Committed>,
    pub(crate) customs: CustomRegistry,
}

impl Handler for StateRead {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let wire = ClusterStateRequest::read(&mut Input::new(request.message))
            // ALLOC: one message per refused request.
            .map_err(|e| illegal(format!("an unreadable cluster state request: {e}")))?;
        let state = match (self.mode.get(), self.committed.get()) {
            (Unserved::Leading, Some(state)) => state,
            _ => return Err(not_leading()),
        };
        answer(&state, &wire, &self.customs, out)
    }
}

/// Writes the answer to `request` over `state`.
///
/// # Errors
///
/// A wait for a later metadata version, the first resolution error, or an
/// answer larger than the transport frame.
pub(super) fn answer(
    state: &ClusterState,
    request: &ClusterStateRequest,
    customs: &CustomRegistry,
    out: &mut Output<'_>,
) -> Result<(), RemoteException> {
    if let Some(version) = request.wait_for_metadata_version
        && state.metadata.version < version
    {
        if no_time_left(request.wait_for_timeout) {
            // `ClusterStateResponse(name, null, true)`.
            return write_response(out, &state.cluster_name, None, true).map_err(|_| too_large());
        }
        // ALLOC: one message per refused request.
        return Err(named(format!(
            "the Rust cluster manager does not serve [{ACTION}] waiting for metadata version [{version}] yet, past its [{}]; give a Java node the cluster_manager role",
            state.metadata.version
        )));
    }
    let parts = Parts {
        nodes: request.nodes,
        routing_table: request.routing_table,
        metadata: request.metadata,
        blocks: request.blocks,
        customs: request.customs,
    };
    let names = if parts.resolves_indices() && !request.indices.is_empty() {
        Some(
            resolve::concrete_index_names(state, &options(request.options), &request.indices)
                .map_err(|e| resolve_error(&e))?,
        )
    } else {
        None
    };
    let answered = view(state, parts, names.as_deref());
    let ctx = WireCtx::new(WireVersion::SHELL, customs).map_err(|e| {
        // ALLOC: one message per failed request.
        RemoteException::status(&format!("the state's wire: {e}"), "INTERNAL_SERVER_ERROR")
    })?;
    let mut failed = None;
    let mut write = |out: &mut Output<'_>| {
        answered.write(out, &ctx).map_err(|e| {
            let past = matches!(e, StateError::Wire(WireError::TooLarge { .. }));
            if !past {
                failed = Some(e);
            }
            oss_stock_wire::Error::malformed("a cluster state", "not written")
        })
    };
    let written = write_response(out, &state.cluster_name, Some(&mut write), false);
    match (written, failed) {
        (Ok(()), _) => Ok(()),
        // ALLOC: one message per failed request.
        (Err(_), Some(e)) => Err(RemoteException::status(
            &format!("the cluster state answer: {e}"),
            "INTERNAL_SERVER_ERROR",
        )),
        (Err(_), None) => Err(too_large()),
    }
}

fn too_large() -> RemoteException {
    RemoteException::status(
        "the cluster state answer is larger than a transport frame",
        "INTERNAL_SERVER_ERROR",
    )
}

/// Whether `timeout` is no more than zero milliseconds, which Java's
/// observer times out at once (`TimeValue.millis() <= 0`).
fn no_time_left(timeout: TimeValue) -> bool {
    const NANOS_PER_MILLI: i64 = 1_000_000;
    const MICROS_PER_MILLI: i64 = 1_000;
    match timeout.unit {
        0 => timeout.duration < NANOS_PER_MILLI,
        1 => timeout.duration < MICROS_PER_MILLI,
        _ => timeout.duration <= 0,
    }
}

#[cfg(test)]
#[path = "serve_state_tests.rs"]
mod tests;
