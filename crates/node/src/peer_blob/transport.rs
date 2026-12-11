//! [`BlobPeer`] over the signed node transport.

use std::time::Duration;

use oss_blob::{BlobError, BlobResult};
use oss_transport::actions::blob::{BLOB_READ_ACTION, BlobReadRequest, BlobReadResponse};
use oss_transport::client::CallError;

use super::{BLOB_READ_TIMEOUT, BlobPeer, deliver};
use crate::push_link::Leases;
use crate::warm_join::TransportPeer;

/// A peer over the transport whose reads wait at most `timeout` each.
pub struct TimedPeer<L> {
    peer: TransportPeer<L>,
    timeout: Duration,
    /// The header that picks the peer's serving lane, if any.
    lane: Option<(&'static str, &'static str)>,
}

impl<L: Leases> TimedPeer<L> {
    /// `peer`, each read waiting at most `timeout`.
    pub const fn new(peer: TransportPeer<L>, timeout: Duration) -> Self {
        Self {
            peer,
            timeout,
            lane: None,
        }
    }

    /// The peer, its reads sent with `lane`'s header so the peer serves
    /// them on that lane.
    #[must_use]
    pub fn on_lane(self, lane: (&'static str, &'static str)) -> Self {
        Self {
            lane: Some(lane),
            ..self
        }
    }
}

impl<L: Leases> BlobPeer for TimedPeer<L> {
    fn read(
        &self,
        ask: &BlobReadRequest,
        answer: &mut dyn FnMut(BlobReadResponse<'_>) -> BlobResult<()>,
    ) -> BlobResult<()> {
        read(&self.peer, (self.timeout, self.lane), ask, answer)
    }

    fn read_within(
        &self,
        ask: &BlobReadRequest,
        within: Duration,
        answer: &mut dyn FnMut(BlobReadResponse<'_>) -> BlobResult<()>,
    ) -> BlobResult<()> {
        read(
            &self.peer,
            (self.timeout.min(within), self.lane),
            ask,
            answer,
        )
    }
}

impl<L: Leases> BlobPeer for TransportPeer<L> {
    fn read(
        &self,
        ask: &BlobReadRequest,
        answer: &mut dyn FnMut(BlobReadResponse<'_>) -> BlobResult<()>,
    ) -> BlobResult<()> {
        read(self, (BLOB_READ_TIMEOUT, None), ask, answer)
    }
}

/// One blob read: a busy peer (its lane full, or no socket free) is
/// [`BlobError::Throttled`], any other failure [`BlobError::Unavailable`].
fn read<L: Leases>(
    peer: &TransportPeer<L>,
    (timeout, lane): (Duration, Option<(&'static str, &'static str)>),
    ask: &BlobReadRequest,
    answer: &mut dyn FnMut(BlobReadResponse<'_>) -> BlobResult<()>,
) -> BlobResult<()> {
    let called = peer.try_call_signed(
        BLOB_READ_ACTION,
        (timeout, lane),
        |out| ask.write(out),
        |reply| deliver(Some(reply), ask.len, answer),
    );
    match called {
        Ok(delivered) => delivered,
        Err(Some(error)) if busy(&error) => Err(BlobError::Throttled),
        Err(_) => deliver(None, ask.len, answer),
    }
}

/// Whether `error` says the peer is busy rather than gone.
fn busy(error: &CallError) -> bool {
    match error {
        CallError::Busy => true,
        CallError::Remote(remote) => remote.http_status() == 429,
        _ => false,
    }
}

#[cfg(test)]
#[path = "transport_tests.rs"]
mod tests;
