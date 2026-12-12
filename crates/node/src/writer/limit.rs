//! The write limiter's place in the writer role: admitting a group before
//! anything is applied, and telling the limiter how the log append went.

use std::sync::{Arc, Mutex};

use oss_writer::admission::{Permit, WriteLimiter};
use oss_writer::bulk::IndexInfo;
use oss_writer::index::Written;

use super::slot::ShardSlot;
use super::{Failure, WriterRole, lock};

impl WriterRole {
    /// Limits the writes this role lets wait on the log with `limiter`.
    /// False when one is set already.
    pub fn set_write_limiter(&self, limiter: WriteLimiter) -> bool {
        self.limiter.set(limiter).is_ok()
    }

    /// What a refused write is told to wait, in seconds; none when the role
    /// has no limiter.
    pub fn retry_after_secs(&self) -> Option<u64> {
        let limiter = self
            .limiter
            .get()
            .map(|limiter| limiter.retry_after(self.limiter_now()));
        match (limiter, self.gate_retry_secs()) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }

    /// Nanoseconds since this role started: the limiter's clock.
    pub(super) fn limiter_now(&self) -> u64 {
        u64::try_from(self.epoch.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }

    /// [`Self::admit_group`] for a group of `items` to `slot`, shard
    /// `shard` of `index`, after the unpublished bound: a shard on node
    /// disks holding records unpublished past it is refused 429 alone.
    pub(super) fn admit_shard_group(
        &self,
        slot: &Arc<Mutex<ShardSlot>>,
        (index, shard): (&IndexInfo, u32),
        items: usize,
    ) -> Result<Option<Permit>, Vec<Result<Written, Failure>>> {
        let ebs = lock(slot).ebs();
        // ALLOC: one key a group to a shard on node disks.
        let key = ebs.then(|| (index.uuid.clone(), shard));
        if let Some(reason) = key.and_then(|k| self.unpublished_refusal(&k)) {
            return Err((0..items)
                // ALLOC: one outcome and one message an item of a refused group.
                .map(|_| Err(Failure::Throttled(reason.clone())))
                .collect());
        }
        self.admit_group(&index.name, items)
    }

    /// A slot for a group of `items`, or the outcomes of a group refused:
    /// each item fails with the limiter's reason, nothing applied or logged.
    /// A shard that was asleep is woken and admitted again, so that write
    /// counts twice while it wakes.
    pub(super) fn admit_group(
        &self,
        index: &str,
        items: usize,
    ) -> Result<Option<Permit>, Vec<Result<Written, Failure>>> {
        if let Err(reason) = self.gate_write(index, items) {
            return Err((0..items)
                // ALLOC: one outcome and one message an item of a refused group.
                .map(|_| Err(Failure::Throttled(reason.clone())))
                .collect());
        }
        let Some(limiter) = self.limiter.get() else {
            return Ok(None);
        };
        limiter.admit(self.limiter_now()).map(Some).map_err(|t| {
            (0..items)
                // ALLOC: one outcome and one message an item of a refused group.
                .map(|_| Err(Failure::Throttled(t.reason.clone())))
                .collect()
        })
    }

    /// How many more groups the limiter has room to admit now; none when
    /// the role has no limiter.
    pub(super) fn admission_room(&self) -> Option<usize> {
        self.limiter.get().map(|l| {
            let stats = l.stats();
            stats.limit.saturating_sub(stats.in_flight)
        })
    }

    /// How the log committer under this role forms its windows.
    pub fn log_config(&self) -> oss_writer::log::CommitterConfig {
        self.committer.s3().config()
    }

    /// Tells the limiter a log append begun at `began` landed or failed.
    pub(super) fn appended(&self, began: u64, landed: bool) {
        if let Some(limiter) = self.limiter.get() {
            let now = self.limiter_now();
            limiter.on_append(now, now.saturating_sub(began), landed);
        }
    }
}

/// `n` outcomes, each refused as unavailable for `reason`.
pub(super) fn unavailable(n: usize, reason: impl Fn() -> String) -> Vec<Result<Written, Failure>> {
    // ALLOC: one outcome an item of the group.
    (0..n)
        .map(|_| Err(Failure::Unavailable(reason())))
        .collect()
}

/// Milliseconds since the epoch, zero before it.
pub(crate) fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}
