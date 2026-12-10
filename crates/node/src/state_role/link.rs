//! The state role's calls to a peer over the signed transport: one place
//! that signs, sends and classifies, and the sender that carries a
//! replica's messages without ever blocking its driver.

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use oss_state::NodeId;
use oss_transport::actions::state::{MAX_BODY_BYTES, REPLICA_ACTION, StateFrame};
use oss_transport::auth::{Authenticator, MAC_HEADER, identity};
use oss_transport::client::{Call, CallError, Client, PeerId};
use oss_transport::stream::{Input, Output};

use super::service::Outbound;

/// The process a node id names now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerProcess {
    /// The node id.
    pub node_id: String,
    /// The process's ephemeral id.
    pub ephemeral_id: String,
    /// Its transport address.
    pub address: SocketAddr,
}

/// The live process of a node, by id. It answers from memory.
pub type LeaseOf = dyn Fn(&str) -> Option<PeerProcess> + Send + Sync;

/// Why a call did not return an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkError {
    /// The peer's lane is full or no socket was free: nothing was sent.
    Busy,
    /// No live lease, no secret to sign with, or the peer refused the
    /// action: nothing was sent.
    Unreachable,
    /// Sent, and not answered in time or the connection was lost: the peer
    /// may have acted.
    Lost,
}

/// A way to call a node's state actions.
pub trait Peer: Send + Sync {
    /// Calls `action` on `node` with `frame`; returns the answer's body
    /// bytes within `timeout`.
    ///
    /// # Errors
    /// [`LinkError`].
    fn call(
        &self,
        node: &str,
        action: &'static str,
        frame: &StateFrame,
        timeout: Duration,
    ) -> Result<Vec<u8>, LinkError>;
}

/// [`Peer`] over the transport client.
pub struct TransportLink {
    client: Arc<Client>,
    auth: Arc<Authenticator>,
    lease_of: Box<LeaseOf>,
}

impl TransportLink {
    /// Calls through `client`, signed with `auth`, to the process
    /// `lease_of` names.
    #[must_use]
    pub fn new(client: Arc<Client>, auth: Arc<Authenticator>, lease_of: Box<LeaseOf>) -> Self {
        Self {
            client,
            auth,
            lease_of,
        }
    }
}

impl Peer for TransportLink {
    fn call(
        &self,
        node: &str,
        action: &'static str,
        frame: &StateFrame,
        timeout: Duration,
    ) -> Result<Vec<u8>, LinkError> {
        let lease = (self.lease_of)(node).ok_or(LinkError::Unreachable)?;
        // ALLOC: one request message, at most the frame's body cap.
        let mut message = Vec::new();
        frame
            .write(&mut Output::new(
                &mut message,
                MAX_BODY_BYTES.saturating_add(1_024),
            ))
            .map_err(|_| LinkError::Unreachable)?;
        let mac = self
            .auth
            .sign(
                action,
                &message,
                &identity(&lease.node_id, &lease.ephemeral_id),
                &[],
            )
            .ok_or(LinkError::Unreachable)?;
        // ALLOC: the MAC header, one entry.
        let headers = [(MAC_HEADER.to_owned(), mac)];
        let peer = PeerId {
            address: lease.address,
            ephemeral_id: Some(lease.ephemeral_id),
        };
        let call = Call {
            action,
            headers: &headers,
            compress: false,
            deadline: Instant::now()
                .checked_add(timeout)
                .unwrap_or_else(Instant::now),
        };
        match self.client.call(&peer, call, |out| out.bytes(&message)) {
            Ok(answer) => Ok(answer.message().to_vec()),
            Err(CallError::Busy) => Err(LinkError::Busy),
            Err(CallError::Remote(e)) if e.http_status() == 429 => Err(LinkError::Busy),
            Err(CallError::Remote(e)) if e.is_action_not_found() => Err(LinkError::Unreachable),
            // The handler refuses before it proposes anything: a bad
            // request (400) or "starting". Any other remote failure may
            // come after the proposal, so a write is not retried.
            Err(CallError::Remote(e)) if e.http_status() == 400 => Err(LinkError::Unreachable),
            Err(CallError::Refused | CallError::Unauthorized(_)) => Err(LinkError::Unreachable),
            Err(_) => Err(LinkError::Lost),
        }
    }
}

