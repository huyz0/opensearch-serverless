//! A node leaving closes its own epochs (docs/specs/ebs-quorum-retire).
//! An epoch left open is closed by the next process of the node id, which
//! needs a seal quorum of its replicas: two of the own copy and two peers.
//! A node scaled in is drained and its disk released, and a peer drained
//! the same way releases its disk too, so a later process of the same
//! name could never seal it and would refuse every write. Closing at the
//! retire, while the own copy and the peers still answer, leaves nothing
//! for it to seal.

use super::QuorumLog;
use super::degraded::end_now;

/// Why a retiring log opens no epoch.
pub(super) const RETIRING: &str = "the node is retiring";

impl QuorumLog {
    /// Ends the log for a node leaving: no epoch opens from here on, the
    /// epoch `epoch` is ended when it is the one being written (the
    /// committer passes it only while no append is in flight), and every
    /// epoch this process ended is closed in the register, one seal and
    /// one register write an epoch. `None` ends nothing: an epoch being
    /// written stays open and is written on. Whether no epoch of this
    /// process is left open; a close that fails is left to the next
    /// process, as before. Makes no request when no epoch was opened.
    pub fn retire(&self, epoch: Option<u64>) -> bool {
        {
            let mut live = self.live();
            live.retiring = true;
            if live.terminal.is_some() {
                return false;
            }
            let current = live.epoch.as_ref().map(|e| e.epoch);
            if current.is_some() && current == epoch {
                end_now(self, &mut live, &[]);
            }
            if live.epoch.is_some() {
                return false;
            }
            if live.ended.is_empty() {
                return true;
            }
        }
        self.close_ended()
    }
}
