//! A call as a span (docs/specs/request-tracing).

use std::time::Duration;

use super::{Answer, Call, CallError, Client, PeerId};
use crate::error::WireError;
use crate::stream::Output;
use oss_obs::span::{self, Kind};

impl Client {
    /// Sends `call` to `peer` with the message `write_message` writes (the
    /// whole request as its `writeTo` writes it, parent task id first), and
    /// waits for the answer. A sampled request records the call as a span.
    ///
    /// # Errors
    ///
    /// [`CallError`], telling the failures apart.
    pub fn call<F>(
        &self,
        peer: &PeerId,
        call: Call<'_>,
        write_message: F,
    ) -> Result<Answer, CallError>
    where
        F: FnOnce(&mut Output<'_>) -> Result<(), WireError>,
    {
        self.call_until(peer, call, &|| false, write_message)
    }

    /// As [`Client::call`], but each wait also ends once `give_up` says so,
    /// asked about every [`super::GIVE_UP_EVERY`]: for the answer, with
    /// [`CallError::Timeout`] as at the deadline (an answer that comes after
    /// is dropped); for a socket's handshake answer or room for a socket,
    /// with [`CallError::Unreached`], since nothing was sent.
    ///
    /// # Errors
    ///
    /// [`CallError`], telling the failures apart.
    pub fn call_until<F>(
        &self,
        peer: &PeerId,
        call: Call<'_>,
        give_up: &dyn Fn() -> bool,
        write_message: F,
    ) -> Result<Answer, CallError>
    where
        F: FnOnce(&mut Output<'_>) -> Result<(), WireError>,
    {
        self.call_traced(peer, (call, give_up, None), write_message)
    }

    /// As [`Client::call`], but a socket this call opens must connect and
    /// make both handshakes within `open_within` (at most the connect
    /// timeout), or the call fails as [`CallError::Unreached`]: for a caller
    /// with somewhere else to ask, to whom a host that accepts and never
    /// answers costs that long, not its whole deadline.
    ///
    /// # Errors
    ///
    /// [`CallError`], telling the failures apart.
    pub fn call_opening_quickly<F>(
        &self,
        peer: &PeerId,
        call: Call<'_>,
        open_within: Duration,
        write_message: F,
    ) -> Result<Answer, CallError>
    where
        F: FnOnce(&mut Output<'_>) -> Result<(), WireError>,
    {
        self.call_traced(peer, (call, &|| false, Some(open_within)), write_message)
    }

    fn call_traced<F>(
        &self,
        peer: &PeerId,
        how: (Call<'_>, &dyn Fn() -> bool, Option<Duration>),
        write_message: F,
    ) -> Result<Answer, CallError>
    where
        F: FnOnce(&mut Output<'_>) -> Result<(), WireError>,
    {
        let mut span = span::child("transport.call", how.0.action, Kind::Client);
        let result = self.call_untraced(peer, how, write_message);
        if result.is_err() {
            span.failed();
        }
        result
    }
}
