//! Rolling past a failing peer (docs/specs/ebs-quorum-roll): a peer that
//! stayed behind the landed entries for `roll_after` is replaced by ending
//! the epoch on purpose, once a new full set has answered, so new entries
//! go back to three copies. The next open closes the rolled epoch and
//! opens one on the prepared set.

use std::time::Instant;

use super::open::{MAX_ASKS, REFUSED_FOR};
use super::stats::bump;
use super::workers::{SLOTS, Slot};
use super::{Epoch, Live, QuorumConfig, QuorumLog, pick};

/// Register epochs at or past which a writer no longer rolls: the warning
/// count, short of the register's bound (a full register ends the log).
pub(super) const ROLL_BOUND: u64 = 48;
/// A rolled-away node is passed over for this many times `roll_after`.
const COOLDOWN_TIMES: u32 = 10;

/// Notes, after `ordinal` landed, how far behind each peer is. A peer
/// lacking it is watched from now, with this ordinal as its mark; once it
/// holds its mark it has caught up with what landed when the watch began
/// (a healthy peer answering a little after the faster one does at every
/// append) and the watch restarts from here. A peer that never reaches
/// its mark keeps the time the watch began. A slot whose thread still
/// holds a call of an earlier epoch (busy, nothing sent in this one) is
/// not watched: its peer has not been asked yet. Clears the idle
/// upkeep's missing times, so a peer gone before a busy spell is not
/// judged by that old time.
pub(super) fn note_behind(epoch: &mut Epoch, slots: &[Slot; SLOTS], ordinal: u64, now: Instant) {
    // An append saw every peer: the idle upkeep's missing times start over.
    epoch.missing = [None; SLOTS];
    for (i, slot) in slots.iter().enumerate().skip(1) {
        let Some(behind) = epoch.behind.get_mut(i) else {
            continue;
        };
        if slot.busy && slot.sent.is_none() {
            *behind = None;
            continue;
        }
        let holds = |n: u64| slot.through.is_some_and(|t| t >= n);
        match *behind {
            Some((_, mark)) if !holds(mark) => {}
            _ if holds(ordinal) => *behind = None,
            _ => *behind = Some((now, ordinal)),
        }
    }
}

impl QuorumLog {
    /// After a landed append: rolls the epoch when a peer has been behind
    /// for `roll_after` and a new full set answers. Whether it rolled (the
    /// epoch is then ended and the next open uses the prepared set).
    pub(super) fn maybe_roll(&self, live: &mut Live, config: &QuorumConfig, now: Instant) -> bool {
        if self.roll_held(live) {
            return true;
        }
        let roll_after = config.roll_after;
        if roll_after.is_zero() || live.terminal.is_some() {
            return false;
        }
        let Some(epoch) = live.epoch.as_ref() else {
            return false;
        };
        let Some(failing) = (1..SLOTS).find(|i| {
            epoch
                .behind
                .get(*i)
                .copied()
                .flatten()
                .is_some_and(|(at, _)| now.saturating_duration_since(at) >= roll_after)
        }) else {
            return false;
        };
        // No unknown-streak check is needed: an append landed, so every
        // entry below it is on the own copy and the peer that acked it.
        // At most one roll a roll_after after an open.
        if now.saturating_duration_since(epoch.opened_at) < roll_after {
            return false;
        }
        if live
            .roll_checked
            .is_some_and(|at| now.saturating_duration_since(at) < roll_after)
        {
            return false;
        }
        live.roll_checked = Some(now);
        // The register as last read (an open or a forget), else the count
        // the last open stored.
        let held = live.register.as_ref().map_or_else(
            || {
                self.counters
                    .epochs_held
                    .load(std::sync::atomic::Ordering::Relaxed)
            },
            |read| u64::try_from(read.ensemble.epochs.len()).unwrap_or(u64::MAX),
        );
        if held >= ROLL_BOUND {
            bump(&self.counters.roll_skipped_bound);
            return false;
        }
        let Some(set) = self.prepare(live, failing, config, now) else {
            bump(&self.counters.roll_skipped_no_set);
            return false;
        };
        let Some(epoch) = live.epoch.take() else {
            return false;
        };
        if let Some((node, _)) = epoch.replicas.get(failing) {
            // ALLOC: one entry a roll, dropped after the cooldown.
            live.rolled_from.push((node.clone(), now));
        }
        // ALLOC: one number an ended epoch, until the next open closes it.
        live.ended.push(epoch.epoch);
        live.prepared = Some((now, set));
        // A roll is not a failure: the next open goes at once.
        live.next_open = None;
        bump(&self.counters.ended);
        bump(&self.counters.rolled);
        true
    }

    /// Asks that epoch `epoch`, whose trim point holds too many bytes, be
    /// rolled after its next landed append; nothing once it is no longer
    /// written.
    pub fn request_roll(&self, epoch: u64) {
        self.live().roll_held = Some(epoch);
    }

