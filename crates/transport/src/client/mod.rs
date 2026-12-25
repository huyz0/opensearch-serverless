//! The client: sends requests to a peer, Rust or Java, and waits for their
//! answers.
//!
//! Towards each peer it keeps up to `connections_per_peer` sockets, each
//! carrying many requests at once by request id, with one reader thread
//! routing answers to their waiters. A socket is opened with both
//! handshakes, under the caller's deadline: a frozen process accepts TCP and
//! hangs the handshake. Failures are told apart so a caller can act on the
//! one that matters: a refused connection (nothing listens on the peer's
//! port) is not a timeout. Retrying is the caller's choice.

use std::cell::Cell;
use std::collections::HashMap;
use std::io::{self, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use oss_mem::MemoryBudget;

use crate::channel::{ChannelError, FrameReader, HeldFrame, Inbound};
use crate::error::WireError;
use crate::exception::RemoteException;
use crate::frame::{self, FrameMeta, Status, VariableHeader};
use crate::handshake::{
    TCP_HANDSHAKE_ACTION, TRANSPORT_HANDSHAKE_ACTION, TcpHandshakeRequest, TcpHandshakeResponse,
    TransportHandshakeRequest, TransportHandshakeResponse,
};
use crate::node::DiscoveryNode;
use crate::stream::{Input, Output, TaskId};
use crate::traffic::Traffic;
use crate::version::WireVersion;

mod close;
mod peer;
mod pool;
mod socket;
mod tap;
mod traced;

pub use peer::{Call, PeerId};
pub use socket::GIVE_UP_EVERY;
use socket::{
    classify, connect_error, dropped, io_error, remaining, route, send_and_wait, wait_readable,
};
pub use tap::ExchangeTap;
use tap::wire_bytes;

/// Why a call failed.
#[derive(Debug)]
pub enum CallError {
    /// The peer's host refused the connection: nothing listens on its port.
    Refused,
    /// No answer before the deadline after the request may have been sent:
    /// the peer may have acted on it.
    Timeout,
    /// The connect or its handshakes timed out, or the host or network is
    /// unreachable, before any byte of the request was sent: the peer cannot
    /// have acted on it, so the call is safe to retry elsewhere.
    Unreached,
    /// The socket was reset or closed during the call, or its bytes were not
    /// the wire.
    Io(io::ErrorKind),
    /// Every socket to the peer is in use or the client's socket cap is
    /// reached, and none came free before the deadline.
    Busy,
    /// The peer answered a failure.
    Remote(RemoteException),
    /// The peer refused the request's authentication (403 or 401).
    Unauthorized(RemoteException),
    /// The request or the answer is larger than a frame.
    TooLarge,
    /// The node that answered is not the one expected.
    WrongPeer(&'static str),
    /// The node that answered speaks a version this node does not, named.
    OtherVersion(WireVersion),
}

/// How the client runs.
#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// The largest frame sent or read.
    pub max_frame_bytes: usize,
    /// Sockets to one peer, open or opening, retired ones included until
    /// they close.
    pub connections_per_peer: usize,
    /// Sockets to all peers.
    pub max_outbound_sockets: usize,
    /// The longest a connect may take, within the caller's deadline; for
    /// [`Client::call_opening_quickly`], the connect and its handshakes
    /// together (or less, as that call asks).
    pub connect_timeout: Duration,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            max_frame_bytes: 100 * 1024 * 1024,
            connections_per_peer: 4,
            max_outbound_sockets: 4096,
            connect_timeout: Duration::from_secs(1),
        }
    }
}

/// An answered call.
#[derive(Debug)]
pub struct Answer {
    /// The response message, held in reserved memory.
    pub frame: HeldFrame,
}

impl Answer {
    /// The response message.
    pub fn message(&self) -> &[u8] {
        &self.frame.message
    }
}

type Waiter = SyncSender<Result<HeldFrame, CallError>>;

