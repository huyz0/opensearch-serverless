//! Answering: the TCP handshake, a response or a failure wrapped as the
//! node's `RemoteTransportException`, and the workers that run handlers.

use std::io::{self, Write};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};

use std::sync::mpsc::Receiver;

use oss_mem::Pool;

use super::later::{Defer, later_for};
use super::{Job, Request, Shared};
use crate::channel::HeldFrame;
use crate::error::WireError;
use crate::exception::RemoteException;
use crate::frame::{self, FrameMeta, Status, VariableHeader};
use crate::handshake::{TcpHandshakeRequest, TcpHandshakeResponse};
use crate::secure::ChannelWriter;
use crate::stream::{Input, Output};
use crate::version::WireVersion;

pub(super) fn answer_tcp_handshake(
    writer: &Arc<Mutex<ChannelWriter>>,
    shared: &Shared,
    frame: &HeldFrame,
) -> Result<(), WireError> {
    let mut input = Input::new(&frame.message);
    let request = TcpHandshakeRequest::read(&mut input)?;
    let peer_min = request.version.unwrap_or(frame.header.version);
    if peer_min > WireVersion::SHELL
        || !(peer_min == WireVersion::MIN_COMPAT || peer_min.accepted())
    {
        return Err(WireError::UnsupportedVersion { id: peer_min.id() });
    }
    let answer = TcpHandshakeResponse {
        version: WireVersion::SHELL,
    };
    let meta = FrameMeta {
        request_id: frame.header.request_id,
        status: Status::response(false, true, false),
        version: frame.header.version,
    };
    // ALLOC: one small handshake frame.
    let mut buf = Vec::with_capacity(64);
    frame::encode(
        &mut buf,
        shared.config.max_frame_bytes,
        meta,
        &VariableHeader::default(),
        |o| answer.write(o),
    )?;
    write_frame(writer, shared, &buf).map_err(|_| WireError::Truncated {
        what: "a handshake response",
    })
}

/// Answers past this many bytes have their message and frame reserved
/// from the transport pool until sent; smaller ones are bounded by the
/// workers.
pub(super) const RESERVED_ANSWER_BYTES: usize = 4 << 20;

pub(super) type MessageWriter<'a> = &'a dyn Fn(&mut Output<'_>) -> Result<(), WireError>;

/// Writes a response frame for `request_id`: the message, or the failure
/// wrapped as the node's `RemoteTransportException`.
pub(super) fn respond(
    writer: &Arc<Mutex<ChannelWriter>>,
    shared: &Shared,
    request_id: i64,
    action: &str,
    version: WireVersion,
    compress: bool,
    answer: Result<MessageWriter<'_>, RemoteException>,
) -> io::Result<()> {
    let config = &shared.config;
    // ALLOC: one response frame, at most the frame bound.
    let mut buf = Vec::new();
    let error = answer.is_err();
    let meta = FrameMeta {
        request_id,
        status: Status::response(compress && !error, false, error),
        version: if version.accepted() {
            version
        } else {
            WireVersion::SHELL
        },
    };
    let variable = VariableHeader::default();
    let encoded = match answer {
        Ok(write) => frame::encode(&mut buf, config.max_frame_bytes, meta, &variable, write),
        Err(cause) => {
            let remote = RemoteException::remote(
                &config.node.name,
                config.node.address.clone(),
                action,
                cause,
            );
            frame::encode(&mut buf, config.max_frame_bytes, meta, &variable, |o| {
                remote.write(o)
            })
        }
    };
    if encoded.is_err() {
        let failure = RemoteException::status(
            "the response is larger than a transport frame",
            "INTERNAL_SERVER_ERROR",
        );
        let remote = RemoteException::remote(
            &config.node.name,
            config.node.address.clone(),
            action,
            failure,
        );
        buf.clear();
        let meta = FrameMeta {
            status: Status::response(false, false, true),
            ..meta
        };
        frame::encode(&mut buf, config.max_frame_bytes, meta, &variable, |o| {
            remote.write(o)
        })
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
    }
    write_frame(writer, shared, &buf)
}

/// Writes a frame, and counts it once it is out.
pub(super) fn write_frame(
    writer: &Arc<Mutex<ChannelWriter>>,
    shared: &Shared,
    bytes: &[u8],
) -> io::Result<()> {
    write_all(writer, bytes)?;
    shared.config.traffic.sent(bytes.len());
    Ok(())
}

pub(super) fn write_all(writer: &Arc<Mutex<ChannelWriter>>, bytes: &[u8]) -> io::Result<()> {
    let mut stream = writer.lock().unwrap_or_else(PoisonError::into_inner);
    stream.write_all(bytes)?;
    stream.flush()
}

/// Takes a request off the server's in-flight count when dropped.
struct Answered<'a>(&'a Shared);

