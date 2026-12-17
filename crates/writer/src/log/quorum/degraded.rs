//! Going back to three zones (docs/specs/ebs-zone-loss-writes Z4): once a
//! degraded epoch's lost zone has had live candidates again for
//! `roll_after`, the epoch is ended so the next open picks peers in two
//! other zones. A writer in use rolls after its next landed append; an
//! idle one has its epoch ended by the committer's upkeep, since an idle
//! degraded epoch is the one that cannot close if its one peer zone is
//! lost next.

use std::sync::atomic::Ordering;
use std::time::Instant;

use oss_cluster::log_ensemble::Ensembles;

use super::roll::ROLL_BOUND;
use super::stats::bump;
use super::{Live, QuorumLog, pick};

impl QuorumLog {
    /// The degraded epoch being written, once two other zones have had
    /// live candidates for `roll_after` (zero: never); `None` otherwise.
    /// Reads live leases only: no request.
    #[must_use]
    pub fn degraded_return_due(&self) -> Option<u64> {
        let roll_after = self.config().roll_after;
        let mut live = self.live();
        let Some(epoch) = live.epoch.as_ref() else {
            live.zones_back_since = None;
            return None;
        };
        let (number, replicas) = (epoch.epoch, epoch.replicas.clone());
        let back = !roll_after.is_zero()
            && live.terminal.is_none()
            && self.same_zone_peers(&replicas)
            && self.peers.own_zone().is_some_and(|zone| {
                pick::rank(&self.node, &zone, &self.peers.candidates()).len() >= 2
            });
        if !back {
            live.zones_back_since = None;
            return None;
        }
        let now = Instant::now();
        let since = *live.zones_back_since.get_or_insert(now);
        (now.saturating_duration_since(since) >= roll_after).then_some(number)
    }

    /// Asks that degraded epoch `epoch` roll after its next landed append,
    /// counted as a return to three zones.
    pub fn request_return(&self, epoch: u64) {
        let mut live = self.live();
        live.roll_held = Some(epoch);
        live.return_asked = Some(epoch);
    }

    /// Ends degraded epoch `epoch` now, with no append in flight (the
    /// committer's upkeep calls it only while it writes nothing and with
    /// its own lock held), then [`QuorumLog::close_ended`] closes it. Not
    /// at or past the roll bound of register epochs. Whether it ended.
    pub fn end_degraded(&self, epoch: u64) -> bool {
        let mut live = self.live();
        if live.terminal.is_some() || live.epoch.as_ref().is_none_or(|e| e.epoch != epoch) {
            return false;
        }
        if held(self, &live) >= ROLL_BOUND {
            bump(&self.counters.roll_skipped_bound);
            return false;
        }
        end_now(self, &mut live, &[&self.counters.degraded_returns])
    }

    /// Closes the epochs this process ended while none is open, as the next
    /// open would: one register read, then a seal and close an epoch. An
    /// ended degraded epoch left open could be sealed only from its one
    /// peer zone, so it is closed at once rather than at the next write.
    /// Nothing while an epoch is open (its open closed them) or the log
    /// has ended. Whether every ended epoch is closed now; a failure is
    /// left to the next open, which closes them first.
    pub fn close_ended(&self) -> bool {
        let mut live = self.live();
        if live.terminal.is_some() || live.epoch.is_some() || live.ended.is_empty() {
            return live.ended.is_empty();
        }
        let Ok(ensembles) = Ensembles::new(self.state.as_ref(), &self.base, &self.node) else {
            return false;
        };
        let read = match live.register.take() {
            Some(read) => read,
            None => match ensembles.read() {
                Ok(read) => read,
                Err(_) => return false,
            },
        };
        match self.close_earlier(&mut live, &ensembles, read) {
            Ok(read) => {
                live.register = Some(read);
                true
            }
            Err(_) => false,
        }
    }
}

/// Ends the epoch being written now, as a roll: no open backoff, the next
/// open choosing its set afresh. Counted as ended and in `counted`.
/// Whether there was one to end.
pub(super) fn end_now(
    log: &QuorumLog,
    live: &mut Live,
    counted: &[&std::sync::atomic::AtomicU64],
) -> bool {
    let Some(ended) = live.epoch.take() else {
        return false;
    };
    // ALLOC: one number an ended epoch, until the next open closes it.
    live.ended.push(ended.epoch);
    live.next_open = None;
    live.prepared = None;
    live.zones_back_since = None;
    log.counters.degraded.store(false, Ordering::Relaxed);
    bump(&log.counters.ended);
    for counter in counted {
        bump(counter);
    }
    true
}

/// Register epochs as last read, else the count the last open stored.
pub(super) fn held(log: &QuorumLog, live: &Live) -> u64 {
    live.register.as_ref().map_or_else(
        || {
            log.counters
                .epochs_held
                .load(std::sync::atomic::Ordering::Relaxed)
        },
        |read| u64::try_from(read.ensemble.epochs.len()).unwrap_or(u64::MAX),
    )
}
