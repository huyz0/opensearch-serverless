//! Answers sent after the handler returned: a handler that has nothing to
//! say yet takes a [`Later`] and answers from another thread, so a request
//! that waits (a long poll) holds no worker.
//!
//! A [`Later`] owns copies of what an answer needs (the channel's writer,
//! the request id, the action, the version), never the request's frame, so
//! the frame's reserved memory is given back when the handler returns. One
//! dropped unanswered answers a failure, so its caller is not left waiting
//! out its deadline. The server hands out at most `max_deferred` at once;
//! past that a handler is told none is left and answers as it would have.

use std::net::TcpStream;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use super::Shared;
use super::reply::respond;
use crate::exception::RemoteException;
use crate::stream::Output;
use crate::version::WireVersion;

/// The most answers a server holds for later at once unless configured
/// otherwise (`ServerConfig::max_deferred`). Each holds a few hundred
/// bytes and no thread.
pub const MAX_DEFERRED: usize = 4_096;

/// A request's answer, to be sent once, from any thread.
///
/// Sending writes to the caller's channel on the calling thread, and may
/// block up to the server's write timeout on a peer that does not read:
/// a thread that answers many should not let one slow peer hold the rest.
/// It holds the server weakly: once the server is dropped, its channels
/// are closed and an answer goes nowhere.
pub struct Later {
    shared: Weak<Shared>,
    writer: Arc<Mutex<TcpStream>>,
    request_id: i64,
    action: String,
    version: WireVersion,
    compress: bool,
    answered: bool,
}

impl Later {
    /// Sends `message` as the answer. A channel that has closed meanwhile
    /// takes nothing; the caller has gone.
    pub fn answer(mut self, message: &[u8]) {
        self.send(Ok(message));
    }

    /// Sends `failure` as the answer.
    pub fn fail(mut self, failure: RemoteException) {
        self.send(Err(failure));
    }

    fn send(&mut self, answer: Result<&[u8], RemoteException>) {
        self.answered = true;
        let Some(shared) = self.shared.upgrade() else {
            return;
        };
        let shared = &shared;
        let sent = match answer {
            Ok(message) => respond(
                &self.writer,
                shared,
                self.request_id,
                &self.action,
                self.version,
                self.compress,
                Ok(&|o: &mut Output<'_>| o.bytes(message)),
            ),
            Err(failure) => respond(
                &self.writer,
                shared,
                self.request_id,
                &self.action,
                self.version,
                self.compress,
                Err(failure),
            ),
        };
        if sent.is_err() {
            // The peer is gone or stuck; its reader notices and ends the channel.
            let stream = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }
}

impl Drop for Later {
    fn drop(&mut self) {
        if !self.answered {
            self.send(Err(RemoteException::status(
                "the answer was dropped before it was sent",
                "INTERNAL_SERVER_ERROR",
            )));
        }
        if let Some(shared) = self.shared.upgrade() {
            shared.deferred.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// What a handler may take to answer later: at most one [`Later`].
pub struct Defer<'a> {
    pub(super) make: &'a mut dyn FnMut() -> Option<Later>,
    pub(super) taken: &'a mut bool,
}

impl Defer<'_> {
    /// The request's answer, to send later; `None` when the server holds
    /// as many as it may already, or one was taken. Once one is taken the
    /// worker sends nothing for this request, whatever the handler returns.
    pub fn take(&mut self) -> Option<Later> {
        if *self.taken {
            return None;
        }
        let later = (self.make)()?;
        *self.taken = true;
        Some(later)
    }
}

/// Makes the [`Later`] for a request a worker runs, counting it against
/// [`MAX_DEFERRED`].
pub(super) fn later_for(
    shared: &Arc<Shared>,
    writer: &Arc<Mutex<TcpStream>>,
    request_id: i64,
    action: &str,
    version: WireVersion,
    compress: bool,
) -> Option<Later> {
    let held = shared.deferred.fetch_add(1, Ordering::AcqRel);
    if held >= shared.config.max_deferred {
        shared.deferred.fetch_sub(1, Ordering::AcqRel);
        return None;
    }
    Some(Later {
        shared: Arc::downgrade(shared),
        writer: Arc::clone(writer),
        request_id,
        // ALLOC: one action name a deferred answer, at most MAX_DEFERRED.
        action: action.to_owned(),
        version,
        compress,
        answered: false,
    })
}
