//! One group's driver thread: it owns the [`Host`], takes peer messages
//! and client calls from two bounded queues, ticks from a monotonic clock,
//! steps everything that arrived as one batch (one fsync), sends what the
//! replica says and answers the callers waiting on it.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use oss_state::host::{Host, Out};
use oss_state::wire::{Request, encode_msg};
use oss_state::{Input, Msg, NodeId, Reply};

/// Where a replica's messages go: fire and forget. An implementation never
/// blocks the driver; it drops a message it cannot queue.
pub trait Outbound: Send + Sync {
    /// Sends `body` (the wire form of one message) to voter `to`.
    fn send(&self, to: NodeId, body: Vec<u8>);

    /// The group's configuration changed (`own` is this replica's id): a
    /// sender for each new peer.
    fn members(&self, _members: &oss_state::members::Members, _own: NodeId) {}

    /// The group applied a split: start group `child` on `replicas` from
    /// `kv`. Called from the driver, so it must not block; it may be called
    /// again for the same child after a restart.
    #[allow(clippy::boxed_local)]
    fn split(&self, _child: u64, _replicas: Vec<NodeId>, _kv: Box<oss_state::Kv>) {}

    /// The split that made `child` was taken back: drop it.
    fn split_cancelled(&self, _child: u64) {}
}

/// How a service runs.
#[derive(Clone, Debug)]
pub struct ServiceSettings {
    /// The length of one tick.
    pub tick: Duration,
    /// Peer messages waiting for the driver, at most.
    pub peer_queue: usize,
    /// Client calls waiting for the driver, at most.
    pub client_queue: usize,
    /// Bytes the peer queue, and the call queue, hold at most while the
    /// driver is busy (one larger message is taken alone, from an empty
    /// queue). The driver takes a whole queue at a time, so a group holds up
    /// to about twice this per queue while a batch is being synced.
    pub queue_bytes: usize,
}

impl Default for ServiceSettings {
    fn default() -> Self {
        Self {
            tick: Duration::from_millis(100),
            peer_queue: 4_096,
            client_queue: 1_024,
            queue_bytes: 64 << 20,
        }
    }
}

// One answer, handed from the driver to the caller waiting for it.
struct Slot {
    reply: Mutex<Option<Reply>>,
    ready: Condvar,
}

impl Slot {
    fn put(&self, reply: Reply) {
        *self.reply.lock().unwrap_or_else(PoisonError::into_inner) = Some(reply);
        self.ready.notify_all();
    }
}

struct Call {
    request: Request,
    deadline: Instant,
    slot: Arc<Slot>,
}

#[derive(Default)]
struct Queues {
    peers: VecDeque<(NodeId, Msg)>,
    calls: VecDeque<Call>,
    // Bytes in each queue.
    peer_bytes: usize,
    call_bytes: usize,
    // The driver is gone: nothing queued now would ever be answered.
    closed: bool,
    // Snapshots asked for a backup.
    exports: Vec<Arc<export::Ask>>,
}

/// What a replica reports about itself, for health and metrics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Status {
    /// Whether it leads.
    pub leader: bool,
    /// Its term.
    pub term: u64,
    /// The last log index it applied.
    pub applied: u64,
    /// The last log index a snapshot covers.
    pub snapshot: u64,
    /// Whether the group is quiet ([ADR 0909] P5): no heartbeats sent or
    /// awaited until something wakes it.
    ///
    /// [ADR 0909]: ../../../../docs/adr/0909-state-groups-sit-on-subsets-and-idle-groups-go-quiet.md
    pub quiet: bool,
}

struct Shared {
    status: [AtomicU64; 5],
    queues: Mutex<Queues>,
    wake: Condvar,
    stop: AtomicBool,
    failed: AtomicBool,
    removed: AtomicBool,
    voters: Mutex<Vec<NodeId>>,
    members: Mutex<Option<oss_state::members::Members>>,
    settings: ServiceSettings,
}

