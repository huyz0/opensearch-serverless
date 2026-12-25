//! The thread that runs the Zen2 follower: it takes what the transport
//! hears and the answers to the follower's calls, feeds them in with the
//! time, and carries out the effects the follower asks for.
//!
//! The follower is sans-IO and single-threaded; this is its only owner.
//! Calls and connects run on short-lived threads, at most
//! [`MAX_IN_FLIGHT`] at once, and come back as events.

use std::collections::HashMap;
use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use oss_stock_coordination::{CallFailure, CallId, Effect, Follower, Millis, Mode, RequestId};
use oss_transport::client::{Call, Client, PeerId};
use oss_transport::node::{DiscoveryNode, TransportAddress};
use oss_transport::server::Later;

use super::applier::StateApplier;
use super::errors;

/// The most calls and connects running at once; past it a call fails at
/// once as a lost connection, which the follower retries on its own clock.
const MAX_IN_FLIGHT: usize = 64;
/// How long a call or connect may take when the follower names no deadline.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// The longest the thread sleeps with nothing to do.
const IDLE: Duration = Duration::from_millis(500);

/// What reaches the driver.
pub(crate) enum Event {
    /// A request the transport heard, answered through `later`.
    Request {
        action: String,
        body: Vec<u8>,
        later: Later,
    },
    /// A call's answer.
    Answered {
        call: CallId,
        result: Result<Vec<u8>, CallFailure>,
    },
    /// A connect and its handshake succeeded.
    Connected {
        address: TransportAddress,
        node: Box<DiscoveryNode>,
    },
    /// A connect failed.
    ConnectFailed { address: TransportAddress },
    /// Stop the thread.
    Stop,
}

/// What the rest of the node can see of the follower.
#[derive(Debug, Default)]
pub(crate) struct View {
    /// The manager followed, while a follower.
    pub(crate) leader: Option<DiscoveryNode>,
    /// The version of the last state applied.
    pub(crate) applied_version: Option<i64>,
}

/// The running driver.
pub(crate) struct Driver {
    events: SyncSender<Event>,
    thread: Option<JoinHandle<()>>,
    view: Arc<Mutex<View>>,
}

impl Driver {
    /// Starts the thread over `follower`, sending calls through `client`.
    pub(crate) fn start(
        mut follower: Follower<StateApplier>,
        client: Arc<Client>,
        (events, inbox): (SyncSender<Event>, Receiver<Event>),
    ) -> std::io::Result<Self> {
        let view = Arc::new(Mutex::new(View::default()));
        let shared = Arc::clone(&view);
        let back = events.clone();
        let thread = thread::Builder::new()
            .name("stock-coordination".into())
            .spawn(move || {
                let epoch = Instant::now();
                follower.start(0);
                let mut run = Run {
                    follower,
                    client,
                    events: back,
                    pending: HashMap::new(),
                    next_request: 0,
                    in_flight: Arc::new(AtomicUsize::new(0)),
                    view: shared,
                    epoch,
                };
                run.drain();
                run.serve(&inbox);
            })?;
        Ok(Self {
            events,
            thread: Some(thread),
            view,
        })
    }

    /// The follower as last seen.
    pub(crate) fn view(&self) -> Arc<Mutex<View>> {
        Arc::clone(&self.view)
    }

