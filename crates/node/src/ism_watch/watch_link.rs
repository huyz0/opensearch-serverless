//! How the owner's watch reaches another node's writer.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_format::NodeLease;
use oss_transport::actions::watch::{WATCH_ACTION, WatchRequest, WatchResponse};
use oss_transport::auth::{Authenticator, MAC_HEADER, identity};
use oss_transport::client::{Call, CallError, Client, PeerId};
use oss_transport::stream::{Input, Output};

use super::WatchLink;
use crate::push_sender::LinkError;

/// How long a watch waits for the writer to answer.
pub const SEND_TIMEOUT: Duration = Duration::from_secs(2);

const MAX_REQUEST_BYTES: usize = 64 << 10;

/// The transport's link.
pub struct TransportWatchLink {
    client: Arc<Client>,
    auth: Arc<Authenticator>,
}

impl TransportWatchLink {
    /// A link calling through `client`, signing with `auth`.
    #[must_use]
    pub fn new(client: Arc<Client>, auth: Arc<Authenticator>) -> Self {
        Self { client, auth }
    }
}

impl WatchLink for TransportWatchLink {
    fn send(
        &self,
        lease: &NodeLease,
        request: &WatchRequest,
    ) -> Result<Option<WatchResponse>, LinkError> {
        let address: SocketAddr = lease.address.parse().map_err(|_| LinkError)?;
        // ALLOC: one request message, at most MAX_REQUEST_BYTES.
        let mut message = Vec::new();
        request
            .write(&mut Output::new(&mut message, MAX_REQUEST_BYTES))
            .map_err(|_| LinkError)?;
        let mac = self
            .auth
            .sign(
                WATCH_ACTION,
                &message,
                &identity(&lease.node_id, &lease.ephemeral_id),
                &[],
            )
            .ok_or(LinkError)?;
        // ALLOC: the MAC header, one entry.
        let headers = [(MAC_HEADER.to_owned(), mac)];
        let peer = PeerId {
            address,
            // ALLOC: one ephemeral id a call.
            ephemeral_id: Some(lease.ephemeral_id.clone()),
            // ALLOC: the peer's zone, one short name a call.
            zone: lease.zone().map(std::sync::Arc::from),
        };
        let call = Call {
            action: WATCH_ACTION,
            headers: &headers,
            compress: false,
            deadline: Instant::now().checked_add(SEND_TIMEOUT).ok_or(LinkError)?,
        };
        match self.client.call(&peer, call, |out| out.bytes(&message)) {
            Ok(answer) => WatchResponse::read(&mut Input::new(answer.message()))
                .map(Some)
                .map_err(|_| LinkError),
            Err(CallError::Remote(e)) if e.is_action_not_found() => Ok(None),
            Err(_) => Err(LinkError),
        }
    }
}
