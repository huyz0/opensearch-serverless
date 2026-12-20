//! The guard that closes a driver's queues however it ends.

use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};
use std::thread;

use oss_state::Reply;

use super::Shared;

// However the driver ends, a panic included: the queues close, whatever
// waits is turned away, and a panic counts as a failure so the node starts
// the group again.
pub(super) struct Exit(pub(super) Arc<Shared>);

impl Drop for Exit {
    fn drop(&mut self) {
        if thread::panicking() {
            self.0.failed.store(true, Ordering::SeqCst);
        }
        let rest = {
            let mut q = self.0.queues.lock().unwrap_or_else(PoisonError::into_inner);
            q.closed = true;
            q.peers.clear();
            q.peer_bytes = 0;
            q.call_bytes = 0;
            super::export::refuse(std::mem::take(&mut q.exports));
            std::mem::take(&mut q.calls)
        };
        for call in rest {
            call.slot.put(Reply::NotLeader(None));
        }
    }
}
