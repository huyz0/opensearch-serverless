//! The emulator's test controls: latency, stream rate, random faults, the
//! next requests failed, throttled, answered as lost, or held.

use std::sync::Arc;

use super::faults::{Faults, Latency};
use super::hold::Hold;
use super::{Emulator, lock};
use crate::op::S3Op;

impl Emulator {
    /// Sets how long each request of kind `op` takes.
    pub fn set_latency(&self, op: S3Op, latency: Latency) {
        if let Some(c) = lock(&self.control).get_mut(op.index()) {
            c.latency = latency;
        }
    }

    /// Sets the most bytes a second one GET's body streams at; 0 lifts it.
    pub fn set_stream_rate(&self, bytes_per_second: u64) {
        self.stream.set(bytes_per_second);
    }

    /// Sets the random failure and throttle rates of kind `op`.
    pub fn set_faults(&self, op: S3Op, faults: Faults) {
        if let Some(c) = lock(&self.control).get_mut(op.index()) {
            c.faults = faults;
        }
    }

    /// Fails the next `n` requests of kind `op` with
    /// [`BlobError::Unavailable`](crate::error::BlobError::Unavailable).
    pub fn fail_next(&self, op: S3Op, n: u32) {
        if let Some(c) = lock(&self.control).get_mut(op.index()) {
            c.fail_next = n;
        }
    }

    /// Throttles the next `n` requests of kind `op` with
    /// [`BlobError::Throttled`](crate::error::BlobError::Throttled).
    pub fn throttle_next(&self, op: S3Op, n: u32) {
        if let Some(c) = lock(&self.control).get_mut(op.index()) {
            c.throttle_next = n;
        }
    }

    /// Lets the next `n` requests of kind `op` take effect and then answers
    /// them [`BlobError::Unavailable`], as when S3 commits a write but the
    /// response never reaches the client. A retried conditional create then
    /// finds its own object and gets [`CreateOutcome::AlreadyExists`].
    ///
    /// [`BlobError::Unavailable`]: crate::error::BlobError::Unavailable
    /// [`CreateOutcome::AlreadyExists`]: crate::store::CreateOutcome::AlreadyExists
    pub fn lose_response_next(&self, op: S3Op, n: u32) {
        if let Some(c) = lock(&self.control).get_mut(op.index()) {
            c.lose_next = n;
        }
    }

    /// Holds the next `n` requests of kind `op`, each at its own hold in
    /// the order they arrive, until the hold is released: a request is
    /// counted when it arrives and does nothing while held. A hold decides
    /// the request's end, so it overrides any fault or lost response already
    /// set for it; one never released fails after 60 s.
    pub fn hold_next(&self, op: S3Op, n: u32) -> Vec<Arc<Hold>> {
        self.holds.queue(op, n)
    }
}
