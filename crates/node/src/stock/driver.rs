//! The thread that runs the Zen2 follower: it takes what the transport
//! hears and the answers to the follower's calls, feeds them in with the
//! time, and carries out the effects the follower asks for.
//!
//! The follower is sans-IO and single-threaded; this is its only owner.
//! Blocking work runs as [`Jobs`]; a job refused at their bound is fed
//! back from a local queue, so every call the follower sends is answered.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use oss_stock_coordination::{CallFailure, CallId, Effect, Follower, Millis, Mode, RequestId};

use super::manager::{Answering, Out, Stand, note_term, random_long};
use oss_transport::client::Client;
use oss_transport::exception::RemoteException;
use oss_transport::node::{DiscoveryNode, TransportAddress};
use oss_transport::server::Later;

use super::applier::StateApplier;
use super::calls::Jobs;
use super::committed::Committed;
use super::errors;

/// The longest the thread sleeps with nothing to do.
const IDLE: Duration = Duration::from_millis(500);
/// How often the seed hosts are resolved again while no manager is
/// followed (the Java resolves them on each peer-finder round).
const RESOLVE_EVERY: Millis = 5_000;

/// What reaches the driver.
pub(crate) enum Event {
    /// A request the transport heard, answered through `later`; `held`
    /// counts its body against the queued-bytes bound until it is fed.
    Request {
        action: String,
        body: Vec<u8>,
        later: Later,
        held: Held,
    },
    /// A call's answer; `lost` names the peer when its connection is gone.
    Answered {
        call: CallId,
        result: Result<Vec<u8>, CallFailure>,
        lost: Option<Box<DiscoveryNode>>,
        /// The node's failure as it answered it, when it did.
        remote: Option<Box<RemoteException>>,
        /// The call never left: no room to send it.
        unsent: bool,
    },
    /// A connect and its handshake succeeded.
    Connected {
        address: TransportAddress,
        node: Box<DiscoveryNode>,
    },
    /// A connect failed.
    ConnectFailed { address: TransportAddress },
    /// The seed hosts, resolved again.
    Seeds(Vec<TransportAddress>),
    /// Stop the thread.
    Stop,
}

/// Bytes of request bodies waiting for the driver, released on drop.
pub(crate) struct Held {
    bytes: usize,
    queued: Arc<AtomicUsize>,
}

