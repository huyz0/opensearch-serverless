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
}

impl<L: Leases> TimedPeer<L> {
    /// `peer`, each read waiting at most `timeout`.
    pub const fn new(peer: TransportPeer<L>, timeout: Duration) -> Self {
        Self { peer, timeout }
    }
}

impl<L: Leases> BlobPeer for TimedPeer<L> {
    fn read(
        &self,
        ask: &BlobReadRequest,
        answer: &mut dyn FnMut(BlobReadResponse<'_>) -> BlobResult<()>,
    ) -> BlobResult<()> {
        read(&self.peer, self.timeout, ask, answer)
    }
}

impl<L: Leases> BlobPeer for TransportPeer<L> {
    fn read(
        &self,
        ask: &BlobReadRequest,
        answer: &mut dyn FnMut(BlobReadResponse<'_>) -> BlobResult<()>,
    ) -> BlobResult<()> {
        read(self, BLOB_READ_TIMEOUT, ask, answer)
    }
}

/// One blob read: a busy peer (its lane full, or no socket free) is
/// [`BlobError::Throttled`], any other failure [`BlobError::Unavailable`].
fn read<L: Leases>(
    peer: &TransportPeer<L>,
    timeout: Duration,
    ask: &BlobReadRequest,
    answer: &mut dyn FnMut(BlobReadResponse<'_>) -> BlobResult<()>,
) -> BlobResult<()> {
    let called = peer.try_call_with(
        BLOB_READ_ACTION,
        timeout,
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