    /// Rolls the epoch being written when a roll was asked for it: ended,
    /// the next open choosing its set afresh. Not at or past
    /// [`ROLL_BOUND`] register epochs. Whether it rolled.
    fn roll_held(&self, live: &mut Live) -> bool {
        let Some(asked) = live.roll_held.take() else {
            return false;
        };
        if live.terminal.is_some() || live.epoch.as_ref().is_none_or(|e| e.epoch != asked) {
            return false;
        }
        let held = live.register.as_ref().map_or_else(
            || {
                self.counters
                    .epochs_held
                    .load(std::sync::atomic::Ordering::Relaxed)
            },
            |read| u64::try_from(read.ensemble.epochs.len()).unwrap_or(u64::MAX),
        );
        if held >= ROLL_BOUND {
            bump(&self.counters.roll_skipped_bound);
            return false;
        }
        let Some(epoch) = live.epoch.take() else {
            return false;
        };
        // ALLOC: one number an ended epoch, until the next open closes it.
        live.ended.push(epoch.epoch);
        live.next_open = None;
        bump(&self.counters.ended);
        if live.return_asked.take() == Some(asked) {
            bump(&self.counters.degraded_returns);
        } else if live.reopen_asked.take() == Some(asked) {
            bump(&self.counters.rolled);
            bump(&self.counters.rolled_reopen);
        } else {
            bump(&self.counters.rolled_held);
        }
        true
    }

    /// The set a roll prepared, while it is younger than `roll_after` and
    /// each of its peers is still a live candidate; a stale one is dropped
    /// and the open chooses again.
    pub(super) fn prepared(&self, live: &mut Live) -> Option<[(String, [u8; 16]); SLOTS]> {
        let (at, set) = live.prepared.as_ref()?;
        let fresh = at.elapsed() < self.config().roll_after;
        let candidates = self.peers.candidates();
        let live_peers = set
            .iter()
            .skip(1)
            .all(|(node, _)| candidates.iter().any(|c| c.node_id == *node));
        if fresh && live_peers {
            // ALLOC: three node ids, an open after a roll.
            return Some(set.clone());
        }
        live.prepared = None;
        None
    }

    /// A new set for the epoch's replicas: the own copy and the remaining
    /// peer where they are, and in the failing peer's place a live
    /// candidate in a zone other than the writer's and the remaining
    /// peer's that answers its incarnation; with `degraded_zones` on and
    /// none answering there, one in the remaining peer's zone. Nodes rolled away from lately
    /// are passed over unless no other answers; the failing peer never
    /// comes back. None also when the remaining peer is no longer a live
    /// candidate or the own zone is unknown. The incarnation calls run
    /// under the log's lock, so they stop at [`MAX_ASKS`] or once the ack
    /// timeout has passed; one call in flight can still run to its
    /// transport timeout, as in an open.
    pub(super) fn prepare(
        &self,
        live: &mut Live,
        failing: usize,
        config: &QuorumConfig,
        now: Instant,
    ) -> Option<[(String, [u8; 16]); SLOTS]> {
        let cooldown = config.roll_after.saturating_mul(COOLDOWN_TIMES);
        live.rolled_from
            .retain(|(_, at)| now.saturating_duration_since(*at) < cooldown);
        live.refused
            .retain(|(_, at)| now.saturating_duration_since(*at) < REFUSED_FOR);
        let epoch = live.epoch.as_ref()?;
        // ALLOC: three node ids, a roll check at most once a roll_after.
        let replicas = epoch.replicas.clone();
        let failing_node = &replicas.get(failing)?.0;
        let remaining = (1..SLOTS).find(|i| *i != failing)?;
        let remaining_node = &replicas.get(remaining)?.0;
        // ALLOC: one zone name, a roll check at most once a roll_after.
        let own_zone = self.peers.own_zone()?;
        // ALLOC: the live candidates, a roll check at most once a roll_after.
        let candidates = self.peers.candidates();
        // The remaining peer must still be live, and its zone known.
        let remaining_zone = candidates
            .iter()
            .find(|c| c.node_id == *remaining_node)?
            .zone
            .as_str();
        let ranked = pick::rank(&self.node, &own_zone, &candidates);
        let mut asks = 0usize;
        // The first pass asks the others, the second the nodes rolled away
        // from lately; with degraded zones on, a last pass takes a node in
        // the remaining peer's zone when no third zone answered
        // (docs/specs/ebs-zone-loss-writes Z2).
        let passes: &[(bool, bool)] = if config.degraded_zones {
            &[(true, false), (false, false), (false, true)]
        } else {
            &[(true, false), (false, false)]
        };
        for &(avoid_recent, same_zone) in passes {
            for candidate in ranked.iter().flatten() {
                let node = &candidate.node_id;
                if (candidate.zone == remaining_zone) != same_zone
                    || node == failing_node
                    || node == remaining_node
                    || live.refused.iter().any(|(n, _)| n == node)
                {
                    continue;
                }
                let recent = live.rolled_from.iter().any(|(n, _)| n == node);
                if !same_zone && recent == avoid_recent {
                    continue;
                }
                if asks >= MAX_ASKS || now.elapsed() >= config.ack_timeout {
                    return None;
                }
                asks = asks.saturating_add(1);
                match self.link.incarnation(node) {
                    Ok(incarnation) => {
                        // ALLOC: three node ids, once a roll.
                        let mut set = replicas.clone();
                        if let Some(slot) = set.get_mut(failing) {
                            *slot = (node.clone(), incarnation);
                        }
                        if same_zone {
                            bump(&self.counters.degraded_rolls);
                        }
                        return Some(set);
                    }
                    // ALLOC: one entry a refusing peer, dropped after a minute.
                    Err(_) => live.refused.push((node.clone(), now)),
                }
            }
        }
        None
    }
}
