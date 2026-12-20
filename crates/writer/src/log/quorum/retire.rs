//! A node leaving closes its own epochs (docs/specs/ebs-quorum-retire).
//! An epoch left open is closed by the next process of the node id, which
//! needs a seal quorum of its replicas: two of the own copy and two peers.
//! A node scaled in is drained and its disk released, and a peer drained
//! the same way releases its disk too, so a later process of the same
//! name could never seal it and would refuse every write. Closing at the
//! retire, while the own copy and the peers still answer, leaves nothing
//! for it to seal.

use std::time::Duration;

use super::QuorumLog;
use super::degraded::end_now;

/// Why a retiring log opens no epoch.
pub(super) const RETIRING: &str = "the node is retiring";

impl QuorumLog {
    /// [`QuorumLog::begin_retire`], then [`QuorumLog::finish_retire`]
    /// within the configured seal timeout.
    pub fn retire(&self, epoch: Option<u64>) -> bool {
        self.begin_retire(epoch) && self.finish_retire(self.config().seal_timeout)
    }

    /// Ends the log for a node leaving: no epoch opens from here on, and
    /// the epoch `epoch` is ended when it is the one being written (the
    /// committer passes it under its own lock, only while no window is
    /// queued or being written). `None` ends nothing: an epoch being
    /// written stays open. Whether no epoch is being written now; false
    /// too once the log has ended (a deposed process closes nothing).
    pub fn begin_retire(&self, epoch: Option<u64>) -> bool {
        let mut live = self.live();
        live.retiring = true;
        if live.terminal.is_some() {
            return false;
        }
        let current = live.epoch.as_ref().map(|e| e.epoch);
        if current.is_some() && current == epoch {
            end_now(self, &mut live, &[]);
        }
        live.epoch.is_none()
    }

    /// Closes every epoch this process ended, one seal and one register
    /// write an epoch, each seal waiting at most `within` (and at most the
    /// configured seal timeout); nothing when `within` is zero. Whether
    /// none is left unclosed; a close that fails is left to the next
    /// process, as before. Makes no request when none was ended.
    pub fn finish_retire(&self, within: Duration) -> bool {
        if self.live().ended.is_empty() {
            return true;
        }
        if within.is_zero() {
            return false;
        }
        let config = self.config();
        if within < config.seal_timeout {
            self.set_config(super::QuorumConfig {
                seal_timeout: within,
                ..config
            });
        }
        self.close_ended()
    }
}
