//! The state role's calls to a peer over the signed transport: one place
//! that signs, sends and classifies, and the sender that carries a
//! replica's messages without ever blocking its driver.

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use oss_state::NodeId;
use oss_transport::actions::state::{MAX_BODY_BYTES, REPLICA_ACTION, StateFrame};
use oss_transport::auth::{Authenticator, MAC_HEADER, identity};
use oss_transport::client::{Call, CallError, Client, PeerId};
use oss_transport::stream::{Input, Output};

use super::address_book::AddressBook;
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
    /// The zone its lease declares, when it declares one.
    pub zone: Option<std::sync::Arc<str>>,
}

/// The live process of a node, by id. It answers from memory.
pub type LeaseOf = dyn Fn(&str) -> Option<PeerProcess> + Send + Sync;

/// Why a call did not return an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkError {
    /// The peer's lane is full or no socket was free: nothing was sent.
    Busy,
    /// No live lease, no secret to sign with, the peer refused the action,
    /// or another process answers at the leased address: nothing was sent.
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

    /// Whether `node` is in this node's fleet view (holds a live lease);
    /// a peer that cannot tell says yes.
    fn present(&self, _node: &str) -> bool {
        true
    }
}

/// [`Peer`] over the transport client.
pub struct TransportLink {
    client: Arc<Client>,
    auth: Arc<Authenticator>,
    lease_of: Box<LeaseOf>,
    book: Option<Arc<AddressBook>>,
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
            book: None,
        }
    }

    /// The same, finding a node no live lease names at the address `book`
    /// lists for it, once the handshake there names that node.
    #[must_use]
    pub fn with_addresses(mut self, book: Arc<AddressBook>) -> Self {
        self.book = (!book.is_empty()).then_some(book);
        self
    }

    /// The process `node` is now, and whether its address told: what the
    /// address answered as lately (a lease may name a process gone), else
    /// its live lease, else what the address answers as now.
    fn process(&self, node: &str, timeout: Duration) -> Option<(PeerProcess, bool)> {
        let book = self.book.as_ref();
        if let Some(found) = book.and_then(|b| b.remembered(node)) {
            return Some((found, true));
        }
        if let Some(leased) = (self.lease_of)(node) {
            return Some((leased, false));
        }
        book?.confirm(node, timeout).map(|found| (found, true))
    }
}

impl Peer for TransportLink {
    fn present(&self, node: &str) -> bool {
        let book = self.book.as_ref();
        (self.lease_of)(node).is_some() || book.is_some_and(|b| b.remembered(node).is_some())
    }

    fn call(
        &self,
        node: &str,
        action: &'static str,
        frame: &StateFrame,
        timeout: Duration,
    ) -> Result<Vec<u8>, LinkError> {
        let started = Instant::now();
        let (lease, listed) = self.process(node, timeout).ok_or(LinkError::Unreachable)?;
        // What a confirmation took comes out of the call's time.
        let timeout = timeout.saturating_sub(started.elapsed());
        let leased = (!listed).then(|| lease.ephemeral_id.clone());
        let answer = self.call_process(lease, action, frame, timeout);
        let unreached = answer == Err(LinkError::Unreachable);
        let Some(book) = self.book.as_ref().filter(|_| unreached) else {
            return answer;
        };
        // Nothing reached the process confirmed there: ask the address again.
        if listed {
            book.forget(node);
            return answer;
        }
        // The lease names a process gone: the address may answer as another.
        let left = timeout.saturating_sub(started.elapsed());
        match book.confirm(node, left) {
            Some(found) if Some(&found.ephemeral_id) != leased.as_ref() => {
                let left = timeout.saturating_sub(started.elapsed());
                self.call_process(found, action, frame, left)
            }
            _ => answer,
        }
    }
}

