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
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use oss_mem::MemoryBudget;

use crate::channel::{FrameReader, HeldFrame};
use crate::error::WireError;
use crate::exception::RemoteException;
use crate::frame::{self, FrameMeta, Status, VariableHeader};
use crate::node::DiscoveryNode;
use crate::secure::ChannelWriter;
use crate::stream::{Input, Output};
use crate::traffic::Traffic;
use crate::version::WireVersion;

mod close;
mod open;
mod peer;
mod pool;
mod socket;
#[cfg(test)]
mod socket_tests;
mod tap;
mod traced;

pub use peer::{Call, PeerId};
pub use socket::GIVE_UP_EVERY;
use socket::{classify, send_and_wait};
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
    /// The connect or its handshakes timed out, the host or network is
    /// unreachable, or the peer had closed the pooled socket, before any
    /// byte of the request was sent: the peer cannot have acted on it, so
    /// the call is safe to retry elsewhere.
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
    /// What wraps each socket opened and names the headers every request
    /// carries; none for plain TCP.
    pub security: Option<crate::secure::Security>,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            max_frame_bytes: 100 * 1024 * 1024,
            connections_per_peer: 4,
            max_outbound_sockets: 4096,
            connect_timeout: Duration::from_secs(1),
            security: None,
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
    writer: Mutex<ChannelWriter>,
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
        let _ = writer.shutdown();
    }

    /// Whether the socket is no use for a new request: marked dead, or the
    /// peer closed it (an idle close, or its process stopped) before its
    /// reader saw the end. Marks it dead, so the pool hands it out no more.
    fn closed_by_peer(&self) -> bool {
        let writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        let closed = self.dead.load(Ordering::Acquire) || writer.peer_closed();
        if closed {
            self.dead.store(true, Ordering::Release);
        }
        closed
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
        let mut connection = self.connection(peer, (call.deadline, give_up), quick)?;
        if connection.closed_by_peer() {
            // Another socket, opened afresh if none is left: a peer that only
            // closed an idle socket answers on it; a stopped one ends this
            // call as refused or unreached, with nothing sent.
            connection = self.connection(peer, (call.deadline, give_up), quick)?;
        }
        let request_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        // ALLOC: the call's headers and up to three more, a handful.
        let mut request_headers = call.headers.to_vec();
        // The request's trace, opaque id and tenant, also in what `sign` covered.
        request_headers.extend(oss_obs::context::outgoing_headers());
        if let Some(security) = &self.config.security {
            request_headers.extend_from_slice(security.0.request_headers());
        }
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
}
