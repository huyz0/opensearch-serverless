//! The transport side of the peers' top queries
//! (`docs/specs/query-insights-cluster`): the handler a node answers with and
//! the signed sender. The nodes come from the leases this node already holds,
//! so a call makes no request to the store.

use std::sync::Arc;
use std::time::Duration;

use oss_transport::actions::insights::{INSIGHTS_ACTION, InsightsRequest, InsightsResponse};
use oss_transport::auth::Authenticator;
use oss_transport::client::Client;
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};

use super::insights_peers::{InsightPeers, LocalInsights};
use crate::forward_call::{owner_of, signed_call};
use crate::push_link::Leases;

/// Answers a peer's call from this node's own windows. It never asks
/// another node: a call is for this node alone.
pub struct InsightsHandler {
    local: Arc<dyn LocalInsights>,
}

impl InsightsHandler {
    /// A handler answering from `local`.
    #[must_use]
    pub fn new(local: Arc<dyn LocalInsights>) -> Self {
        Self { local }
    }
}

impl Handler for InsightsHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let wire = InsightsRequest::read(&mut Input::new(request.message)).map_err(|e| {
            // ALLOC: error path; one message.
            RemoteException::status(&format!("bad insights request: {e}"), "BAD_REQUEST")
        })?;
        let (status, body) = self.local.answer(&wire);
        InsightsResponse { status, body }.write(out).map_err(|_| {
            RemoteException::status("the answer is too large to send", "INTERNAL_SERVER_ERROR")
        })
    }
}

/// Sends calls over the transport client, signed.
pub struct InsightsForwarder<L> {
    client: Arc<Client>,
    auth: Arc<Authenticator>,
    leases: L,
}

impl<L: Leases> InsightsForwarder<L> {
    /// A forwarder calling through `client`, signing with `auth`, finding
    /// nodes in `leases`.
    pub fn new(client: Arc<Client>, auth: Arc<Authenticator>, leases: L) -> Self {
        Self {
            client,
            auth,
            leases,
        }
    }
}

impl<L: Leases> InsightPeers for InsightsForwarder<L> {
    fn peers(&self) -> Vec<String> {
        self.leases
            .current()
            .iter()
            .filter(|lease| !lease.revoked)
            .map(|lease| lease.node_id.clone())
            .collect()
    }

    fn ask(
        &self,
        node: &str,
        request: &InsightsRequest,
        timeout: Duration,
    ) -> Result<InsightsResponse, String> {
        let owner = owner_of(&self.leases, node).map_err(|e| e.to_string())?;
        let answer = signed_call(
            &self.client,
            &self.auth,
            INSIGHTS_ACTION,
            (&owner.0, owner.1),
            timeout,
            64,
            |out| request.write(out),
        )
        .map_err(|e| e.to_string())?;
        InsightsResponse::read(&mut Input::new(answer.message()))
            .map_err(|_| "unreadable answer".to_owned())
    }
}
