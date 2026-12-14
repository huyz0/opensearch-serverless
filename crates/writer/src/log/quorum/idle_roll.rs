//! Rolling an idle epoch past a failing peer (docs/specs/ebs-quorum-roll
//! R-c): a roll on the append path needs an append, so an idle writer's
//! open epoch keeps a peer that is gone. If the writer's zone is then lost
//! too, a successor cannot seal that open epoch. The committer's upkeep
//! asks here instead: a peer whose node has been missing from the live
//! candidates for `roll_after`, or that stayed short of its watch's mark
//! for `roll_after`, is replaced the way an append's roll replaces it,
//! and the epoch is ended and closed at once.

use std::sync::atomic::Ordering;
use std::time::Instant;

use super::QuorumLog;
use super::degraded::held;
use super::roll::ROLL_BOUND;
use super::stats::bump;
use super::workers::SLOTS;

impl QuorumLog {
    /// The epoch being written, once one of its peers has failed for
    /// `roll_after` and a replacement answered its incarnation call: the
    /// set is kept for the next open, as an append's roll keeps it. Reads
    /// the live leases and the peer slots, no request until a peer has
    /// failed; then at most the incarnation calls of a roll, under the
    /// log's lock (the committer calls it only while it writes nothing).
    /// `None` when nothing failed, a gate holds or no set answered
    /// (`roll_skipped_no_set` counts once a `roll_after`).
    #[must_use]
    pub fn idle_roll_ready(&self) -> Option<u64> {
        let config = self.config();
        let roll_after = config.roll_after;
        let now = Instant::now();
        let mut live = self.live();
        if roll_after.is_zero() || live.terminal.is_some() {
            return None;
        }
        // ALLOC: the live candidates, once an upkeep tick while an epoch is open.
        let candidates = self.peers.candidates();
        let shared = &self.workers.shared;
        let slots = shared.lock();
        let epoch = live.epoch.as_mut()?;
        let mut failing = None;
        for i in 1..SLOTS {
            let listed = epoch
                .replicas
                .get(i)
                .is_some_and(|(node, _)| candidates.iter().any(|c| c.node_id == *node));
            let Some(missing) = epoch.missing.get_mut(i) else {
                continue;
            };
            if listed {
                *missing = None;
            } else {
                missing.get_or_insert(now);
            }
            let gone = missing.is_some_and(|at| now.saturating_duration_since(at) >= roll_after);
            // A watch only fails while the slot still lacks its mark: a
            // peer that caught up after the last append is healthy.
            let short = epoch
                .behind
                .get(i)
                .copied()
                .flatten()
                .is_some_and(|(at, mark)| {
                    now.saturating_duration_since(at) >= roll_after
                        && slots
                            .get(i)
                            .is_none_or(|s| s.lost || s.through.is_none_or(|t| t < mark))
                });
            // A gone peer is replaced before a short one: the replacement
            // needs the other peer live.
            match (gone, short, failing) {
                (true, _, Some((_, false)) | None) => failing = Some((i, true)),
                (false, true, None) => failing = Some((i, false)),
                _ => {}
            }
        }
        drop(slots);
        let (failing, _) = failing?;
        let number = epoch.epoch;
        if now.saturating_duration_since(epoch.opened_at) < roll_after {
            return None;
        }
        if live
            .roll_checked
            .is_some_and(|at| now.saturating_duration_since(at) < roll_after)
        {
            return None;
        }
        live.roll_checked = Some(now);
        if held(self, &live) >= ROLL_BOUND {
            bump(&self.counters.roll_skipped_bound);
            return None;
        }
        let Some(set) = self.prepare(&mut live, failing, &config, now) else {
            bump(&self.counters.roll_skipped_no_set);
            return None;
        };
        // ALLOC: one node id and one entry a roll, dropped after the cooldown.
        let gone = live
            .epoch
            .as_ref()
            .and_then(|e| e.replicas.get(failing))
            .map(|(node, _)| node.clone());
        if let Some(node) = gone {
            live.rolled_from.push((node, now));
        }
        live.prepared = Some((now, set));
        Some(number)
    }

    /// Ends epoch `epoch` as a roll after [`QuorumLog::idle_roll_ready`]
    /// answered it, with no append in flight (the committer calls it only
    /// while it writes nothing and with its own lock held), then
    /// [`QuorumLog::close_ended`] closes it. Whether it ended.
    pub fn end_idle(&self, epoch: u64) -> bool {
        let mut live = self.live();
        if live.terminal.is_some()
            || live.prepared.is_none()
            || live.epoch.as_ref().is_none_or(|e| e.epoch != epoch)
        {
            return false;
        }
        let Some(ended) = live.epoch.take() else {
            return false;
        };
        // ALLOC: one number an ended epoch, until the next open closes it.
        live.ended.push(ended.epoch);
        live.next_open = None;
        live.zones_back_since = None;
        self.counters.degraded.store(false, Ordering::Relaxed);
        bump(&self.counters.ended);
        bump(&self.counters.rolled);
        bump(&self.counters.rolled_idle);
        true
    }
}
