//! A writer role stopping: every held shard is published, put to sleep and
//! its head given back, so the next node takes it without waiting for this
//! node's lease.

use super::{HibernatePass, WriterRole, now_millis};

/// Passes in a row that change nothing before a busy shard is left held (it is
/// pinned, not racing).
const SETTLE_PASSES: u32 = 10;

/// How long a retire waits between two passes over the shards left busy.
const SETTLE_PAUSE_MILLIS: u64 = 20;

impl WriterRole {
    /// Whether the node was told to stop.
    pub fn retiring(&self) -> bool {
        self.hibernation
            .retiring
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Publishes every shard that owes a commit, puts each held shard to
    /// sleep (an idle time of 0) and gives back the heads, passes repeated
    /// until no record is left, and all of it stopping at `deadline_millis`
    /// of the wall clock. The answer sums the passes: shards slept, heads
    /// given back, shards busy (written to meanwhile, pinned, or whose head
    /// had moved: left held), the shards whose publish failed (left held,
    /// their head kept), and the shards not reached before the deadline.
    pub fn retire(&self, now: u64, deadline_millis: u64) -> HibernatePass {
        self.hibernation
            .retiring
            .store(true, std::sync::atomic::Ordering::Release);
        let mut total = self.hibernate_idle_until(0, now, deadline_millis);
        // A write that reached a shard between its publish and its sleep
        // leaves it busy; peers have stopped sending, so the writes still
        // arriving are the last ones and the shard is quiet a moment later.
        let mut unchanged = 0;
        while total.busy > 0 && unchanged < SETTLE_PASSES && now_millis() < deadline_millis {
            std::thread::sleep(std::time::Duration::from_millis(SETTLE_PAUSE_MILLIS));
            let again = self.hibernate_idle_until(0, now, deadline_millis);
            unchanged = if again.hibernated == 0 && again.busy == total.busy {
                unchanged.saturating_add(1)
            } else {
                0
            };
            total.hibernated = total.hibernated.saturating_add(again.hibernated);
            // The last pass names the shards still failing; an earlier one may have mended.
            total.failed = again.failed;
            total.unfinished = again.unfinished;
            total.busy = again.busy;
        }
        loop {
            let before = self.hibernated();
            if before == 0 {
                return total;
            }
            if now_millis() >= deadline_millis {
                total.unfinished = total.unfinished.saturating_add(before);
                return total;
            }
            let given = self.give_back_until(0, now, deadline_millis);
            // A pass takes the record of every shard it examines, given back
            // or not, so the set shrinks and the loop ends.
            let examined = before.saturating_sub(self.hibernated());
            if now_millis() >= deadline_millis {
                total.given_back = total.given_back.saturating_add(given);
                total.busy = total.busy.saturating_add(examined.saturating_sub(given));
                total.unfinished = total.unfinished.saturating_add(self.hibernated());
                return total;
            }
            total.given_back = total.given_back.saturating_add(given);
            total.busy = total.busy.saturating_add(examined.saturating_sub(given));
            if examined == 0 {
                return total;
            }
        }
    }
}
