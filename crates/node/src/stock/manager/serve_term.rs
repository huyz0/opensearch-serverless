//! `internal:monitor/term` (`TransportGetTermVersionAction`), served by a
//! leading member: the term and version of the newest state it committed
//! or applied.
//!
//! Java nodes apply a state as soon as its commit reaches them, while the
//! leader applies it only once the whole publication ends; answering from
//! the commit, as Java does with its pre-commit flag on, keeps a Java
//! node that already applied the state answering reads itself.
//!
//! A Java node checks them with the manager before it answers a
//! cluster-manager read from its own state (`_cluster/state`, `_cat/*`,
//! get index, get mappings); when they match its own state it answers
//! locally, so the manager need not serve the read itself. A failed check
//! fails the read, so a member that does not lead answers
//! `NodeClosedException`, after which the sender asks the manager it
//! learns next, as it does of a closing Java manager.

use std::sync::{Arc, Mutex, PoisonError};

use oss_stock_cluster_state::ClusterState;
use oss_transport::error::WireError;
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::server::{Handler, Request};
use oss_transport::stream::Output;

use super::{Answering, Out, Unserved};

/// `GetTermVersionAction.NAME`.
pub(crate) const TERM: &str = "internal:monitor/term";
/// `NodeClosedException`'s registry id.
const NODE_CLOSED: i32 = 9;

/// `ClusterStateTermVersion`: what the term check answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TermVersion {
    pub(crate) cluster_name: String,
    pub(crate) cluster_uuid: String,
    pub(crate) term: i64,
    pub(crate) version: i64,
}

impl TermVersion {
    /// `state`'s term and version.
    pub(crate) fn of(state: &ClusterState) -> Self {
        Self {
            // ALLOC: the cluster name and UUID, once per committed state.
            cluster_name: state.cluster_name.clone(),
            cluster_uuid: state.metadata.cluster_uuid.clone(),
            term: state.metadata.coordination.term,
            version: state.version,
        }
    }

    /// `GetTermVersionResponse.writeTo`, with `isStatePresentInRemote`
    /// false: every peer this node accepts is at 2.18.0 or later, and a
    /// member refuses remote publication.
    pub(crate) fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        out.string(&self.cluster_name)?;
        out.string(&self.cluster_uuid)?;
        out.long(self.term)?;
        out.long(self.version)?;
        // `writeOptionalBoolean(false)`.
        out.bool(false)
    }
}

/// The newest term and version the leader committed or applied.
#[derive(Debug, Default)]
pub(crate) struct Newest(Mutex<Option<Arc<TermVersion>>>);

impl Newest {
    /// Keeps `seen` when its term and version are past the one held.
    pub(crate) fn offer(&self, seen: &Arc<TermVersion>) {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if Self::past(held.as_deref(), seen.term, seen.version) {
            *held = Some(Arc::clone(seen));
        }
    }

    /// Keeps `state`'s term and version when past the one held.
    pub(crate) fn offer_state(&self, state: &ClusterState) {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (term, version) = (state.metadata.coordination.term, state.version);
        if Self::past(held.as_deref(), term, version) {
            // ALLOC: one term and version per state applied past the commit.
            *held = Some(Arc::new(TermVersion::of(state)));
        }
    }

    /// The newest held, if any.
    pub(crate) fn get(&self) -> Option<Arc<TermVersion>> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn past(held: Option<&TermVersion>, term: i64, version: i64) -> bool {
        held.is_none_or(|h| (term, version) > (h.term, h.version))
    }
}

/// What the driver notes of the Stand's `out` for the term check: a
/// state a publish quorum accepted, or one this node applied. The driver
/// rings [`Answering::wake`] itself once an applied state is in the slot
/// the health waits read.
pub(crate) fn note(answering: &Answering, out: &Out) {
    match out {
        Out::Committed(committed) => answering.newest.offer(committed),
        Out::Apply(state) => answering.newest.offer_state(state),
        Out::Send { .. } | Out::Reply { .. } | Out::Fail { .. } => {}
    }
}

/// Answers the term check from the newest committed state while this node
/// leads.
pub(crate) struct TermCheck {
    pub(crate) mode: Arc<Answering>,
}

impl Handler for TermCheck {
    fn handle(&self, _: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let newest = match self.mode.get() {
            Unserved::Leading => self.mode.newest.get(),
            Unserved::HandingOn | Unserved::NotFound => None,
        };
        let Some(newest) = newest else {
            return Err(not_leading());
        };
        newest.write(out).map_err(|_| {
            RemoteException::status(
                "the term answer is larger than a transport frame",
                "INTERNAL_SERVER_ERROR",
            )
        })
    }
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
