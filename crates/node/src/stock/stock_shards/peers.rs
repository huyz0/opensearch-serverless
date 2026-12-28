//! The calls a stock copy held here makes to the other copies of its
//! shard and to the manager, beyond a recovery's start: a primary's replica
//! phases and its reports of a replica that failed them.

use std::sync::Arc;
use std::time::Instant;

use oss_transport::client::{Call, CallError, Client, PeerId};
use oss_transport::node::DiscoveryNode;

/// Sends one request to a node and gives its answer's bytes.
pub(crate) trait PeerCall: Send + Sync {
    /// Sends `body` as `action` to `to`, waiting until `deadline`.
    ///
    /// # Errors
    ///
    /// The call failing, the node refusing it included.
    fn call(
        &self,
        to: &DiscoveryNode,
        action: &'static str,
        body: &[u8],
        deadline: Instant,
    ) -> Result<Vec<u8>, CallError>;
}

/// Calls over the member's transport client.
pub(crate) struct OverClient(pub(crate) Arc<Client>);

impl PeerCall for OverClient {
    fn call(
        &self,
        to: &DiscoveryNode,
        action: &'static str,
        body: &[u8],
        deadline: Instant,
    ) -> Result<Vec<u8>, CallError> {
        let port = u16::try_from(to.address.port).map_err(|_| CallError::Unreached)?;
        let peer = PeerId {
            address: std::net::SocketAddr::new(to.address.ip, port),
            // ALLOC: one ephemeral id a call.
            ephemeral_id: Some(to.ephemeral_id.clone()),
            zone: None,
        };
        let call = Call {
            action,
            headers: &[],
            compress: false,
            deadline,
        };
        let answer = self
            .0
            .call_until(&peer, call, &|| false, |out| out.bytes(body))?;
        // ALLOC: one answer a call, bounded by the transport's frame.
        Ok(answer.message().to_vec())
    }
}

/// A member that calls no peer: a node's own tests.
#[cfg(test)]
pub(crate) struct NoPeers;

#[cfg(test)]
impl PeerCall for NoPeers {
    fn call(
        &self,
        _: &DiscoveryNode,
        _: &'static str,
        _: &[u8],
        _: Instant,
    ) -> Result<Vec<u8>, CallError> {
        Err(CallError::Unreached)
    }
}