    /// Stops the thread and waits for it.
    pub(crate) fn stop(mut self) {
        let _ = self.events.send(Event::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Run {
    follower: Follower<StateApplier>,
    client: Arc<Client>,
    events: SyncSender<Event>,
    pending: HashMap<RequestId, Later>,
    next_request: u64,
    in_flight: Arc<AtomicUsize>,
    view: Arc<Mutex<View>>,
    epoch: Instant,
}

impl Run {
    fn now(&self) -> Millis {
        u64::try_from(self.epoch.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn serve(&mut self, inbox: &Receiver<Event>) {
        loop {
            let wait = self
                .follower
                .next_wake()
                .map_or(IDLE, |at| {
                    Duration::from_millis(at.saturating_sub(self.now()))
                })
                .min(IDLE);
            match inbox.recv_timeout(wait) {
                Ok(Event::Stop) | Err(RecvTimeoutError::Disconnected) => return,
                Ok(event) => self.feed(event),
                Err(RecvTimeoutError::Timeout) => {}
            }
            let now = self.now();
            self.follower.tick(now);
            self.drain();
        }
    }

    fn feed(&mut self, event: Event) {
        let now = self.now();
        match event {
            Event::Request {
                action,
                body,
                later,
            } => {
                self.next_request = self.next_request.wrapping_add(1);
                let id = RequestId(self.next_request);
                self.pending.insert(id, later);
                self.follower.request(now, id, &action, &body);
            }
            Event::Answered { call, result } => match result {
                Ok(body) => self.follower.answered(now, call, Ok(&body)),
                Err(failure) => self.follower.answered(now, call, Err(failure)),
            },
            Event::Connected { address, node } => self.follower.connected(now, &address, *node),
            Event::ConnectFailed { address } => self.follower.connect_failed(now, &address),
            Event::Stop => {}
        }
    }

    fn drain(&mut self) {
        while let Some(effect) = self.follower.poll() {
            self.perform(effect);
        }
    }

    fn perform(&mut self, effect: Effect) {
        match effect {
            Effect::Connect { address } => self.connect(address),
            Effect::Release { .. } => {}
            Effect::Send {
                call,
                to,
                action,
                body,
            } => self.send(call, &to, action, body),
            Effect::Reply { request, result } => {
                let Some(later) = self.pending.remove(&request) else {
                    return;
                };
                match result {
                    Ok(bytes) => later.answer(&bytes),
                    Err(rejection) => {
                        later.fail(errors::answer(rejection));
                    }
                }
            }
            Effect::Apply {
                request,
                version,
                manager_known,
                ..
            } => {
                {
                    let mut view = self.view.lock().unwrap_or_else(PoisonError::into_inner);
                    view.applied_version = Some(version);
                }
                oss_obs::debug!(
                    "stock state applied",
                    version = version,
                    manager_known = manager_known
                );
                let now = self.now();
                self.follower.applied(now, request, Ok(()));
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
                let mut view = self.view.lock().unwrap_or_else(PoisonError::into_inner);
                view.leader = leader;
            }
        }
    }

    /// Runs `job` on a thread of its own, or answers `refused` at once
    /// when [`MAX_IN_FLIGHT`] are running.
    fn spawn(&self, job: impl FnOnce() -> Event + Send + 'static, refused: Event) {
        if self.in_flight.fetch_add(1, Ordering::AcqRel) >= MAX_IN_FLIGHT {
            self.in_flight.fetch_sub(1, Ordering::AcqRel);
            let _ = self.events.try_send(refused);
            return;
        }
        let events = self.events.clone();
        let in_flight = Arc::clone(&self.in_flight);
        let started = thread::Builder::new()
            .name("stock-coordination-call".into())
            .spawn(move || {
                let event = job();
                in_flight.fetch_sub(1, Ordering::AcqRel);
                let _ = events.send(event);
            });
        if started.is_err() {
            self.in_flight.fetch_sub(1, Ordering::AcqRel);
        }
    }

    fn connect(&self, address: TransportAddress) {
        let client = Arc::clone(&self.client);
        let refused = Event::ConnectFailed {
            address: address.clone(),
        };
        self.spawn(
            move || match socket(&address)
                .and_then(|at| client.describe(at, deadline()).map_err(|_| ()))
            {
                Ok(node) => Event::Connected {
                    address,
                    node: Box::new(node),
                },
                Err(()) => Event::ConnectFailed { address },
            },
            refused,
        );
    }

    fn send(&self, call: CallId, to: &DiscoveryNode, action: &'static str, body: Vec<u8>) {
        let client = Arc::clone(&self.client);
        let refused = Event::Answered {
            call,
            result: Err(CallFailure::Disconnected),
        };
        let Ok(address) = socket(&to.address) else {
            let _ = self.events.try_send(refused);
            return;
        };
        let peer = PeerId {
            address,
            ephemeral_id: Some(to.ephemeral_id.clone()),
            zone: None,
        };
        self.spawn(
            move || {
                let call_spec = Call {
                    action,
                    headers: &[],
                    compress: false,
                    deadline: deadline(),
                };
                let result = client
                    .call(&peer, call_spec, |out| out.bytes(&body))
                    .map(|answer| answer.message().to_vec())
                    .map_err(errors::failure);
                Event::Answered { call, result }
            },
            refused,
        );
    }
}

/// When a call started now must end.
fn deadline() -> Instant {
    let now = Instant::now();
    now.checked_add(CALL_TIMEOUT).unwrap_or(now)
}

/// The socket address of a transport address.
fn socket(address: &TransportAddress) -> Result<SocketAddr, ()> {
    let port = u16::try_from(address.port).map_err(|_| ())?;
    Ok(SocketAddr::new(address.ip, port))
}

/// Resolves `discovery.seed_hosts` entries (`host` or `host:port`, port
/// 9300 by default) to transport addresses.
pub(crate) fn resolve(seeds: &[String]) -> Vec<TransportAddress> {
    seeds
        .iter()
        .filter_map(|seed| {
            let with_port = if seed
                .rsplit_once(':')
                .is_some_and(|(_, p)| p.parse::<u16>().is_ok())
            {
                seed.clone()
            } else {
                format!("{seed}:9300")
            };
            let host = with_port.rsplit_once(':').map_or("", |(h, _)| h).to_owned();
            with_port
                .to_socket_addrs()
                .ok()?
                .next()
                .map(|at| TransportAddress {
                    ip: at.ip(),
                    host,
                    port: i32::from(at.port()),
                })
        })
        .collect() // ALLOC: one address a seed, at start.
}
