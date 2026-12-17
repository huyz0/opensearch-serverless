//! Ending the epoch being written so a shard of this process can reopen
//! from its own log (docs/specs/ebs-own-reopen): once closed, its entries
//! are read as a successor reads them, up to where the close cut it, and
//! nothing this process still appends to is read unsealed.

use std::time::{Duration, Instant};

use super::QuorumLog;
use super::degraded::{end_now, held};
use super::roll::ROLL_BOUND;
use super::stats::bump;

/// The least wait before a failed close for a reopen is tried again.
const MIN_CLOSE_WAIT: Duration = Duration::from_secs(1);

impl QuorumLog {
    /// Ends epoch `epoch` as a roll, with no append in flight (the
    /// committer calls it only while it writes nothing and with its own
    /// lock held), then [`QuorumLog::close_for_reopen`] closes it: no open
    /// backoff, so the node's other shards write on in the next epoch. Not
    /// once the log has ended, for another epoch than the one being
    /// written, or at or past the roll bound of register epochs. Whether
    /// it ended.
    pub fn end_for_reopen(&self, epoch: u64) -> bool {
        let mut live = self.live();
        if live.terminal.is_some() || live.epoch.as_ref().is_none_or(|e| e.epoch != epoch) {
            return false;
        }
        if held(self, &live) >= ROLL_BOUND {
            bump(&self.counters.roll_skipped_bound);
            return false;
        }
        end_now(
            self,
            &mut live,
            &[&self.counters.rolled, &self.counters.rolled_reopen],
        )
    }

    /// Asks that epoch `epoch` roll after its next landed append, for a
    /// reopen that found the writer busy: the next try finds it ended.
    pub fn request_reopen_roll(&self, epoch: u64) {
        let mut live = self.live();
        live.roll_held = Some(epoch);
        live.reopen_asked = Some(epoch);
    }

    /// [`QuorumLog::close_ended`], for a reopen: after one failed, not
    /// tried again for the open backoff (at least a second), so a client
    /// retrying its writes makes no register request meanwhile. Whether
    /// every ended epoch is closed now.
    pub fn close_for_reopen(&self) -> bool {
        let now = Instant::now();
        if self
            .live()
            .reopen_close_after
            .is_some_and(|after| now < after)
        {
            return false;
        }
        let closed = self.close_ended();
        let wait = self.config().open_backoff.max(MIN_CLOSE_WAIT);
        self.live().reopen_close_after = if closed { None } else { now.checked_add(wait) };
        closed
    }
}