/// A running group replica.
pub struct Service {
    shared: Arc<Shared>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl Service {
    /// Starts the driver over `host`, sending through `out`.
    ///
    /// # Errors
    /// The thread could not be spawned.
    pub fn start(
        host: Host,
        out: Arc<dyn Outbound>,
        settings: ServiceSettings,
    ) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            queues: Mutex::new(Queues::default()),
            wake: Condvar::new(),
            stop: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            removed: AtomicBool::new(false),
            voters: Mutex::new(Vec::new()),
            members: Mutex::new(None),
            status: Default::default(),
            settings,
        });
        let driver = Arc::clone(&shared);
        let join = thread::Builder::new()
            .name("state-driver".to_owned())
            .spawn(move || {
                let exit = Exit(Arc::clone(&driver));
                drive(&exit.0, host, out.as_ref());
            })?;
        Ok(Self {
            shared,
            join: Mutex::new(Some(join)),
        })
    }

    /// Queues a message from voter `from`; false if the queue is full or
    /// the service is finished (the message is dropped, as the network
    /// may).
    pub fn recv(&self, from: NodeId, msg: Msg) -> bool {
        if self.failed() || self.removed() {
            return false;
        }
        let mut q = self
            .shared
            .queues
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let bytes = msg.bytes();
        let cap = self.shared.settings.queue_bytes;
        if q.closed
            || q.peers.len() >= self.shared.settings.peer_queue
            || !admits(q.peers.len(), q.peer_bytes, bytes, cap)
        {
            return false;
        }
        q.peer_bytes = q.peer_bytes.saturating_add(bytes);
        q.peers.push_back((from, msg));
        drop(q);
        self.shared.wake.notify_one();
        true
    }

    /// Runs `request` on the group and waits up to `wait` for its answer.
    /// A full queue is `Busy`; a finished service says `NotLeader(None)`
    /// so the caller tries another member. A write that is not answered in
    /// time is `Ambiguous`, a query `Busy`.
    pub fn call(&self, request: Request, wait: Duration) -> Reply {
        if self.failed() || self.removed() {
            return Reply::NotLeader(None);
        }
        let write = matches!(request, Request::Op(_));
        let slot = Arc::new(Slot {
            reply: Mutex::new(None),
            ready: Condvar::new(),
        });
        let deadline = Instant::now()
            .checked_add(wait)
            .unwrap_or_else(Instant::now);
        {
            let mut q = self
                .shared
                .queues
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if q.closed {
                // The driver left: nothing was proposed.
                return Reply::NotLeader(None);
            }
            let bytes = call_bytes(&request);
            if q.calls.len() >= self.shared.settings.client_queue
                || !admits(
                    q.calls.len(),
                    q.call_bytes,
                    bytes,
                    self.shared.settings.queue_bytes,
                )
            {
                return Reply::Busy;
            }
            q.call_bytes = q.call_bytes.saturating_add(bytes);
            q.calls.push_back(Call {
                request,
                deadline,
                slot: Arc::clone(&slot),
            });
        }
        self.shared.wake.notify_one();
        let mut held = slot.reply.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(reply) = held.take() {
                return reply;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return if write { Reply::Ambiguous } else { Reply::Busy };
            }
            held = slot
                .ready
                .wait_timeout(held, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// What the replica last reported.
    pub fn status(&self) -> Status {
        let s = &self.shared.status;
        Status {
            leader: s[0].load(Ordering::Relaxed) == 1,
            term: s[1].load(Ordering::Relaxed),
            applied: s[2].load(Ordering::Relaxed),
            snapshot: s[3].load(Ordering::Relaxed),
            quiet: s[4].load(Ordering::Relaxed) == 1,
        }
    }

    /// The voters of the configuration this replica last reported (empty
    /// until it reports one).
    pub fn voters(&self) -> Vec<NodeId> {
        self.shared
            .voters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The configuration this replica last reported, read without asking
    /// the group (a quiet group stays quiet); none until it reports one.
    pub fn members(&self) -> Option<oss_state::members::Members> {
        self.shared
            .members
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Whether the driver stopped on a disk failure: the node tears it down
    /// and starts the group again from its disk.
    pub fn failed(&self) -> bool {
        self.shared.failed.load(Ordering::SeqCst)
    }

    /// Marks the driver failed as a disk error would, for a test of the
    /// restart.
    #[cfg(test)]
    pub(super) fn poison(&self) {
        self.shared.failed.store(true, Ordering::SeqCst);
    }

    /// Whether this replica applied its own removal from the group and
    /// stopped; its directory is marked and is not opened again.
    pub fn removed(&self) -> bool {
        self.shared.removed.load(Ordering::SeqCst)
    }

    /// Stops the driver and waits for it.
    pub fn stop(&self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        {
            // Under the lock the driver checks the flag under, so a driver
            // about to sleep cannot miss the notice.
            let _q = self
                .shared
                .queues
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            self.shared.wake.notify_all();
        }
        let join = self
            .join
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(j) = join {
            let _ = j.join();
        }
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.stop();
    }
}

// Remembers the voters of a configuration and tells the outbound side.
fn report(shared: &Shared, out: &dyn Outbound, m: &oss_state::members::Members, own: NodeId) {
    *shared.voters.lock().unwrap_or_else(PoisonError::into_inner) =
        m.voters.iter().copied().collect();
    *shared
        .members
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(m.clone());
    out.members(m, own);
}

/// How long a quiet driver sleeps between looks at the stop flag.
const QUIET_WAIT: Duration = Duration::from_secs(1);

fn drive(shared: &Shared, mut host: Host, out: &dyn Outbound) {
    let tick = shared.settings.tick;
    let mut next_tick = Instant::now()
        .checked_add(tick)
        .unwrap_or_else(Instant::now);
    let mut pending: HashMap<u64, (Arc<Slot>, Instant, bool)> = HashMap::new();
    let mut next_req = 1u64;
    let own = host.raft().id();
    report(shared, out, host.raft().members(), own);
    while !shared.stop.load(Ordering::SeqCst) {
        let (peers, calls, exports) = {
            let mut q = shared.queues.lock().unwrap_or_else(PoisonError::into_inner);
            if q.peers.is_empty()
                && q.calls.is_empty()
                && q.exports.is_empty()
                && !shared.stop.load(Ordering::SeqCst)
            {
                // A quiet group has no tick to keep: it sleeps until a
                // message, call or export arrives, looking up once a second
                // for a stop.
                let wait = if host.raft().quiet() && pending.is_empty() {
                    QUIET_WAIT
                } else {
                    next_tick.saturating_duration_since(Instant::now())
                };
                if !wait.is_zero() {
                    q = shared
                        .wake
                        .wait_timeout(q, wait)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0;
                }
            }
            q.peer_bytes = 0;
            q.call_bytes = 0;
            (
                std::mem::take(&mut q.peers),
                std::mem::take(&mut q.calls),
                std::mem::take(&mut q.exports),
            )
        };
        let now = Instant::now();
        let mut inputs =
            Vec::with_capacity(peers.len().saturating_add(calls.len()).saturating_add(1));
        // Ticks that fell due while the thread was stuck count as one.
        if now >= next_tick {
            inputs.push(Input::Tick);
            next_tick = now.checked_add(tick).unwrap_or(now);
        }
        // Peer messages go ahead of client calls.
        inputs.extend(
            peers
                .into_iter()
                .map(|(from, msg)| Input::Recv { from, msg }),
        );
        for call in calls {
            if call.deadline <= now {
                continue;
            }
            let req = next_req;
            next_req = next_req.wrapping_add(1);
            let write = matches!(call.request, Request::Op(_));
            pending.insert(req, (call.slot, call.deadline, write));
            inputs.push(match call.request {
                Request::Op(op) => Input::Propose { req, op },
                Request::Query(query) => Input::Read { req, query },
            });
        }
        if !inputs.is_empty() {
            let mut removed = false;
            match host.batch(inputs) {
                Ok(outs) => {
                    for o in outs {
                        match o {
                            Out::Send { to, msg } => {
                                // ALLOC: one message body, bounded by the batch bytes.
                                let mut body = Vec::new();
                                encode_msg(&msg, &mut body);
                                out.send(to, body);
                            }
                            Out::Members(m) => report(shared, out, &m, own),
                            Out::SplitCancelled { child } => out.split_cancelled(child),
                            Out::Split {
                                child,
                                replicas,
                                kv,
                            } => out.split(child, replicas, kv),
                            Out::Removed => {
                                shared.removed.store(true, Ordering::SeqCst);
                                removed = true;
                            }
                            Out::Reply { req, reply } => {
                                if let Some((slot, _, _)) = pending.remove(&req) {
                                    slot.put(reply);
                                }
                            }
                        }
                    }
                }
                Err(_) => {
                    shared.failed.store(true, Ordering::SeqCst);
                    export::refuse(exports);
                    break;
                }
            }
            if removed {
                // This replica applied its own removal: it stops.
                export::refuse(exports);
                break;
            }
        }
        if !exports.is_empty() && export::answer(&mut host, exports) {
            shared.failed.store(true, Ordering::SeqCst);
            break;
        }
        let raft = host.raft();
        let values = [
            u64::from(raft.role() == oss_state::Role::Leader),
            raft.term(),
            raft.applied_index(),
            raft.snapshot_index(),
            u64::from(raft.quiet()),
        ];
        for (slot, v) in shared.status.iter().zip(values) {
            slot.store(v, Ordering::Relaxed);
        }
        let now = Instant::now();
        pending.retain(|_, (slot, deadline, write)| {
            if *deadline > now {
                return true;
            }
            slot.put(if *write {
                Reply::Ambiguous
            } else {
                Reply::Busy
            });
            false
        });
    }
    // Finished: everything waiting is told so.
    let rest = {
        let mut q = shared.queues.lock().unwrap_or_else(PoisonError::into_inner);
        // Under the lock a caller takes: after this none queues a call.
        q.closed = true;
        q.peers.clear();
        q.peer_bytes = 0;
        q.call_bytes = 0;
        export::refuse(std::mem::take(&mut q.exports));
        std::mem::take(&mut q.calls)
    };
    for call in rest {
        call.slot.put(Reply::NotLeader(None));
    }
    for (_, (slot, _, write)) in pending {
        slot.put(if write { Reply::Ambiguous } else { Reply::Busy });
    }
}

mod bounds;
mod exit;
mod export;
use bounds::{admits, call_bytes};
use exit::Exit;

#[cfg(test)]
mod queue_tests;
