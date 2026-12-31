//! `internal:monitor/term` (`TransportGetTermVersionAction`), served by a
//! leading member: the term and version of the state this node applied.
//!
//! A Java node checks them with the manager before it answers a
//! cluster-manager read from its own state (`_cluster/state`, `_cat/*`,
//! get index, get mappings); when they match its own state it answers
//! locally, so the manager need not serve the read itself. A failed check
//! fails the read, so a member that does not lead answers
//! `NodeClosedException`, after which the sender asks the manager it
//! learns next, as it does of a closing Java manager.

use std::sync::Arc;

use oss_stock_cluster_state::ClusterState;
use oss_transport::error::WireError;
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::server::{Handler, Request};
use oss_transport::stream::Output;

use super::super::committed::Committed;
use super::{Answering, Unserved};

/// `GetTermVersionAction.NAME`.
pub(crate) const TERM: &str = "internal:monitor/term";
/// `NodeClosedException`'s registry id.
const NODE_CLOSED: i32 = 9;

/// Answers the term check from the applied state while this node leads.
pub(crate) struct TermCheck {
    pub(crate) mode: Arc<Answering>,
    pub(crate) committed: Arc<Committed>,
}

impl Handler for TermCheck {
    fn handle(&self, _: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let state = match self.mode.get() {
            Unserved::Leading => self.committed.get(),
            Unserved::HandingOn | Unserved::NotFound => None,
        };
        let Some(state) = state else {
            return Err(not_leading());
        };
        write(&state, out).map_err(|_| {
            RemoteException::status(
                "the term answer is larger than a transport frame",
                "INTERNAL_SERVER_ERROR",
            )
        })
    }
}

/// `GetTermVersionResponse.writeTo` of `state`'s `ClusterStateTermVersion`,
/// with `isStatePresentInRemote` false: every peer this node accepts is
/// at 2.18.0 or later, and a member refuses remote publication.
pub(crate) fn write(state: &ClusterState, out: &mut Output<'_>) -> Result<(), WireError> {
    out.string(&state.cluster_name)?;
    out.string(&state.metadata.cluster_uuid)?;
    out.long(state.metadata.coordination.term)?;
    out.long(state.version)?;
    // `writeOptionalBoolean(false)`.
    out.bool(false)
}

fn not_leading() -> RemoteException {
    RemoteException {
        kind: Some(ExceptionKind::OpenSearch(NODE_CLOSED)),
        // ALLOC: one message per refused check.
        message: Some("node closed: this node does not lead the cluster".to_owned()),
        complete: true,
        ..RemoteException::default()
    }
}

#[cfg(test)]
#[path = "serve_term_tests.rs"]
mod tests;
