//! How old a node's last read of the slot map may be before it creates and
//! deletes nothing (spec `docs/specs/serverless-clusters`, AC-47). A move's
//! tool writes a new epoch and then waits this bound and a margin: past it,
//! a node either read the new epoch or refuses, so the names the source
//! lists after the wait are final without listing them again at the freeze.
//! Only a node whose last good read held a map is fenced: one cluster alone
//! never moves a slot.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use oss_meta::{CreateCheck, MetaError};
use oss_types::settings::{IntSetting, Scope, Setting};

use super::clusters_live::{LiveClusters, is_local};

/// Every setting this module defines, for the node's registry.
pub(crate) static SETTINGS: &[&Setting] = &[MAP_MAX_AGE.setting()];

/// `serverless.clusters.map_max_age_seconds`: past it since its last read
/// of the cluster settings register that answered, a node of several
/// clusters refuses creates, changes and deletes of names the map places,
/// `503` to be retried.
pub(crate) const MAP_MAX_AGE: IntSetting = IntSetting::new(
    "serverless.clusters.map_max_age_seconds",
    30,
    5,
    3_600,
    Scope::Node,
    "Seconds since a node last sent a read of the cluster settings register that answered after which, while this cluster is one of several serverless clusters, it refuses to create, change or delete indices, aliases and data streams the slot map places (503, retried); never less than twice the settings poll and 5 s. A slot move waits this long and a margin after each map it writes, so every node either read it or refuses. Not lowered while a slot moves.",
)
.dynamic();

/// When the register last answered, against a clock that only goes on.
#[derive(Debug)]
pub(crate) struct MapAge {
    start: Instant,
    /// Milliseconds from `start` to the last answer, plus one; 0 for none.
    read_ms: AtomicU64,
    max_ms: AtomicU64,
    /// The least bound: twice the settings poll and a margin, so a node
    /// polling on time is never fenced between polls.
    floor_ms: AtomicU64,
    /// Milliseconds the clock is moved on by, only ever by tests.
    ahead_ms: AtomicU64,
}

impl Default for MapAge {
    fn default() -> Self {
        Self {
            start: Instant::now(),
            read_ms: AtomicU64::new(0),
            max_ms: AtomicU64::new(seconds_ms(MAP_MAX_AGE.default())),
            floor_ms: AtomicU64::new(0),
            ahead_ms: AtomicU64::new(0),
        }
    }
}

/// Added to twice the poll for the bound's floor.
const POLL_MARGIN_MS: u64 = 5_000;

fn seconds_ms(seconds: i32) -> u64 {
    u64::try_from(seconds).unwrap_or(0).saturating_mul(1_000)
}

impl MapAge {
    /// A read sent at `sent` answered: the node knows the register as it
    /// stood then, not when the answer came.
    pub(crate) fn read_at(&self, sent: Instant) {
        let at = u64::try_from(sent.saturating_duration_since(self.start).as_millis())
            .unwrap_or(u64::MAX)
            .saturating_add(1);
        self.read_ms.fetch_max(at, Ordering::AcqRel);
    }

    /// A read answered now, on the clock tests move on.
    #[cfg(test)]
    pub(crate) fn read_now(&self) {
        let at = self.elapsed_ms().saturating_add(1);
        self.read_ms.fetch_max(at, Ordering::AcqRel);
    }

    /// The node polls the register every `poll_ms`.
    pub(crate) fn set_poll_ms(&self, poll_ms: u64) {
        let floor = poll_ms.saturating_mul(2).saturating_add(POLL_MARGIN_MS);
        self.floor_ms.store(floor, Ordering::Relaxed);
    }

    /// The bound, from the setting's value.
    pub(crate) fn set_max_seconds(&self, seconds: i32) {
        self.max_ms.store(seconds_ms(seconds), Ordering::Relaxed);
    }

    /// The bound in milliseconds, never below the poll's floor.
    pub(crate) fn max_ms(&self) -> u64 {
        self.max_ms
            .load(Ordering::Relaxed)
            .max(self.floor_ms.load(Ordering::Relaxed))
    }

