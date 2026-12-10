//! How a node's reports reach the owner of the index: a bounded queue and one
//! thread, so a commit never waits on a send.

use std::net::SocketAddr;
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use oss_cluster::placement::{ShardKey, owner};
use oss_format::NodeLease;
use oss_transport::actions::threshold::{THRESHOLD_ACTION, ThresholdRequest, ThresholdResponse};
use oss_transport::auth::{Authenticator, MAC_HEADER, identity};
use oss_transport::client::{Call, CallError, Client, PeerId};
use oss_transport::stream::{Input, Output};

use super::{CountWatch, Reporter};
use crate::push_link::Leases;
use crate::push_sender::LinkError;

/// How long a report waits for the owner to answer.
pub const SEND_TIMEOUT: Duration = Duration::from_secs(2);

/// Reports waiting for the thread before one is dropped; the next commit or
/// the owner's repeat makes it again.
pub const QUEUE: usize = 1024;

const MAX_REQUEST_BYTES: usize = 64 << 10;

/// The owner of managed indices on this node: answers a report in process.
pub trait LocalAnswer: Send + Sync {
    /// The answer to `request` at `now_ms`.
    fn answer(&self, request: &ThresholdRequest, now_ms: i64) -> ThresholdResponse;
}

/// The owner on this node, once its scheduler exists.
pub type LocalOwner = Arc<OnceLock<Arc<dyn LocalAnswer>>>;

/// Sends a threshold request to the node `lease` names.
pub trait ThresholdLink: Send + Sync {
    /// The owner's answer; `None` when the node does not know the action (a
    /// Java node).
    ///
    /// # Errors
    ///
    /// The request did not reach the node, or its answer was not read.
    fn send(
        &self,
        lease: &NodeLease,
        request: &ThresholdRequest,
    ) -> Result<Option<ThresholdResponse>, LinkError>;
}

/// The transport's link.
pub struct TransportThresholdLink {
    client: Arc<Client>,
    auth: Arc<Authenticator>,
}

impl TransportThresholdLink {
    /// A link calling through `client`, signing with `auth`.
    #[must_use]
    pub fn new(client: Arc<Client>, auth: Arc<Authenticator>) -> Self {
        Self { client, auth }
    }
}

impl ThresholdLink for TransportThresholdLink {
    fn send(
        &self,
        lease: &NodeLease,
        request: &ThresholdRequest,
    ) -> Result<Option<ThresholdResponse>, LinkError> {
        let address: SocketAddr = lease.address.parse().map_err(|_| LinkError)?;
        // ALLOC: one request message, at most MAX_REQUEST_BYTES.
        let mut message = Vec::new();
        request
            .write(&mut Output::new(&mut message, MAX_REQUEST_BYTES))
            .map_err(|_| LinkError)?;
        let mac = self
            .auth
            .sign(
                THRESHOLD_ACTION,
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
            action: THRESHOLD_ACTION,
            headers: &headers,
            compress: false,
            deadline: Instant::now().checked_add(SEND_TIMEOUT).ok_or(LinkError)?,
        };
        match self.client.call(&peer, call, |out| out.bytes(&message)) {
            Ok(answer) => ThresholdResponse::read(&mut Input::new(answer.message()))
                .map(Some)
                .map_err(|_| LinkError),
            Err(CallError::Remote(e)) if e.is_action_not_found() => Ok(None),
            Err(_) => Err(LinkError),
        }
    }
}

/// Queues reports for the thread that sends them.
pub struct QueuedReporter {
    queue: SyncSender<ThresholdRequest>,
}

/// What the thread of a [`QueuedReporter`] needs.
pub struct Sending {
    /// The nodes this node knows of.
    pub leases: Arc<dyn Leases>,
    /// How a report reaches a node.
    pub link: Arc<dyn ThresholdLink>,
    /// This node's id.
    pub self_id: String,
    /// The owner here, when this node owns the index.
    pub local: LocalOwner,
    /// The watch the answers go back to.
    pub watch: Arc<OnceLock<Arc<CountWatch>>>,
    /// The time in milliseconds, for a local answer.
    pub clock: fn() -> i64,
}

impl QueuedReporter {
    /// A reporter whose thread sends through `sending`.
    ///
    /// # Errors
    ///
    /// The thread cannot be started.
    pub fn start(sending: Sending) -> std::io::Result<Self> {
        let (queue, rx) = sync_channel(QUEUE);
        std::thread::Builder::new()
            .name("ism-count-report".to_owned())
            .spawn(move || Self::work(&sending, &rx))?;
        Ok(Self { queue })
    }

    fn work(sending: &Sending, rx: &Receiver<ThresholdRequest>) {
        while let Ok(request) = rx.recv() {
            let Some(answer) = Self::ask(sending, &request) else {
                continue;
            };
            if let Some(watch) = sending.watch.get() {
                watch.answered(&request, answer);
            }
        }
    }

    /// The owner's answer to `request`; `None` when there is none now.
    fn ask(sending: &Sending, request: &ThresholdRequest) -> Option<ThresholdResponse> {
        let leases = sending.leases.current();
        let key = ShardKey::new(&request.index, 0);
        let ids = leases.iter().map(|l| l.node_id.as_str());
        let winner = owner(key, ids)?;
        if winner == sending.self_id {
            return sending
                .local
                .get()
                .map(|handler| handler.answer(request, (sending.clock)()));
        }
        let lease = leases.iter().find(|l| l.node_id == winner)?;
        sending.link.send(lease, request).ok().flatten()
    }
}

impl Reporter for QueuedReporter {
    fn report(&self, request: ThresholdRequest) {
        if let Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) =
            self.queue.try_send(request)
        {
            // Dropped: the next commit or the owner's repeat reports again.
        }
    }
}

#[cfg(test)]
#[path = "link_tests.rs"]
mod tests;