/// One socket to a peer.
struct Connection {
    writer: Mutex<TcpStream>,
    waiters: Mutex<HashMap<i64, Waiter>>,
    in_flight: AtomicUsize,
    dead: AtomicBool,
    /// Out of the pool after a call on it timed out: closed once its last
    /// call ends.
    retired: AtomicBool,
    version: WireVersion,
    /// The ephemeral id of the process that answered the handshake.
    ephemeral_id: String,
    /// The node id that process gave in the handshake.
    node_id: String,
    /// The node the transport handshake described, when it described one.
    node: Option<DiscoveryNode>,
}

impl Connection {
    /// Closes the socket; its reader fails what is in flight.
    fn close(&self) {
        let writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = writer.shutdown(std::net::Shutdown::Both);
    }

    fn fail_all(&self, kind: io::ErrorKind) {
        self.dead.store(true, Ordering::Release);
        let waiters =
            std::mem::take(&mut *self.waiters.lock().unwrap_or_else(PoisonError::into_inner));
        for (_, waiter) in waiters {
            let _ = waiter.try_send(Err(CallError::Io(kind)));
        }
    }
}

/// One peer's sockets.
#[derive(Default)]
struct PeerSlot {
    connections: Vec<Arc<Connection>>,
    /// Sockets being opened, counted against the per-peer cap.
    opening: usize,
    /// Opens to this peer that failed before any request byte, counted.
    failed_opens: u64,
}

/// Sends requests to peers.
pub struct Client {
    config: ClientConfig,
    reader: FrameReader,
    peers: Mutex<HashMap<SocketAddr, PeerSlot>>,
    sockets: Arc<AtomicUsize>,
    next_id: AtomicI64,
    tap: OnceLock<Arc<dyn ExchangeTap>>,
    traffic: Arc<Traffic>,
}

impl Drop for Client {
    /// Closes every socket, so their reader threads end.
    fn drop(&mut self) {
        let peers = std::mem::take(&mut *self.peers.lock().unwrap_or_else(PoisonError::into_inner));
        for connection in peers.values().flat_map(|slot| &slot.connections) {
            connection.close();
        }
    }
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// A client whose frames are charged to `budget`'s transport pool.
    pub fn new(config: ClientConfig, budget: MemoryBudget) -> Self {
        let reader = FrameReader::new(budget, config.max_frame_bytes);
        Self {
            config,
            reader,
            // ALLOC: one entry per peer called, at most the fleet's members.
            peers: Mutex::new(HashMap::new()),
            sockets: Arc::new(AtomicUsize::new(0)),
            next_id: AtomicI64::new(1),
            tap: OnceLock::new(),
            traffic: Arc::new(Traffic::default()),
        }
    }

    /// Tells `tap` of every call's frames from now on; `false` when a tap
    /// was set already, which stays.
    pub fn set_tap(&self, tap: Arc<dyn ExchangeTap>) -> bool {
        self.tap.set(tap).is_ok()
    }

    /// What this client counts, for a server that shares it.
    pub fn traffic(&self) -> &Arc<Traffic> {
        &self.traffic
    }

    /// Sockets open now.
    pub fn sockets(&self) -> usize {
        self.sockets.load(Ordering::Acquire)
    }

