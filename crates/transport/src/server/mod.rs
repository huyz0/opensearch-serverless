//! The server: answers both handshakes, pings, and requests for registered
//! actions, as a Java node's transport does.
//!
//! One accept thread; a reader thread a channel, which reads whole frames
//! into reserved memory; a fixed pool of workers that run handlers, and a
//! pool and queue of its own for each lane's actions, so a slow action
//! cannot hold the workers others need; the transport handshake has such
//! a lane, so full workers never refuse a new channel. A full worker queue answers a
//! rejection (429), an unknown action
//! `ActionNotFoundTransportException`, a frame that cannot be held an error
//! for its request id, and the channel stays open. A channel that sends no
//! whole frame in time after connecting, or carries nothing for the idle
//! timeout, is closed, and channels are capped.

use std::collections::HashMap;
use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use oss_mem::MemoryBudget;

use crate::channel::{FrameReader, HeldFrame};
use crate::exception::RemoteException;
use crate::frame::VariableHeader;
use crate::handshake::{TRANSPORT_HANDSHAKE_ACTION, TransportHandshakeResponse};
use crate::node::DiscoveryNode;
use crate::secure::ChannelWriter;
use crate::stream::Output;
use crate::traffic::Traffic;
use crate::version::WireVersion;

mod inbound;
mod lanes;
mod later;
mod reply;

use inbound::accept_loop;
pub use later::{Defer, Later, MAX_DEFERRED};
pub use reply::waited;
use reply::work;

/// A request a handler answers.
#[derive(Debug)]
pub struct Request<'a> {
    /// The action.
    pub action: &'a str,
    /// The variable header: the sender's request headers.
    pub variable: &'a VariableHeader,
    /// The message, after the parent task id is still to be read.
    pub message: &'a [u8],
    /// The sender's version.
    pub version: WireVersion,
}

/// Answers one action's requests.
pub trait Handler: Send + Sync {
    /// Writes the response message into `out`, or returns the failure to
    /// answer with. Never waits on a transport call of its own.
    ///
    /// # Errors
    ///
    /// The failure the sender gets.
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException>;

    /// As [`Handler::handle`], with the choice to answer later: a handler
    /// that takes a [`Later`] from `defer` answers through it, from any
    /// thread, and the worker sends nothing for the request. By default it
    /// answers now.
    ///
    /// # Errors
    ///
    /// The failure the sender gets, unless a [`Later`] was taken.
    fn handle_or_defer(
        &self,
        request: &Request<'_>,
        out: &mut Output<'_>,
        defer: Defer<'_>,
    ) -> Result<(), RemoteException> {
        let _ = defer;
        self.handle(request, out)
    }
}

/// Actions served by workers and a queue of their own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lane {
    /// The actions the lane serves.
    pub actions: Vec<String>,
    /// Its worker threads.
    pub workers: usize,
    /// Its requests that may wait for a worker.
    pub queue: usize,
    /// When set, only requests of its actions carrying this request header
    /// with this value; the rest go to the lane serving the action without
    /// one, or to the shared workers. The header is signed as any other.
    pub header: Option<(String, String)>,
}

/// The largest frame a server reads or writes unless configured otherwise.
pub const DEFAULT_MAX_FRAME_BYTES: usize = 100 * 1024 * 1024;

/// How the server runs.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// This node, as the transport handshake describes it.
    pub node: DiscoveryNode,
    /// This node's `cluster.name`.
    pub cluster_name: String,
    /// The largest frame read or written.
    pub max_frame_bytes: usize,
    /// Worker threads.
    pub workers: usize,
    /// Requests that may wait for a worker.
    pub queue: usize,
    /// Lanes: actions with workers and a queue of their own, apart from
    /// `workers` and `queue`.
    pub lanes: Vec<Lane>,
    /// The most inbound channels held at once.
    pub max_inbound_channels: usize,
    /// How long a new channel has to send its first whole frame; zero for
    /// no bound.
    pub handshake_timeout: Duration,
    /// How long a channel may carry nothing before it is closed; zero for
    /// no bound, as a Java node keeps channels it may never use.
    pub idle_timeout: Duration,
    /// How long a response write may block.
    pub write_timeout: Duration,
    /// Where the frames this server reads and writes, and its open
    /// channels, are counted.
    pub traffic: Arc<Traffic>,
    /// The most answers handlers hold to send later at once
    /// ([`MAX_DEFERRED`] by default).
    pub max_deferred: usize,
    /// What wraps each accepted socket and checks its requests; none for
    /// plain TCP.
    pub security: Option<crate::secure::Security>,
    /// What answers a request of an action no handler serves; none answers
    /// it `ActionNotFoundTransportException`.
    pub unknown: Option<Unknown>,
}

