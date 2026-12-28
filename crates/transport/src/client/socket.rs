//! One socket's traffic after its handshakes: sending a request and waiting
//! for its answer, routing answers to their waiters, and telling failures
//! apart.

use std::io::{self, Write};
use std::net::TcpStream;
use std::sync::PoisonError;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use super::{CallError, Connection};
use crate::channel::{ChannelError, FrameReader, HeldFrame, Inbound};
use crate::exception::{ExceptionKind, RemoteException, ids};
use crate::secure::ChannelReader;
use crate::traffic::Traffic;

pub(super) fn send_and_wait(
    connection: &Connection,
    frame: &[u8],
    answer: &Receiver<Result<HeldFrame, CallError>>,
    (deadline, give_up): (Instant, &dyn Fn() -> bool),
    traffic: &Traffic,
    written: impl FnOnce(),
) -> Result<HeldFrame, CallError> {
    {
        let mut writer = connection
            .writer
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // The kernel takes a write on a socket the peer already closed, and
        // the call fails only once the reader sees the end, with the peer
        // never having read it: such a socket is written nothing.
        if connection.dead.load(Ordering::Acquire) || writer.peer_closed() {
            connection.dead.store(true, Ordering::Release);
            return Err(CallError::Unreached);
        }
        writer
            .set_write_timeout(Some(remaining(deadline)?))
            .map_err(io_error)?;
        if let Err(e) = writer.write_all(frame).and_then(|()| writer.flush()) {
            let _ = writer.shutdown();
            return Err(io_error(e));
        }
        traffic.sent(frame.len());
    }
    written();
    loop {
        let left = remaining(deadline)?;
        match answer.recv_timeout(left.min(GIVE_UP_EVERY)) {
            Ok(result) => return result,
            Err(RecvTimeoutError::Timeout) if left <= GIVE_UP_EVERY || give_up() => {
                return Err(CallError::Timeout);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                return Err(CallError::Io(io::ErrorKind::ConnectionAborted));
            }
        }
    }
}

/// Waits until `stream` has a byte to read, in slices of [`GIVE_UP_EVERY`],
/// and leaves its read timeout at what is left of `deadline`. Ends with
/// [`CallError::Timeout`] at the deadline, or [`CallError::Unreached`] once
/// `give_up` says so: no answer has begun, and a handshake sends no request.
pub(super) fn wait_readable(
    stream: &TcpStream,
    (deadline, give_up): (Instant, &dyn Fn() -> bool),
) -> Result<(), CallError> {
    let mut first = [0u8; 1];
    loop {
        let left = remaining(deadline)?;
        stream
            .set_read_timeout(Some(left.min(GIVE_UP_EVERY)))
            .map_err(io_error)?;
        match stream.peek(&mut first) {
            Ok(_) => {
                stream
                    .set_read_timeout(Some(remaining(deadline)?))
                    .map_err(io_error)?;
                return Ok(());
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                if left <= GIVE_UP_EVERY {
                    return Err(CallError::Timeout);
                }
                if give_up() {
                    return Err(CallError::Unreached);
                }
            }
            Err(e) => return Err(io_error(e)),
        }
    }
}

/// How often a call waiting for its answer asks whether to give up.
pub const GIVE_UP_EVERY: Duration = Duration::from_millis(250);

/// Routes a socket's answers to their waiters until it closes.
pub(super) fn route(
    mut stream: ChannelReader,
    reader: &FrameReader,
    connection: &Connection,
    traffic: &Traffic,
) {
    loop {
        match reader.read(&mut stream, |_, _| Ok(())) {
            Ok(Some(Inbound::Frame(frame))) => {
                traffic.received(frame.header.wire_bytes());
                let waiter = connection
                    .waiters
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&frame.header.request_id);
                if let Some(waiter) = waiter {
                    let _ = waiter.try_send(Ok(frame));
                }
            }
            Ok(Some(Inbound::Dropped {
                request_id, error, ..
            })) => {
                let waiter = connection
                    .waiters
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&request_id);
                if let Some(waiter) = waiter {
                    let _ = waiter.try_send(Err(dropped(&error)));
                }
            }
            Ok(Some(Inbound::Ping)) => {}
            Ok(None) => return connection.fail_all(io::ErrorKind::UnexpectedEof),
            Err(ChannelError::Io(e)) => return connection.fail_all(e.kind()),
            Err(ChannelError::Wire(_)) => return connection.fail_all(io::ErrorKind::InvalidData),
        }
    }
}

/// Why this node could not hold an answer: past the frame bound, or more
/// than its transport memory has free now.
pub(super) fn dropped(error: &RemoteException) -> CallError {
    if error.http_status() == 429 {
        CallError::Busy
    } else {
        CallError::TooLarge
    }
}

/// A failure the peer answered, told apart: authentication refused, or any
/// other.
pub(super) fn classify(failure: RemoteException) -> CallError {
    let root = failure.root();
    let unauthorized = root.kind == Some(ExceptionKind::OpenSearch(ids::SECURITY))
        && matches!(failure.http_status(), 401 | 403);
    if unauthorized {
        CallError::Unauthorized(failure)
    } else {
        CallError::Remote(failure)
    }
}

pub(super) fn remaining(deadline: Instant) -> Result<Duration, CallError> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        Err(CallError::Timeout)
    } else {
        Ok(left)
    }
}

/// A connect's failure: refused only when the host answered that nothing
/// listens; an unreachable host or network is a timeout, as a partition is.
pub(super) fn connect_error(e: io::Error) -> CallError {
    match e.kind() {
        io::ErrorKind::ConnectionRefused => CallError::Refused,
        io::ErrorKind::TimedOut
        | io::ErrorKind::WouldBlock
        | io::ErrorKind::HostUnreachable
        | io::ErrorKind::NetworkUnreachable => CallError::Timeout,
        kind => CallError::Io(kind),
    }
}

/// A failure while opening a socket, before any request byte: a timeout
/// there cannot have reached the peer's handler.
pub(super) fn before_send(error: CallError) -> CallError {
    match error {
        CallError::Timeout => CallError::Unreached,
        other => other,
    }
}

pub(super) fn io_error(e: io::Error) -> CallError {
    match e.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => CallError::Timeout,
        kind => CallError::Io(kind),
    }
}