    fn call_untraced<F>(
        &self,
        peer: &PeerId,
        (call, give_up, quick): (Call<'_>, &dyn Fn() -> bool, Option<Duration>),
        write_message: F,
    ) -> Result<Answer, CallError>
    where
        F: FnOnce(&mut Output<'_>) -> Result<(), WireError>,
    {
        let connection = self.connection(peer, (call.deadline, give_up), quick)?;
        let request_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        // ALLOC: the call's headers and up to three more, a handful.
        let mut request_headers = call.headers.to_vec();
        // The request's trace, opaque id and tenant, also in what `sign` covered.
        request_headers.extend(oss_obs::context::outgoing_headers());
        let variable = VariableHeader {
            request_headers,
            // ALLOC: one action name per call.
            action: call.action.to_owned(),
            ..VariableHeader::default()
        };
        let meta = FrameMeta {
            request_id,
            status: Status::request(call.compress, false),
            version: connection.version,
        };
        // ALLOC: one request frame, at most the frame bound.
        let mut buf = Vec::new();
        frame::encode(
            &mut buf,
            self.config.max_frame_bytes,
            meta,
            &variable,
            write_message,
        )
        .map_err(|e| match e {
            WireError::TooLarge { .. } => CallError::TooLarge,
            _ => CallError::Io(io::ErrorKind::InvalidData),
        })?;
        let (waiter, answer) = sync_channel(1);
        connection
            .waiters
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(request_id, waiter);
        let tap = self.tap.get();
        let zone = peer.zone.as_deref();
        let sent = Cell::new(false);
        let result = send_and_wait(
            &connection,
            &buf,
            &answer,
            (call.deadline, give_up),
            &self.traffic,
            || {
                sent.set(true);
                if let Some(tap) = tap {
                    tap.sent(
                        zone,
                        call.action,
                        u64::try_from(buf.len()).unwrap_or(u64::MAX),
                    );
                }
            },
        );
        connection
            .waiters
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&request_id);
        if sent.get() && matches!(result, Err(CallError::Timeout)) {
            // The peer may be gone with the socket still open (a lost
            // host sends no reset): the next call must not wait on it too.
            self.retire(&connection);
        }
        drop(connection);
        let frame = result?;
        if let Some(tap) = tap {
            tap.received(zone, call.action, wire_bytes(&frame.header));
        }
        if frame.header.status.is_error() {
            let failure = RemoteException::read(&mut Input::new(&frame.message))
                .ok()
                .flatten()
                .unwrap_or_default();
            return Err(classify(failure));
        }
        Ok(Answer { frame })
    }

    /// Opens a socket and makes both handshakes before its reader starts.
    fn open(
        &self,
        peer: &PeerId,
        (deadline, give_up): (Instant, &dyn Fn() -> bool),
        quick: Option<Duration>,
    ) -> Result<Arc<Connection>, CallError> {
        let left = remaining(deadline)?;
        // Quick, the connect and both handshakes share the connect timeout
        // (or the shorter bound asked): a host that accepts and never
        // answers (a frozen process) is given up as unreached, not held for
        // the caller's whole deadline.
        let opened_by = match quick {
            Some(within) => Instant::now()
                .checked_add(left.min(self.config.connect_timeout).min(within))
                .unwrap_or(deadline),
            None => deadline,
        };
        let mut stream =
            TcpStream::connect_timeout(&peer.address, left.min(self.config.connect_timeout))
                .map_err(connect_error)?;
        let _ = stream.set_nodelay(true);
        stream
            .set_read_timeout(Some(remaining(deadline)?))
            .map_err(io_error)?;
        stream
            .set_write_timeout(Some(remaining(deadline)?))
            .map_err(io_error)?;
        // The TCP handshake: our minimum compatible version, their version back.
        let request = TcpHandshakeRequest {
            parent: TaskId::EMPTY,
            version: Some(WireVersion::MIN_COMPAT),
        };
        let meta = FrameMeta {
            request_id: 0,
            status: Status::request(false, true),
            version: WireVersion::MIN_COMPAT,
        };
        let variable = VariableHeader {
            // ALLOC: one action name per socket opened.
            action: TCP_HANDSHAKE_ACTION.to_owned(),
            ..VariableHeader::default()
        };
        let answer = self.exchange(&mut stream, (meta, (opened_by, give_up)), &variable, |o| {
            request.write(o)
        })?;
        let theirs = TcpHandshakeResponse::read(&mut Input::new(&answer.message))
            .map_err(|_| CallError::Io(io::ErrorKind::InvalidData))?;
        let version = theirs
            .version
            .check_accepted()
            .map_err(|_| CallError::OtherVersion(theirs.version))?;
        // The transport handshake: who answers.
        let meta = FrameMeta {
            request_id: 0,
            status: Status::request(false, false),
            version,
        };
        let variable = VariableHeader {
            // ALLOC: one action name per socket opened.
            action: TRANSPORT_HANDSHAKE_ACTION.to_owned(),
            ..VariableHeader::default()
        };
        let answer = self.exchange(&mut stream, (meta, (opened_by, give_up)), &variable, |o| {
            TransportHandshakeRequest::default().write(o)
        })?;
        let described = TransportHandshakeResponse::read(&mut Input::new(&answer.message))
            .map_err(|_| CallError::Io(io::ErrorKind::InvalidData))?;
        let (node_id, ephemeral_id) = described
            .node
            .as_ref()
            .map(|n: &DiscoveryNode| (n.id.clone(), n.ephemeral_id.clone()))
            .unwrap_or_default();
        if peer
            .ephemeral_id
            .as_ref()
            .is_some_and(|expected| *expected != ephemeral_id)
        {
            return Err(CallError::WrongPeer(
                "another process answers at the lease's address",
            ));
        }
        stream.set_read_timeout(None).map_err(io_error)?;
        let reader_stream = stream.try_clone().map_err(io_error)?;
        let connection = Arc::new(Connection {
            writer: Mutex::new(stream),
            // ALLOC: one waiter per request in flight on this socket.
            waiters: Mutex::new(HashMap::new()),
            in_flight: AtomicUsize::new(0),
            dead: AtomicBool::new(false),
            retired: AtomicBool::new(false),
            version,
            ephemeral_id,
            node_id,
            node: described.node,
        });
        let routed = Arc::clone(&connection);
        let reader = self.reader.clone();
        let sockets = Arc::clone(&self.sockets);
        let traffic = Arc::clone(&self.traffic);
        thread::Builder::new()
            .name("transport-client".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                route(reader_stream, &reader, &routed, &traffic);
                sockets.fetch_sub(1, Ordering::AcqRel);
                traffic.outbound.fetch_sub(1, Ordering::Relaxed);
            })
            .map_err(io_error)?;
        Ok(connection)
    }

