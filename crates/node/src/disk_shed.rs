//! A holder past the high disk mark sheds idle held shards
//! (docs/specs/ebs-disk-shed), a few at a settings poll: while its disk,
//! measured afresh before each shed, is `high` or `flood` against the
//! stock watermarks, it gives up the shard that frees the most among those
//! no writer asked about for `serverless.copies.shed_idle_after_millis`.
//! It stops on the raw class, not the class with hysteresis, which waits
//! two reads to improve. No request is made: in hybrid mode the object
//! store keeps the shards. A shard kept on node disks is never shed here
//! (docs/specs/ebs-accept, EA-vi design S).

use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_format::DiskClass;
use oss_types::settings::Source;

use super::{Marks, Use, raw};
use crate::copies_setting::{SHED_IDLE_ENABLED, SHED_IDLE_MILLIS};

/// The most shards one tick sheds: a file a reader holds open frees no
/// room until closed, so re-measuring could otherwise shed for nothing.
pub const MAX_PER_TICK: usize = 16;

/// What the tick sheds from.
pub trait Shedding {
    /// The disk's use now.
    fn use_now(&self) -> Use;
    /// Sheds one shard idle for `idle` at `now`, counting from `since` a
    /// shard not answered since start; whether one was shed.
    fn shed_one(&self, idle: Duration, now: Instant, since: Instant) -> bool;
}

#[cfg(feature = "reader")]
impl Shedding for crate::local_copy::LocalCopies {
    fn use_now(&self) -> Use {
        self.disk_use()
    }

    fn shed_one(&self, idle: Duration, now: Instant, since: Instant) -> bool {
        Self::shed_one(self, idle, now, since).is_some()
    }
}

/// The idle window the register sets, or `None` when shedding is off.
/// A refused value reads as the setting's default.
#[must_use]
pub fn idle_after(source: &dyn Source) -> Option<Duration> {
    let on = SHED_IDLE_ENABLED
        .get(source)
        .unwrap_or_else(|_| SHED_IDLE_ENABLED.default());
    let millis = SHED_IDLE_MILLIS
        .get(source)
        .unwrap_or_else(|_| SHED_IDLE_MILLIS.default());
    on.then(|| Duration::from_millis(millis.unsigned_abs()))
}

/// Sheds at most once each `gap`, the settings poll: the tick that calls
/// it also runs on peer hints.
pub struct Shedder {
    since: Instant,
    gap: Duration,
    last: Mutex<Option<Instant>>,
}

impl Shedder {
    /// A shedder for a node started at `since`, acting at most once a `gap`.
    #[must_use]
    pub fn new(since: Instant, gap: Duration) -> Self {
        Self {
            since,
            gap,
            last: Mutex::new(None),
        }
    }

    /// Sheds while `copies`' raw class under `marks` is `high` or `flood`,
    /// at most [`MAX_PER_TICK`] shards, unless `idle` is `None` or the last
    /// time was within the gap. Returns the shards shed.
    pub fn tick(
        &self,
        copies: &dyn Shedding,
        marks: Marks,
        idle: Option<Duration>,
        now: Instant,
    ) -> usize {
        let Some(idle) = idle else {
            return 0;
        };
        {
            let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
            if last.is_some_and(|at| now.saturating_duration_since(at) < self.gap) {
                return 0;
            }
            *last = Some(now);
        }
        let mut shed = 0;
        while shed < MAX_PER_TICK
            && matches!(
                raw(copies.use_now(), marks),
                DiskClass::High | DiskClass::Flood
            )
            && copies.shed_one(idle, now, self.since)
        {
            shed = shed.saturating_add(1);
        }
        shed
    }
}

#[cfg(test)]
#[path = "disk_shed_tests.rs"]
mod tests;
