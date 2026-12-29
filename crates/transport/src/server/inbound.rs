//! The inbound side of a channel: the accept loop that caps channels and
//! gives each a reader thread, and the reader that answers pings, the TCP
//! handshake and refusals itself and queues each request for its lane.

use std::net::{TcpListener, TcpStream};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use super::reply::{answer_tcp_handshake, respond, write_all};
use super::{Job, Shared};
use crate::channel::Inbound;
use crate::error::WireError;
use crate::exception::RemoteException;
use crate::frame::{FixedHeader, PING};
use crate::secure::Halves;
use crate::version::WireVersion;

pub(super) fn accept_loop(listener: &TcpListener, shared: &Arc<Shared>, jobs: &[SyncSender<Job>]) {
    for stream in listener.incoming() {
        if shared.stopping.load(Ordering::Acquire) {
            return;
        }
        let Ok(stream) = stream else { continue };
        let open = shared.channels.fetch_add(1, Ordering::AcqRel);
        if open >= shared.config.max_inbound_channels {
            shared.channels.fetch_sub(1, Ordering::AcqRel);
            continue;
        }
        shared
            .config
            .traffic
            .server_open
            .fetch_add(1, Ordering::Relaxed);
        let channel_shared = Arc::clone(shared);
        // ALLOC: one sender a pool, a channel.
        let jobs = jobs.to_vec();
        let spawned = thread::Builder::new()
            .name("transport-channel".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                let id = channel_shared.next_channel.fetch_add(1, Ordering::Relaxed);
                if let Ok(handle) = stream.try_clone() {
                    channel_shared
                        .open
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(id, handle);
                }
                // A stop that began before the insert would miss this channel.
                if !channel_shared.stopping.load(Ordering::Acquire) {
                    serve_channel(stream, &channel_shared, &jobs);
                }
                channel_shared
                    .open
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&id);
                channel_shared.channels.fetch_sub(1, Ordering::AcqRel);
                channel_shared
                    .config
                    .traffic
                    .server_open
                    .fetch_sub(1, Ordering::Relaxed);
            });
        if spawned.is_err() {
            // Out of threads: the closure never ran, so give its count back here.
            shared.channels.fetch_sub(1, Ordering::AcqRel);
            shared
                .config
                .traffic
                .server_open
                .fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// A read timeout, or none for zero.
fn bound(timeout: std::time::Duration) -> Option<std::time::Duration> {
    (!timeout.is_zero()).then_some(timeout)
}

/// The channel's halves: the socket's own, or wrapped by the server's
/// security, whose handshake runs here within the handshake timeout.
fn halves(stream: TcpStream, config: &super::ServerConfig) -> std::io::Result<Halves> {
    let Some(security) = &config.security else {
        return Halves::plain(stream);
    };
    let within = bound(config.handshake_timeout).unwrap_or(HANDSHAKE_WITHOUT_BOUND);
    let deadline = std::time::Instant::now()
        .checked_add(within)
        .ok_or(std::io::ErrorKind::InvalidInput)?;
    let secured = security.0.accept(&stream, deadline)?;
    Ok(Halves::of(stream, secured))
}

/// How long a wrapped channel's own handshake may take when the server sets
/// no handshake timeout: a peer that never finishes it holds a thread.
const HANDSHAKE_WITHOUT_BOUND: std::time::Duration = std::time::Duration::from_secs(30);

/// Sets an accepted channel's socket up: no Nagle, so an answer goes out
/// as soon as it is written (with Nagle on, the last part-filled segment of
/// an answer larger than one segment, or the next answer on the channel,
/// waits for the peer's delayed ACK, about 40 ms on Linux), and the write
/// and handshake timeouts.
fn tune(stream: &TcpStream, config: &super::ServerConfig) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(config.write_timeout));
    let _ = stream.set_read_timeout(bound(config.handshake_timeout));
}