impl TransportLink {
    fn call_process(
        &self,
        lease: PeerProcess,
        action: &'static str,
        frame: &StateFrame,
        timeout: Duration,
    ) -> Result<Vec<u8>, LinkError> {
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
            zone: lease.zone.clone(),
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
            // Connect or handshake timed out, or the host is unreachable: no
            // request byte went out.
            Err(CallError::Refused | CallError::Unreached | CallError::Unauthorized(_)) => {
                Err(LinkError::Unreachable)
            }
            // Another process answers at the lease's address (the node
            // restarted), or the peer speaks a version this node does not:
            // both are found in the handshake, before the request went out.
            Err(CallError::WrongPeer(_)) => Err(LinkError::Unreachable),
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
    closed: AtomicBool,
}

/// How long a removed replica keeps its sender, to hear its farewell.
const REMOVED_KEEP: Duration = Duration::from_secs(60);

/// The ids and node names the group's members have had: the transport
/// accepts a replica message from any of them.
pub type Learned = Arc<RwLock<Vec<(NodeId, String)>>>;

struct Peers {
    lanes: HashMap<NodeId, [Arc<Lane>; 2]>,
    names: HashMap<NodeId, String>,
    removed_at: HashMap<NodeId, Instant>,
    joins: Vec<JoinHandle<()>>,
}

/// A replica's outbound messages: one bounded queue and one thread per
/// peer, so a slow or dead peer costs only its own messages. The peers
/// follow the group's configuration.
pub struct ReplicaOutbound {
    // Per peer, a lane for small messages and one for big ones, so a vote
    // or a heartbeat never waits behind a batch of entries or a snapshot
    // piece (the network may reorder; Raft does not mind).
    peers: RwLock<Peers>,
    // Taken only to add or close a peer, never on the send path.
    change: Mutex<()>,
    group: u64,
    link: Arc<dyn Peer>,
    timeout: Duration,
    cap: usize,
    learned: Learned,
    stop: Arc<AtomicBool>,
    splits: RwLock<Option<Arc<dyn super::children::SplitSink>>>,
}

impl ReplicaOutbound {
    /// Sends the splits this group applies to `sink`.
    pub fn set_splits(&self, sink: Arc<dyn super::children::SplitSink>) {
        *self.splits.write().unwrap_or_else(PoisonError::into_inner) = Some(sink);
    }

    /// Sends `group`'s messages to `peers` (`(voter id, node id)`) through
    /// `link`, each call waiting at most `timeout`, each peer's queue
    /// holding at most `cap` messages. Members the group adds later are
    /// started, and written to `learned` for the receiving side.
    ///
    /// # Errors
    /// A thread could not be spawned.
    pub fn start(
        group: u64,
        peers: Vec<(NodeId, String)>,
        link: Arc<dyn Peer>,
        timeout: Duration,
        cap: usize,
        learned: Learned,
    ) -> std::io::Result<Arc<Self>> {
        let out = Arc::new(Self {
            peers: RwLock::new(Peers {
                lanes: HashMap::new(),
                names: HashMap::new(),
                removed_at: HashMap::new(),
                joins: Vec::new(),
            }),
            change: Mutex::new(()),
            group,
            link,
            timeout,
            cap,
            learned,
            stop: Arc::new(AtomicBool::new(false)),
            splits: RwLock::new(None),
        });
        for (id, node) in peers {
            out.open(id, node)?;
        }
        Ok(out)
    }