impl Drop for Answered<'_> {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
}

std::thread_local! {
    /// How long the request a worker is running waited for it.
    static WAITED: std::cell::Cell<std::time::Duration> =
        const { std::cell::Cell::new(std::time::Duration::ZERO) };
}

/// How long the request the calling handler is answering waited between
/// the channel taking it off the wire and a worker taking it from its
/// queue: on a worker thread, the last request it took; zero on any other
/// thread. A handler can drop work whose sender
/// stopped waiting meanwhile.
#[must_use]
pub fn waited() -> std::time::Duration {
    WAITED.with(std::cell::Cell::get)
}

pub(super) fn work(shared: &Arc<Shared>, queue: &Arc<Mutex<Receiver<Job>>>) {
    loop {
        let job = {
            let queue = queue.lock().unwrap_or_else(PoisonError::into_inner);
            queue.recv()
        };
        let Ok(job) = job else { return };
        WAITED.with(|w| w.set(job.taken.elapsed()));
        // Uncounted once answered, or if the handler panics.
        let _answered = Answered(shared);
        let frame = &job.frame;
        let action = frame.variable.action.as_str();
        let header = &frame.header;
        let request = Request {
            action,
            variable: &frame.variable,
            message: &frame.message,
            version: header.version,
        };
        let compress = header.status.is_compressed();
        let mut deferred = false;
        let handler = shared
            .handlers
            .get(action)
            .or_else(|| shared.config.unknown.as_ref().map(|unknown| &unknown.0));
        let result = match handler {
            None => Err(RemoteException::action_not_found(action)),
            Some(handler) => {
                // The caller's trace, opaque id and tenant, for the handler's logs and calls.
                let _context = oss_obs::context::scope_from_pairs(&frame.variable.request_headers);
                let _span =
                    oss_obs::span::root("transport.handle", action, oss_obs::span::Kind::Server);
                // ALLOC: the response message, at most the frame bound.
                let mut message = Vec::new();
                let mut make = || {
                    later_for(
                        shared,
                        &job.writer,
                        header.request_id,
                        action,
                        header.version,
                        compress,
                    )
                };
                let defer = Defer {
                    make: &mut make,
                    taken: &mut deferred,
                };
                handler
                    .handle_or_defer(
                        &request,
                        &mut Output::new(&mut message, shared.config.max_frame_bytes),
                        defer,
                    )
                    .map(|()| message)
            }
        };
        if deferred {
            // The handler answers through the `Later` it took, or its drop does.
            continue;
        }
        // A large answer is held twice until sent, in the message and in its
        // frame: reserved here, past what the handler held while it ran,
        // and refused busy when the pool cannot take it.
        let held = match result {
            Ok(message) if message.len() > RESERVED_ANSWER_BYTES => shared
                .budget
                .try_reserve(Pool::Transport, message.len().saturating_mul(2))
                .map(|held| (message, Some(held)))
                .map_err(|_| RemoteException::status("answer over budget", "TOO_MANY_REQUESTS")),
            Ok(message) => Ok((message, None)),
            Err(failure) => Err(failure),
        };
        let sent = match held {
            Ok((message, _held)) => respond(
                &job.writer,
                shared,
                header.request_id,
                action,
                header.version,
                compress,
                Ok(&|o| o.bytes(&message)),
            ),
            Err(failure) => respond(
                &job.writer,
                shared,
                header.request_id,
                action,
                header.version,
                compress,
                Err(failure),
            ),
        };
        if sent.is_err() {
            // The peer is gone or stuck; its reader notices and ends the channel.
            let stream = job.writer.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = stream.shutdown();
        }
    }
}