fn serve_channel(stream: TcpStream, shared: &Arc<Shared>, jobs: &[SyncSender<Job>]) {
    let config = &shared.config;
    tune(&stream, config);
    let Ok(Halves {
        read: mut reader,
        write,
        authorize,
    }) = halves(stream, config)
    else {
        return;
    };
    let writer = Arc::new(Mutex::new(write));
    let mut seen = false;
    loop {
        let inbound = shared.reader.read(&mut reader, |header, variable| {
            precheck(header)?;
            match &authorize {
                Some(check) if header.status.is_request() && !header.status.is_handshake() => {
                    check.check(&variable.action, &variable.request_headers)
                }
                _ => Ok(()),
            }
        });
        let inbound = match inbound {
            Ok(Some(inbound)) => inbound,
            Ok(None) | Err(_) => return,
        };
        if !seen {
            // A Java peer makes the TCP handshake on its connection's first
            // channel only; any whole frame shows the channel is the wire.
            seen = true;
            let _ = writer
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .set_read_timeout(bound(config.idle_timeout));
        }
        if let Inbound::Frame(frame) = &inbound {
            config.traffic.received(frame.header.wire_bytes());
        }
        match inbound {
            Inbound::Ping => {
                if write_all(&writer, &PING).is_err() {
                    return;
                }
            }
            Inbound::Dropped {
                request_id,
                is_request,
                error,
            } => {
                if is_request
                    && respond(
                        &writer,
                        shared,
                        request_id,
                        "",
                        WireVersion::SHELL,
                        false,
                        Err(error),
                    )
                    .is_err()
                {
                    return;
                }
            }
            Inbound::Frame(frame) if !frame.header.status.is_request() => {
                // A response on a channel this node did not send a request on.
                drop(frame);
                return;
            }
            Inbound::Frame(frame) if frame.header.status.is_handshake() => {
                if let Err(error) = answer_tcp_handshake(&writer, shared, &frame) {
                    if let WireError::UnsupportedVersion { id } = error {
                        // ALLOC: a short version text per refused handshake.
                        let theirs = WireVersion::from_id(id).to_string();
                        // ALLOC: as above.
                        let ours = WireVersion::SHELL.to_string();
                        oss_obs::warn!(
                            "transport handshake refused",
                            version = theirs.as_str(),
                            speaks = ours.as_str()
                        );
                    }
                    return;
                }
            }
            Inbound::Frame(frame) => {
                let (request_id, version, compress) = (
                    frame.header.request_id,
                    frame.header.version,
                    frame.header.status.is_compressed(),
                );
                // ALLOC: one action name per request refused for a full queue.
                let action = frame.variable.action.clone();
                let lane = shared.lanes.of(&action, &frame.variable);
                let Some(queue) = jobs.get(lane) else {
                    return;
                };
                let job = Job {
                    frame,
                    writer: Arc::clone(&writer),
                    taken: std::time::Instant::now(),
                };
                // Counted before it can reach a worker, which uncounts it.
                shared.in_flight.fetch_add(1, Ordering::AcqRel);
                let sent = queue.try_send(job);
                if sent.is_err() {
                    shared.in_flight.fetch_sub(1, Ordering::AcqRel);
                }
                match sent {
                    Ok(()) => {}
                    Err(TrySendError::Full(job)) => {
                        drop(job);
                        let busy =
                            RemoteException::rejected("transport workers are busy; retry later");
                        if respond(
                            &writer,
                            shared,
                            request_id,
                            &action,
                            version,
                            compress,
                            Err(busy),
                        )
                        .is_err()
                        {
                            return;
                        }
                    }
                    Err(TrySendError::Disconnected(_)) => {
                        return;
                    }
                }
            }
        }
    }
}

/// The checks a request's headers pass before its message is held: a
/// version this node speaks. The TCP handshake is not required first: a
/// Java peer makes it on one channel of its connection and sends requests
/// on the others without one.
fn precheck(header: &FixedHeader) -> Result<(), RemoteException> {
    if header.status.is_handshake() || header.version.accepted() {
        return Ok(());
    }
    // ALLOC: one message per refused request.
    let message = format!(
        "version {} ({}) is not supported: this node speaks {} only",
        header.version,
        header.version.id(),
        crate::version::WireVersion::SHELL
    );
    Err(RemoteException::status(&message, "BAD_REQUEST"))
}

#[cfg(test)]
#[path = "inbound_tests.rs"]
mod tests;