    /// Sends one handshake request and reads its answer, before the
    /// socket's reader runs.
    fn exchange<F>(
        &self,
        stream: &mut TcpStream,
        (meta, until): (FrameMeta, (Instant, &dyn Fn() -> bool)),
        variable: &VariableHeader,
        write: F,
    ) -> Result<HeldFrame, CallError>
    where
        F: FnOnce(&mut Output<'_>) -> Result<(), WireError>,
    {
        // ALLOC: one small handshake frame.
        let mut buf = Vec::with_capacity(128);
        frame::encode(&mut buf, self.config.max_frame_bytes, meta, variable, write)
            .map_err(|_| CallError::Io(io::ErrorKind::InvalidData))?;
        stream.write_all(&buf).map_err(io_error)?;
        self.traffic.sent(buf.len());
        // A peer that accepts and never answers holds the handshake: each
        // frame's first byte is waited for in slices, so the caller can
        // give up.
        loop {
            wait_readable(stream, until)?;
            match self.reader.read(stream, |_, _| Ok(())) {
                Ok(Some(Inbound::Frame(frame))) if frame.header.request_id == meta.request_id => {
                    self.traffic.received(frame.header.wire_bytes());
                    if frame.header.status.is_error() {
                        let failure = RemoteException::read(&mut Input::new(&frame.message))
                            .ok()
                            .flatten()
                            .unwrap_or_default();
                        return Err(classify(failure));
                    }
                    return Ok(frame);
                }
                Ok(Some(Inbound::Ping | Inbound::Frame(_))) => {}
                Ok(Some(Inbound::Dropped { error, .. })) => return Err(dropped(&error)),
                Ok(None) => return Err(CallError::Io(io::ErrorKind::UnexpectedEof)),
                Err(ChannelError::Io(e)) => return Err(io_error(e)),
                Err(ChannelError::Wire(_)) => {
                    return Err(CallError::Io(io::ErrorKind::InvalidData));
                }
            }
        }
    }
}
