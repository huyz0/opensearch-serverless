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
use oss_transport::actions::state::{REPLICA_ACTION, StateFrame};
use oss_transport::stream::Input;

use super::service::Outbound;

/// The request header naming, comma-separated, the members a caller
/// could not reach before this call.
pub const UNREACHED_HEADER: &str = "x-oss-state-unreached";

/// The request header saying how many other members the caller told,
/// before this one, that it could not reach those named.
pub const PLACE_HEADER: &str = "x-oss-state-place";

/// What a caller says along with a call: the members it could not reach,
/// and how many others it told so before this one (the order in which
/// the quiet followers it tells campaign).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Unreached<'a> {
    /// The members this caller could not reach.
    pub ids: &'a [NodeId],
    /// How many other members it told so before this one.
    pub place: u32,
}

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

    /// As [`Peer::call`], telling `node` the members this caller could not
    /// reach, so a quiet follower whose leader is one of them campaigns at
    /// once, in the order told; a peer that cannot carry it calls plainly.
    ///
    /// # Errors
    /// [`LinkError`].
    fn call_hinted(
        &self,
        node: &str,
        action: &'static str,
        frame: &StateFrame,
        timeout: Duration,
        _unreached: Unreached<'_>,
    ) -> Result<Vec<u8>, LinkError> {
        self.call(node, action, frame, timeout)
    }

    /// Whether `node` is in this node's fleet view (holds a live lease);
    /// a peer that cannot tell says yes.
    fn present(&self, _node: &str) -> bool {
        true
    }
}

pub(super) mod batch;
mod transport;
pub use transport::TransportLink;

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
            batch::take(&mut q)
        };
        if !next.is_empty() {
            let frame = StateFrame {
                group,
                body: batch::encode(next),
                ..StateFrame::default()
            };
            // A lost message is as the network may lose it.
            let _ = link.call(node, REPLICA_ACTION, &frame, timeout);
        }
    }
}