impl Held {
    /// Holds `bytes` against `bound`, or `None` past it.
    pub(crate) fn take(queued: &Arc<AtomicUsize>, bytes: usize, bound: usize) -> Option<Self> {
        let before = queued.fetch_add(bytes, Ordering::AcqRel);
        if before.saturating_add(bytes) > bound {
            queued.fetch_sub(bytes, Ordering::AcqRel);
            return None;
        }
        Some(Self {
            bytes,
            queued: Arc::clone(queued),
        })
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.queued.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

/// What the rest of the node can see of the follower.
#[derive(Debug, Default)]
pub(crate) struct View {
    /// The manager followed, while a follower.
    pub(crate) leader: Option<DiscoveryNode>,
    /// The version of the last state applied.
    pub(crate) applied_version: Option<i64>,
    /// The UUID of the last state applied.
    pub(crate) applied_uuid: Option<String>,
}

/// The running driver; dropping it stops the thread.
pub(crate) struct Driver {
    events: SyncSender<Event>,
    stopping: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    view: Arc<Mutex<View>>,
}

impl Driver {
    /// Starts the thread over `follower`, sending calls through `client`
    /// and resolving `seeds` again while it finds no manager.
    pub(crate) fn start(
        mut follower: Follower<StateApplier>,
        client: Arc<Client>,
        seeds: Arc<[String]>,
        (events, inbox): (SyncSender<Event>, Receiver<Event>),
        committed: Arc<Committed>,
        handing_on: Arc<Answering>,
    ) -> std::io::Result<Self> {
        let view = Arc::new(Mutex::new(View::default()));
        // An eligible member stands for election when it finds no manager.
        let stand = follower
            .applier()
            .votes()
            .then(|| Stand::new(follower.local().clone(), Box::new(random_long())));
        let stopping = Arc::new(AtomicBool::new(false));
        let mut run = Run {
            jobs: Jobs::new(client, events.clone()),
            own: VecDeque::new(),
            pending: HashMap::new(),
            next_request: 0,
            view: Arc::clone(&view),
            committed,
            stopping: Arc::clone(&stopping),
            seeds,
            next_resolve: RESOLVE_EVERY,
            epoch: Instant::now(),
            stand,
            handing_on,
        };
        let thread = thread::Builder::new()
            .name("stock-coordination".into())
            .spawn(move || {
                follower.start(0);
                run.drain(&mut follower);
                run.serve(&mut follower, &inbox);
            })?;
        Ok(Self {
            events,
            stopping,
            thread: Some(thread),
            view,
        })
    }

    /// The follower as last seen.
    pub(crate) fn view(&self) -> Arc<Mutex<View>> {
        Arc::clone(&self.view)
    }
}

impl Drop for Driver {
    /// Stops the thread and waits for it: it sees the flag after the event
    /// in hand, or at its next wake.
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        let _ = self.events.try_send(Event::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Run {
    jobs: Jobs,
    /// Events the driver made itself: jobs refused at their bound.
    own: VecDeque<Event>,
    pending: HashMap<RequestId, Later>,
    next_request: u64,
    view: Arc<Mutex<View>>,
    /// The applied state, for the rest of the node.
    committed: Arc<Committed>,
    stopping: Arc<AtomicBool>,
    seeds: Arc<[String]>,
    next_resolve: Millis,
    epoch: Instant,
    /// An eligible member's standing machine, which owns its own calls.
    stand: Option<Stand>,
    /// Set while unknown actions get a manager handing on's answer.
    handing_on: Arc<Answering>,
}

impl Run {
    fn now(&self) -> Millis {
        u64::try_from(self.epoch.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn serve(&mut self, follower: &mut Follower<StateApplier>, inbox: &Receiver<Event>) {
        while !self.stopping.load(Ordering::Acquire) {
            let event = if let Some(own) = self.own.pop_front() {
                Some(own)
            } else {
                let wait = follower
                    .next_wake()
                    .into_iter()
                    .chain(self.stand.as_ref().and_then(Stand::next_wake))
                    .min()
                    .map_or(IDLE, |at| {
                        Duration::from_millis(at.saturating_sub(self.now()))
                    })
                    .min(IDLE);
                match inbox.recv_timeout(wait) {
                    Ok(Event::Stop) | Err(RecvTimeoutError::Disconnected) => return,
                    Ok(event) => Some(event),
                    Err(RecvTimeoutError::Timeout) => None,
                }
            };
            if let Some(event) = event {
                self.feed(follower, event);
            }
            let now = self.now();
            follower.tick(now);
            if let Some(stand) = self.stand.as_mut() {
                stand.tick(follower, now);
            }
            self.resolve_when_due(follower, now);
            self.drain(follower);
        }
    }

    fn resolve_when_due(&mut self, follower: &Follower<StateApplier>, now: Millis) {
        if follower.mode() == Some(Mode::Follower) || now < self.next_resolve {
            return;
        }
        self.next_resolve = now.saturating_add(RESOLVE_EVERY);
        if let Some(refused) = self.jobs.resolve(Arc::clone(&self.seeds)) {
            self.own.push_back(refused);
        }
    }

    fn feed(&mut self, follower: &mut Follower<StateApplier>, event: Event) {
        let now = self.now();
        match event {
            Event::Request {
                action,
                body,
                later,
                held,
            } => {
                self.next_request = self.next_request.wrapping_add(1);
                let id = RequestId(self.next_request);
                // ALLOC: one answer a request, at most the server's
                // deferred-answer bound.
                self.pending.insert(id, later);
                let stood = self
                    .stand
                    .as_mut()
                    .is_some_and(|stand| stand.request(follower, now, (id, &action), &body));
                if !stood {
                    follower.request(now, id, &action, &body);
                }
                drop(held);
            }
            Event::Answered {
                call,
                result,
                lost,
                remote,
                unsent,
            } => {
                let body;
                let result = match result {
                    Ok(bytes) => {
                        body = bytes;
                        Ok(body.as_slice())
                    }
                    Err(failure) => Err(failure),
                };
                match self.stand.as_mut() {
                    Some(stand) if super::manager::owns(call) => {
                        stand.answered_from(
                            follower,
                            now,
                            call,
                            (result, remote.as_deref(), unsent),
                        );
                    }
                    _ => follower.answered(now, call, result),
                }
                if let Some(node) = lost {
                    follower.disconnected(now, &node);
                    if let Some(stand) = self.stand.as_mut() {
                        stand.disconnected(follower, now, &node);
                    }
                }
            }
            Event::Connected { address, node } => follower.connected(now, &address, *node),
            Event::ConnectFailed { address } => follower.connect_failed(now, &address),
            Event::Seeds(seeds) => {
                // A lookup that found nothing keeps the seeds known.
                if !seeds.is_empty() {
                    follower.set_seeds(seeds);
                }
            }
            Event::Stop => {}
        }
    }

    fn drain(&mut self, follower: &mut Follower<StateApplier>) {
        loop {
            while let Some(effect) = follower.poll() {
                self.perform(follower, effect);
            }
            let Some(out) = self.stand.as_mut().and_then(Stand::poll) else {
                break;
            };
            self.stood(out);
        }
        let now = self.now();
        if let Some(stand) = self.stand.as_mut() {
            self.handing_on.set(stand.unserved(follower));
            self.handing_on.set_load(stand.load(now));
        }
    }

    fn stood(&mut self, out: Out) {
        note_term(&self.handing_on, &out);
        let refused = match out {
            Out::Send {
                call,
                to,
                action,
                body,
                timeout,
            } => self.jobs.send((call, timeout), *to, action, body),
            Out::Reply { request, result } => {
                if let Some(later) = self.pending.remove(&request) {
                    match result {
                        Ok(bytes) => later.answer(&bytes),
                        Err(rejection) => later.fail(errors::answer(rejection)),
                    }
                }
                None
            }
            Out::Fail { request, exception } => {
                if let Some(later) = self.pending.remove(&request) {
                    later.fail(*exception);
                }
                None
            }
            Out::Apply(state) => {
                let mut view = self.view.lock().unwrap_or_else(PoisonError::into_inner);
                view.applied_version = Some(state.version);
                // ALLOC: one state UUID per committed state.
                view.applied_uuid = Some(state.state_uuid.clone());
                drop(view);
                self.committed.applied(state);
                // After the slot holds it, so the health waits see it.
                self.handing_on.wake.poke();
                None
            }
            Out::Committed(_) => None,
        };
        if let Some(event) = refused {
            self.own.push_back(event);
        }
    }

    fn perform(&mut self, follower: &mut Follower<StateApplier>, effect: Effect) {
        let refused = match effect {
            Effect::Connect { address } => self.jobs.connect(address),
            // Sockets stay pooled: discovery probes the few
            // manager-eligible nodes, the same that publish and take the
            // joins, and closing one could cut a join or the connection to
            // the manager the leader checks use.
            Effect::Release { .. } => None,
            Effect::Send {
                call,
                to,
                action,
                body,
            } => {
                debug_assert!(
                    !super::manager::owns(call),
                    "the follower's call ids stay below the standing machine's"
                );
                self.jobs.send((call, None), to, action, body)
            }
            Effect::Reply { request, result } => {
                if let Some(later) = self.pending.remove(&request) {
                    match result {
                        Ok(bytes) => later.answer(&bytes),
                        Err(rejection) => later.fail(errors::answer(rejection)),
                    }
                }
                None
            }
            Effect::Apply {
                request,
                version,
                manager_known,
                ..
            } => {
                let applied = follower
                    .applier()
                    .committed_shared()
                    .filter(|state| state.version == version);
                // ALLOC: one state UUID per applied state.
                let uuid = applied.as_ref().map(|state| state.state_uuid.clone());
                // A voter restarted with a state accepted before it holds
                // no copy of it: nothing is applied, the view stays.
                if let Some(state) = applied {
                    self.committed.applied(state);
                    let mut view = self.view.lock().unwrap_or_else(PoisonError::into_inner);
                    view.applied_version = Some(version);
                    view.applied_uuid = uuid;
                }
                oss_obs::debug!(
                    "stock state applied",
                    version = version,
                    manager_known = manager_known
                );
                let now = self.now();
                follower.applied(now, request, Ok(()));
                None
            }
            Effect::Mode { mode, leader } => {
                oss_obs::info!(
                    "stock coordination mode",
                    mode = match mode {
                        Mode::Candidate => "candidate",
                        Mode::Follower => "follower",
                    },
                    leader = leader.as_ref().map_or("", |l| l.name.as_str())
                );
                // ALLOC: the leader's id, a change of leader.
                self.committed
                    .following(leader.as_ref().map(|l| l.id.clone()));
                self.view
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .leader = leader;
                None
            }
            Effect::Halted { reason } => {
                oss_obs::error!(
                    "stock coordination halted: restart the node",
                    reason = reason.as_str()
                );
                None
            }
        };
        if let Some(event) = refused {
            self.own.push_back(event);
        }
    }
}

#[cfg(test)]
#[path = "driver_tests.rs"]
mod tests;