    /// Milliseconds since the last answer when past the bound, else `None`;
    /// a register never answered is not this check's to judge.
    pub(crate) fn stale_ms(&self) -> Option<u64> {
        let read = self.read_ms.load(Ordering::Acquire);
        if read == 0 {
            return None;
        }
        let age = self.elapsed_ms().saturating_add(1).saturating_sub(read);
        (age > self.max_ms()).then_some(age)
    }

    fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.start.elapsed().as_millis())
            .unwrap_or(u64::MAX)
            .saturating_add(self.ahead_ms.load(Ordering::Relaxed))
    }

    /// Moves the clock on by `ms`, for tests.
    #[cfg(test)]
    pub(crate) fn age_by(&self, ms: u64) {
        self.ahead_ms.fetch_add(ms, Ordering::Relaxed);
    }
}

/// The refusal of `name`'s create or delete by a node whose map is `age_ms`
/// old.
pub(crate) fn stale_reason(name: &str, doing: &str, age_ms: u64) -> String {
    // ALLOC: error path; one message.
    format!(
        "[{name}] is not {doing}: this node last read the slot map {age_ms} ms ago, past [{}]; retry",
        MAP_MAX_AGE.key()
    )
}

/// The check a node's catalog asks before it changes or deletes a name.
pub(crate) struct FrozenCheck {
    live: Arc<LiveClusters>,
}

impl FrozenCheck {
    /// The check of the map `live` follows.
    pub(crate) fn new(live: Arc<LiveClusters>) -> Self {
        Self { live }
    }
}

impl CreateCheck for FrozenCheck {
    fn check(&self, name: &str) -> Result<(), MetaError> {
        self.live.fresh(name, "changed")?;
        if !self.live.frozen_away(name) {
            return Ok(());
        }
        Err(MetaError::Refused {
            status: 503,
            kind: crate::writer::migrate::moving::FROZEN,
            // ALLOC: error path; one message.
            reason: format!(
                "[{name}] is frozen for a move to another cluster; {}",
                oss_meta::UNTIL_MOVED
            ),
        })
    }
    // A delete is refused from the move's start, not its freeze: a name the
    // target follows must still be there to seal and land, or the target
    // would serve an index deleted here.
    fn check_delete(&self, name: &str) -> Result<(), MetaError> {
        self.check(name)?;
        // Before the settings register first answers, a map may move it.
        let unread = !self.live.is_answered() && !is_local(name);
        if !unread && !self.live.moving_away(name) {
            return Ok(());
        }
        let why = if unread {
            "is not deleted before this node reads its slot map"
        } else {
            "moves to another cluster and is not deleted meanwhile"
        };
        Err(MetaError::Refused {
            status: 503,
            kind: crate::writer::migrate::moving::FROZEN,
            // ALLOC: error path; one message.
            reason: format!("[{name}] {why}; {}", oss_meta::UNTIL_MOVED),
        })
    }
    fn moves(&self) -> bool {
        // Before the settings register first answers, a map may be set.
        !self.live.is_answered() || self.live.routing().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_map_read_long_ago_is_stale_and_one_never_read_is_not_judged() {
        let age = MapAge::default();
        assert_eq!(age.stale_ms(), None, "never read");
        let sent = Instant::now();
        age.read_at(sent);
        assert_eq!(age.stale_ms(), None, "just read");
        age.set_max_seconds(5);
        age.age_by(6_000);
        assert!(age.stale_ms().is_some_and(|ms| ms >= 6_000));
        // A read sent back then that answers only now lifts nothing: the
        // node knows the register as it stood when the read was sent.
        age.read_at(sent);
        assert!(age.stale_ms().is_some());
        age.read_now();
        assert_eq!(age.stale_ms(), None, "read again");
        // A slow poll raises the bound to twice it and a margin.
        age.set_poll_ms(10_000);
        assert_eq!(age.max_ms(), 25_000);
        age.set_max_seconds(60);
        assert_eq!(age.max_ms(), 60_000);
        assert!(stale_reason("x", "created", 7).contains(MAP_MAX_AGE.key()));
    }
}
