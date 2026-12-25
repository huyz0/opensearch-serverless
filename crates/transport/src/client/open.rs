//! Opening a socket to a peer: the connect, the security's own handshake
//! when the client has one, then the TCP and transport handshakes, before
//! the socket's reader starts.

use std::collections::HashMap;
use std::io::{self, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::socket::{classify, connect_error, dropped, io_error, remaining, route, wait_readable};
use super::{CallError, Client, Connection, PeerId};
use crate::channel::{ChannelError, HeldFrame, Inbound};
use crate::error::WireError;
use crate::exception::RemoteException;
use crate::frame::{self, FrameMeta, Status, VariableHeader};
use crate::handshake::{
    TCP_HANDSHAKE_ACTION, TRANSPORT_HANDSHAKE_ACTION, TcpHandshakeRequest, TcpHandshakeResponse,
    TransportHandshakeRequest, TransportHandshakeResponse,
};
use crate::node::DiscoveryNode;
use crate::secure::Halves;
use crate::stream::{Input, Output, TaskId};
use crate::version::WireVersion;

impl Client {
    /// Opens a socket and makes both handshakes before its reader starts.
    pub(super) fn open(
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
        let stream =
            TcpStream::connect_timeout(&peer.address, left.min(self.config.connect_timeout))
                .map_err(connect_error)?;
        let _ = stream.set_nodelay(true);
        stream
            .set_read_timeout(Some(remaining(deadline)?))
            .map_err(io_error)?;
        stream
            .set_write_timeout(Some(remaining(deadline)?))
            .map_err(io_error)?;
        let mut halves = match &self.config.security {
            None => Halves::plain(stream.try_clone().map_err(io_error)?).map_err(io_error)?,
            Some(security) => {
                let secured = security
                    .0
                    .connect(&stream, peer.address, opened_by)
                    .map_err(wrap_error)?;
                Halves::of(stream.try_clone().map_err(io_error)?, secured)
            }
        };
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
            request_headers: self.security_headers(),
            ..VariableHeader::default()
        };
        let answer = self.exchange(
            (&stream, &mut halves),
            (meta, (opened_by, give_up)),
            &variable,
            |o| request.write(o),
        )?;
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
            request_headers: self.security_headers(),
            ..VariableHeader::default()
        };
        let answer = self.exchange(
            (&stream, &mut halves),
            (meta, (opened_by, give_up)),
            &variable,
            |o| TransportHandshakeRequest::default().write(o),
        )?;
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
        let Halves {
            read: reader_stream,
            write,
            ..
        } = halves;
        let connection = Arc::new(Connection {
            writer: Mutex::new(write),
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

    /// The headers the client's security puts on every request.
    fn security_headers(&self) -> Vec<(String, String)> {
        self.config
            .security
            .as_ref()
            // ALLOC: the security's few headers, once per socket opened.
            .map(|s| s.0.request_headers().to_vec())
            .unwrap_or_default()
    }

    /// Sends one handshake request and reads its answer, before the
    /// socket's reader runs.
    fn exchange<F>(
        &self,
        (stream, halves): (&TcpStream, &mut Halves),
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
        halves.write.write_all(&buf).map_err(io_error)?;
        halves.write.flush().map_err(io_error)?;
        self.traffic.sent(buf.len());
        // A peer that accepts and never answers holds the handshake: each
        // frame's first byte is waited for in slices, so the caller can
        // give up.
        loop {
            if !halves.read.buffered() {
                wait_readable(stream, until)?;
            }
            match self.reader.read(&mut halves.read, |_, _| Ok(())) {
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

/// A wrapped socket's own handshake that failed: given up in time is
/// unreached, as no request was sent; anything else is the socket's.
fn wrap_error(e: io::Error) -> CallError {
    match e.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => CallError::Unreached,
        kind => CallError::Io(kind),
    }
}