/// Reads the body of a call's answer.
pub(super) fn body_of(answer: &[u8]) -> Option<Vec<u8>> {
    StateFrame::read(&mut Input::new(answer))
        .ok()
        .map(|f| f.body)
}

/// Messages up to this many bytes take a peer's small lane.
const SMALL_MESSAGE: usize = 16 << 10;

struct Lane {
    queue: Mutex<VecDeque<Vec<u8>>>,
    ready: Condvar,
}

/// A replica's outbound messages: one bounded queue and one thread per
/// peer, so a slow or dead peer costs only its own messages.
pub struct ReplicaOutbound {
    // Per peer, a lane for small messages and one for big ones, so a vote
    // or a heartbeat never waits behind a batch of entries or a snapshot
    // piece (the network may reorder; Raft does not mind).
    lanes: HashMap<NodeId, [Arc<Lane>; 2]>,
    cap: usize,
    stop: Arc<AtomicBool>,
    joins: Mutex<Vec<JoinHandle<()>>>,
}

impl ReplicaOutbound {
    /// Sends `group`'s messages to `peers` (`(voter id, node id)`) through
    /// `link`, each call waiting at most `timeout`, each peer's queue
    /// holding at most `cap` messages.
    ///
    /// # Errors
    /// A thread could not be spawned.
    pub fn start(
        group: u64,
        peers: Vec<(NodeId, String)>,
        link: Arc<dyn Peer>,
        timeout: Duration,
        cap: usize,
    ) -> std::io::Result<Arc<Self>> {
        let stop = Arc::new(AtomicBool::new(false));
        let mut lanes = HashMap::new();
        let mut joins = Vec::new();
        for (id, node) in peers {
            let pair = [0, 1].map(|_| {
                Arc::new(Lane {
                    queue: Mutex::new(VecDeque::new()),
                    ready: Condvar::new(),
                })
            });
            lanes.insert(id, pair.clone());
            for (kind, lane) in pair.into_iter().enumerate() {
                let (link, stop, node) = (Arc::clone(&link), Arc::clone(&stop), node.clone());
                joins.push(
                    thread::Builder::new()
                        .name(format!("state-send-{id}-{kind}"))
                        .spawn(move || {
                            send_loop(group, &node, &lane, link.as_ref(), timeout, &stop);
                        })?,
                );
            }
        }
        Ok(Arc::new(Self {
            lanes,
            cap,
            stop,
            joins: Mutex::new(joins),
        }))
    }

    /// Stops the threads.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        for lane in self.lanes.values().flatten() {
            lane.ready.notify_all();
        }
        let joins = std::mem::take(&mut *self.joins.lock().unwrap_or_else(PoisonError::into_inner));
        for j in joins {
            let _ = j.join();
        }
    }
}

impl Outbound for ReplicaOutbound {
    fn send(&self, to: NodeId, body: Vec<u8>) {
        let Some(pair) = self.lanes.get(&to) else {
            return;
        };
        let lane = &pair[usize::from(body.len() > SMALL_MESSAGE)];
        let mut q = lane.queue.lock().unwrap_or_else(PoisonError::into_inner);
        // A full queue drops the oldest: the newest message supersedes it.
        if q.len() >= self.cap {
            q.pop_front();
        }
        q.push_back(body);
        drop(q);
        lane.ready.notify_one();
    }
}

fn send_loop(
    group: u64,
    node: &str,
    lane: &Lane,
    link: &dyn Peer,
    timeout: Duration,
    stop: &AtomicBool,
) {
    while !stop.load(Ordering::SeqCst) {
        let next = {
            let mut q = lane.queue.lock().unwrap_or_else(PoisonError::into_inner);
            if q.is_empty() {
                q = lane
                    .ready
                    .wait_timeout(q, Duration::from_millis(200))
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
            q.pop_front()
        };
        if let Some(body) = next {
            let frame = StateFrame {
                group,
                body,
                ..StateFrame::default()
            };
            // A lost message is as the network may lose it.
            let _ = link.call(node, REPLICA_ACTION, &frame, timeout);
        }
    }
}