/// The handler of every action no other handler serves.
#[derive(Clone)]
pub struct Unknown(pub Arc<dyn Handler>);

impl std::fmt::Debug for Unknown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Unknown")
    }
}

impl ServerConfig {
    /// Counts this server's frames and channels in `traffic`.
    #[must_use]
    pub fn counting_in(mut self, traffic: &Arc<Traffic>) -> Self {
        self.traffic = Arc::clone(traffic);
        self
    }

    /// The defaults ADR 0016 names, for `node` in `cluster_name`, with
    /// `max_members` peers of 16 channels each.
    pub fn new(node: DiscoveryNode, cluster_name: &str, max_members: usize) -> Self {
        Self {
            node,
            // ALLOC: one name per server.
            cluster_name: cluster_name.to_owned(),
            max_frame_bytes: DEFAULT_MAX_FRAME_BYTES,
            workers: 8,
            queue: 256,
            // ALLOC: none until a lane is added.
            lanes: Vec::new(),
            max_inbound_channels: max_members.saturating_mul(16),
            handshake_timeout: Duration::from_secs(10),
            idle_timeout: Duration::from_secs(300),
            write_timeout: Duration::from_secs(30),
            traffic: Arc::new(Traffic::default()),
            max_deferred: MAX_DEFERRED,
            security: None,
            unknown: None,
        }
    }
}

/// The registered handlers, by action.
pub type Handlers = HashMap<String, Arc<dyn Handler>>;

struct Shared {
    config: ServerConfig,
    handlers: Handlers,
    /// The lane each request is queued on.
    lanes: lanes::Lanes,
    reader: FrameReader,
    /// The pool a large answer's copies are reserved from.
    budget: MemoryBudget,
    channels: AtomicUsize,
    /// Requests taken off a channel and not yet answered: queued or running.
    in_flight: AtomicUsize,
    /// Answers handed to handlers to send later and not yet sent.
    deferred: AtomicUsize,
    stopping: AtomicBool,
    /// A handle on every open channel's socket, so stopping closes them.
    open: Mutex<HashMap<u64, TcpStream>>,
    next_channel: AtomicU64,
}

/// Answers `internal:transport/handshake` with this node.
struct Handshake(TransportHandshakeResponse);

impl Handler for Handshake {
    fn handle(&self, _: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        self.0.write(out).map_err(|_| {
            RemoteException::status(
                "the handshake is larger than a transport frame",
                "INTERNAL_SERVER_ERROR",
            )
        })
    }
}

/// Adds the transport handshake's own lane, last: a caller's lane that
/// also serves it is refused at bind as an action in two lanes.
fn handshake_lane(config: &mut ServerConfig) {
    // ALLOC: one lane per server, set at start.
    config.lanes.push(Lane {
        actions: vec![TRANSPORT_HANDSHAKE_ACTION.to_owned()],
        workers: HANDSHAKE_WORKERS,
        queue: HANDSHAKE_QUEUE,
        header: None,
    });
}

/// Workers answering transport handshakes: the answer is a few hundred
/// bytes, so two keep one slow socket's write from holding the rest.
const HANDSHAKE_WORKERS: usize = 2;

/// Handshakes that may wait: a peer sends one a connection, and each is
/// answered in microseconds; the queue's slots are allocated at bind.
const HANDSHAKE_QUEUE: usize = 64;

/// One unit of work for a worker.
struct Job {
    frame: HeldFrame,
    writer: Arc<Mutex<ChannelWriter>>,
    /// When the channel took it off the wire, before any queue.
    taken: std::time::Instant,
}

/// A running server; dropping it stops accepting and closes its channels.
pub struct Server {
    address: SocketAddr,
    shared: Arc<Shared>,
    accept: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for Server {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Server")
            .field("address", &self.address)
            .finish_non_exhaustive()
    }
}