    fn open(&self, id: NodeId, node: String) -> std::io::Result<()> {
        let _held = self.change.lock().unwrap_or_else(PoisonError::into_inner);
        let mut p = self.peers.write().unwrap_or_else(PoisonError::into_inner);
        p.removed_at.remove(&id);
        p.names.insert(id, node.clone());
        {
            let mut learned = self.learned.write().unwrap_or_else(PoisonError::into_inner);
            if !learned.iter().any(|(i, n)| *i == id && *n == node) {
                // ALLOC: one entry per id the group ever held, at most a few dozen.
                learned.push((id, node.clone()));
            }
        }
        if p.lanes.contains_key(&id) {
            return Ok(());
        }
        let pair = [0, 1].map(|_| {
            Arc::new(Lane {
                queue: Mutex::new(VecDeque::new()),
                ready: Condvar::new(),
                closed: AtomicBool::new(false),
            })
        });
        for (kind, lane) in pair.iter().enumerate() {
            let (link, stop, node, lane) = (
                Arc::clone(&self.link),
                Arc::clone(&self.stop),
                node.clone(),
                Arc::clone(lane),
            );
            let (group, timeout) = (self.group, self.timeout);
            p.joins.push(
                thread::Builder::new()
                    .name(format!("state-send-{id}-{kind}"))
                    .spawn(move || send_loop(group, &node, &lane, link.as_ref(), timeout, &stop))?,
            );
        }
        p.lanes.insert(id, pair);
        Ok(())
    }

    /// Follows a new configuration: senders for its voters and learners,
    /// those of removed members closed after a while (they still hear the
    /// farewell).
    pub fn members(&self, members: &oss_state::members::Members, own: NodeId) {
        let known = |id: NodeId| {
            self.peers
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .names
                .get(&id)
                .cloned()
                .or_else(|| members.names.get(&id).cloned())
        };
        for id in members.voters.iter().chain(&members.learners) {
            if *id == own {
                continue;
            }
            if let Some(node) = known(*id) {
                let _ = self.open(*id, node);
            }
        }
        let _held = self.change.lock().unwrap_or_else(PoisonError::into_inner);
        let mut p = self.peers.write().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        let mut gone = Vec::new();
        for id in p.lanes.keys().copied().collect::<Vec<_>>() {
            if members.contains(id) {
                continue;
            }
            let since = *p.removed_at.entry(id).or_insert(now);
            if now.saturating_duration_since(since) >= REMOVED_KEEP {
                gone.push(id);
            }
        }
        for id in gone {
            if let Some(pair) = p.lanes.remove(&id) {
                for lane in &pair {
                    lane.closed.store(true, Ordering::SeqCst);
                    lane.ready.notify_all();
                }
            }
            p.removed_at.remove(&id);
        }
    }

    /// Stops the threads.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let joins = {
            let mut p = self.peers.write().unwrap_or_else(PoisonError::into_inner);
            for lane in p.lanes.values().flatten() {
                lane.ready.notify_all();
            }
            std::mem::take(&mut p.joins)
        };
        for j in joins {
            let _ = j.join();
        }
    }
}

impl Outbound for ReplicaOutbound {
    fn send(&self, to: NodeId, body: Vec<u8>) {
        let lane = {
            let p = self.peers.read().unwrap_or_else(PoisonError::into_inner);
            let Some(pair) = p.lanes.get(&to) else {
                return;
            };
            Arc::clone(&pair[usize::from(body.len() > SMALL_MESSAGE)])
        };
        let mut q = lane.queue.lock().unwrap_or_else(PoisonError::into_inner);
        // A full queue drops the oldest: the newest message supersedes it.
        if q.len() >= self.cap {
            q.pop_front();
        }
        q.push_back(body);
        drop(q);
        lane.ready.notify_one();
    }

    fn members(&self, members: &oss_state::members::Members, own: NodeId) {
        ReplicaOutbound::members(self, members, own);
    }

    fn present(&self, id: NodeId) -> Option<bool> {
        let name = self
            .peers
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .names
            .get(&id)
            .cloned();
        // A voter with no name here is one this node cannot tell about.
        name.map(|n| self.link.present(&n))
    }

    fn split_cancelled(&self, child: u64) {
        let sink = self
            .splits
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(sink) = sink {
            sink.split_cancelled(self.group, child);
        }
    }

    fn split(&self, child: u64, replicas: Vec<NodeId>, kv: Box<oss_state::Kv>) {
        let sink = self
            .splits
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(sink) = sink {
            sink.split(self.group, child, replicas, kv);
        }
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
    while !stop.load(Ordering::SeqCst) && !lane.closed.load(Ordering::SeqCst) {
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
