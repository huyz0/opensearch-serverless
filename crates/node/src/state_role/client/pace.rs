//! How a client paces its asks: the pause between hops, and how long a
//! call waits for the pool.

use std::thread;
use std::time::{Duration, Instant};

use super::Group;

// Halfway from now to `deadline`: how long a call waits for the pool, so a
// group 1 that does not answer leaves the rest to the roster.
pub(super) fn half_left(deadline: Instant) -> Instant {
    let now = Instant::now();
    now.checked_add(
        deadline
            .saturating_duration_since(now)
            .checked_div(2)
            .unwrap_or_default(),
    )
    .unwrap_or(deadline)
}

/// The longest pause after a `NotLeader`: a group electing has a leader
/// within a few heartbeats, and a longer sleep would miss it.
pub(super) const NOT_LEADER_PAUSE: Duration = Duration::from_millis(160);

/// The longest pause after a member that could not be reached: once any
/// member answered this call the group is up or electing, and no longer
/// than after a `NotLeader`; before, the backoff's own.
pub(super) fn most(heard: bool) -> Duration {
    if heard {
        NOT_LEADER_PAUSE
    } else {
        Duration::MAX
    }
}

impl Group {
    /// Sleeps before the next hop; returns how long.
    pub(super) fn pause(&self, hop: usize, deadline: Instant, most: Duration) -> Duration {
        let shift = u32::try_from(hop.min(5)).unwrap_or(5);
        let base = self
            .settings
            .backoff
            .saturating_mul(1u32.wrapping_shl(shift));
        // Up to half again, so callers do not move in step.
        let jitter = oss_blob::register::initial_generation().map_or(0, |r| r % 512);
        let extra = base
            .saturating_mul(u32::try_from(jitter).unwrap_or(0))
            .checked_div(1_024)
            .unwrap_or_default();
        let pause = base
            .saturating_add(extra)
            .min(most)
            .min(deadline.saturating_duration_since(Instant::now()));
        thread::sleep(pause);
        pause
    }
}