impl Server {
    /// Binds `address` and starts serving `handlers`. Bind before writing
    /// the node's first lease, so a live node's port never refuses.
    ///
    /// # Errors
    ///
    /// The bind's or a thread spawn's failure.
    pub fn bind(
        address: SocketAddr,
        mut config: ServerConfig,
        budget: MemoryBudget,
        mut handlers: Handlers,
    ) -> io::Result<Self> {
        // The transport handshake runs on a worker, as its answer may be
        // compressed and a reader thread's small stack cannot hold the
        // compressor; on workers of its own, as a Java node answers it on
        // the channel's own thread, so full shared workers never refuse a
        // new channel.
        handshake_lane(&mut config);
        let handshake = TransportHandshakeResponse {
            node: Some(config.node.clone()),
            cluster_name: config.cluster_name.clone(),
            version: WireVersion::SHELL,
        };
        handlers.insert(
            // ALLOC: one handler entry per server.
            TRANSPORT_HANDSHAKE_ACTION.to_owned(),
            Arc::new(Handshake(handshake)),
        );
        let listener = TcpListener::bind(address)?;
        let address = listener.local_addr()?;
        let budget_for_answers = budget.clone();
        let reader = FrameReader::new(budget, config.max_frame_bytes);
        let lanes = lanes::Lanes::new(&config.lanes)?;
        let shared = Arc::new(Shared {
            config,
            handlers,
            lanes,
            reader,
            budget: budget_for_answers,
            channels: AtomicUsize::new(0),
            in_flight: AtomicUsize::new(0),
            deferred: AtomicUsize::new(0),
            stopping: AtomicBool::new(false),
            // ALLOC: one entry per open channel, at most the channel cap.
            open: Mutex::new(HashMap::new()),
            next_channel: AtomicU64::new(0),
        });
        // ALLOC: one queue the shared workers' and one a lane's, set at start.
        let mut pools = vec![(shared.config.workers, shared.config.queue)];
        // The handshake's lane is the last.
        let handshake_pool = shared.config.lanes.len();
        pools.extend(shared.config.lanes.iter().map(|l| (l.workers, l.queue)));
        // ALLOC: one sender a pool, set at start.
        let mut jobs = Vec::with_capacity(pools.len());
        for (pool, (workers, queue)) in pools.into_iter().enumerate() {
            let (sender, queue) = sync_channel::<Job>(queue);
            jobs.push(sender);
            let queue = Arc::new(Mutex::new(queue));
            // ALLOC: one thread name a pool, set at start.
            let name = match pool {
                0 => "transport-worker".to_owned(),
                // ALLOC: as above.
                lane if lane == handshake_pool => "transport-handshake".to_owned(),
                // ALLOC: as above.
                lane => format!("transport-lane-{lane}"),
            };
            for _ in 0..workers.max(1) {
                let queue = Arc::clone(&queue);
                let shared = Arc::clone(&shared);
                thread::Builder::new()
                    .name(name.clone())
                    .spawn(move || work(&shared, &queue))?;
            }
        }
        let accept_shared = Arc::clone(&shared);
        let accept = thread::Builder::new()
            .name("transport-accept".into())
            .spawn(move || accept_loop(&listener, &accept_shared, &jobs))?;
        Ok(Self {
            address,
            shared,
            accept: Some(accept),
        })
    }

    /// The bound address.
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// Inbound channels open now.
    pub fn channels(&self) -> usize {
        self.shared.channels.load(Ordering::Acquire)
    }

    /// Requests taken off a channel and not yet answered: waiting for a
    /// worker or running on one.
    pub fn in_flight(&self) -> usize {
        self.shared.in_flight.load(Ordering::Acquire)
    }

    /// Answers handlers took to send later and have not sent; a stopping
    /// server does not wait for them.
    pub fn deferred(&self) -> usize {
        self.shared.deferred.load(Ordering::Acquire)
    }
}

/// The longest a stopping server waits for the requests it has taken.
const DRAIN_LIMIT: Duration = Duration::from_secs(2);

impl Drop for Server {
    fn drop(&mut self) {
        self.shared.stopping.store(true, Ordering::Release);
        // Wake the accept loop with a connection it will drop.
        let _ = TcpStream::connect_timeout(&self.address, Duration::from_millis(100));
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
        // Requests already taken are answered before their sockets close.
        let began = std::time::Instant::now();
        while self.shared.in_flight.load(Ordering::Acquire) > 0 && began.elapsed() < DRAIN_LIMIT {
            thread::sleep(Duration::from_millis(5));
        }
        let open = std::mem::take(
            &mut *self
                .shared
                .open
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        for stream in open.values() {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }
}
