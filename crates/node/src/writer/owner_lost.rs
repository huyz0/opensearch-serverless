//! A group whose owner could not be reached before anything was sent waits
//! for the shard's next owner (docs/specs/zone-loss-takeover Z2): it is
//! placed again on this node's view, with backoff, for at most
//! `serverless.write.owner_lost_wait_millis`, instead of answering 503 at
//! once while a dead owner's lease is revoked and its shard taken over.
//!
//! Only a forward that sent nothing is placed again, so no write applies
//! twice: a refused connect, a connect or handshake that timed out, or no
//! live lease for the owner, for every item of the group. A timeout or reset after the
//! request may have been sent answers as before. Placing again reads this
//! node's lease view, no S3 request; the shard head is read only when the
//! view names this node or an owner whose lease is gone, by the takeover
//! that would have run anyway, and at most [`MAX_HEAD_READS`] times a held
//! group. The wait bounds the time between placements; a placement itself
//! may take up to one forward's timeout. Only a group whose owner's lease is
//! gone is placed again without a slot (at once, once, as before); a refused
//! or unreached owner is asked again only by a held group.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use oss_types::settings::{LongSetting, Scope, Setting, Source};
use oss_writer::bulk::{IndexInfo, ItemResult, Owner, Planned};

use super::WriterRole;

/// `serverless.write.owner_lost_wait_millis`: how long a write group whose
/// owner could not be reached waits for the shard's next owner. Default
/// 5000; 0 answers at once.
pub const OWNER_LOST_WAIT: LongSetting = LongSetting::new(
    "serverless.write.owner_lost_wait_millis",
    5_000,
    0,
    60_000,
    Scope::Node,
    "Milliseconds a write whose shard owner could not be reached, with nothing sent, waits and is \
     placed again on the shard's next owner before it answers 503; 0 answers at once.",
)
.dynamic();

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[OWNER_LOST_WAIT.setting()];

/// The wait `source` sets; a value out of bounds keeps the default.
#[must_use]
pub fn wait_of(source: &dyn Source) -> Duration {
    let value = OWNER_LOST_WAIT
        .get(source)
        .unwrap_or_else(|_| OWNER_LOST_WAIT.default());
    Duration::from_millis(u64::try_from(value).unwrap_or(0))
}

/// The most groups a node holds at once; past it a group answers at once,
/// so forwards to a lost owner cannot take every request thread.
pub const MAX_HELD: usize = 64;

/// The most shard-head reads one held group makes.
pub const MAX_HEAD_READS: u32 = 3;

/// Marks a forward that sent nothing in the reason it answers with.
pub(crate) const NOT_SENT_MARK: &str = "[serverless:not_sent]";

/// The first wait between two placements; each later one doubles, to
/// [`MAX_PAUSE`].
const FIRST_PAUSE: Duration = Duration::from_millis(25);

/// The longest wait between two placements.
const MAX_PAUSE: Duration = Duration::from_secs(1);

/// The wait after the `n`th placement.
pub(super) fn pause(n: u32) -> Duration {
    FIRST_PAUSE
        .saturating_mul(1u32.checked_shl(n).unwrap_or(u32::MAX))
        .min(MAX_PAUSE)
}

/// The wait, the groups held now and what came of them.
#[derive(Debug)]
pub(super) struct OwnerLost {
    wait_millis: AtomicU64,
    held: AtomicUsize,
    stats: [AtomicU64; 4],
}

impl Default for OwnerLost {
    fn default() -> Self {
        Self {
            wait_millis: AtomicU64::new(5_000),
            held: AtomicUsize::new(0),
            stats: Default::default(),
        }
    }
}

/// What a held group came to, counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Held {
    /// Held, and answered by the shard's next owner.
    Resumed = 0,
    /// Held for the whole wait, then answered as refused.
    GaveUp = 1,
    /// Not held: [`MAX_HELD`] groups were held already.
    OverCap = 2,
    /// Held and answered with a failure that is not retried.
    Failed = 3,
}

/// The counts of [`Held`] outcomes, in its order.
pub type HeldCounts = [u64; 4];

/// A held group's slot, given back when it is dropped.
struct Slot<'a>(&'a AtomicUsize);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl OwnerLost {
    fn enter(&self) -> Option<Slot<'_>> {
        if self.held.fetch_add(1, Ordering::AcqRel) >= MAX_HELD {
            self.held.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(Slot(&self.held))
    }

    fn count(&self, outcome: Held) {
        self.stats[outcome as usize].fetch_add(1, Ordering::Relaxed);
    }
}

/// Whether a forward's results say nothing was sent: every item failed
/// because the owner's lease is gone or the forward was refused or timed out
/// before sending. One item answered otherwise and the group was sent.
pub(super) fn not_sent(results: &[ItemResult]) -> bool {
    !results.is_empty()
        && results.iter().all(|r| {
            matches!(r, ItemResult::Failed { error, .. }
                if error.kind() == crate::cluster_owner::OWNER_GONE
                    || error.reason().contains(NOT_SENT_MARK))
        })
}

impl WriterRole {
    /// Sets how long a group whose owner could not be reached waits.
    pub fn set_owner_lost_wait(&self, wait: Duration) {
        let millis = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
        self.owner_lost.wait_millis.store(millis, Ordering::Relaxed);
    }

    /// How long a group whose owner could not be reached waits.
    pub(super) fn owner_lost_wait(&self) -> Duration {
        Duration::from_millis(self.owner_lost.wait_millis.load(Ordering::Relaxed))
    }

    /// What held groups came to since the node started.
    #[must_use]
    pub fn owner_lost_counts(&self) -> HeldCounts {
        let s = &self.owner_lost.stats;
        [0, 1, 2, 3].map(|i| s[i].load(Ordering::Relaxed))
    }

    /// Places a group again whose forward to `node` sent nothing: once at
    /// once, as before, then with backoff on this node's view until it is
    /// answered with anything but "not sent" or the wait runs out.
    pub(super) fn place_again(
        &self,
        node: &str,
        index: &IndexInfo,
        shard: u32,
        group: &[Planned<'_>],
        mut results: Vec<ItemResult>,
    ) -> Vec<ItemResult> {
        let until = Instant::now().checked_add(self.owner_lost_wait());
        let mut slot = None;
        let mut node = node.to_owned(); // ALLOC: one id, on a forward that sent nothing.
        let mut head_reads = 0u32;
        let mut passes = 0u32;
        loop {
            if passes > 0 || !gone(&results) {
                if slot.is_none() {
                    if self.owner_lost_wait().is_zero() {
                        return results;
                    }
                    slot = self.owner_lost.enter();
                    if slot.is_none() {
                        self.owner_lost.count(Held::OverCap);
                        return results;
                    }
                }
                let left = until.map_or(Duration::ZERO, |u| {
                    u.saturating_duration_since(Instant::now())
                });
                if left.is_zero() {
                    self.owner_lost.count(Held::GaveUp);
                    return results;
                }
                if passes > 0 {
                    std::thread::sleep(pause(passes.saturating_sub(1)).min(left));
                }
            }
            passes = passes.saturating_add(1);
            results = match self.routes.owner(index, shard) {
                Owner::Node(next) if next != node || !gone(&results) => {
                    node = next;
                    self.routes.forward(&node, index, shard, group)
                }
                // The view names this node, or still names an owner whose
                // lease is gone: the head decides, as a takeover would.
                _ if head_reads < MAX_HEAD_READS => {
                    head_reads = head_reads.saturating_add(1);
                    self.take_after_refusal(&node, index, shard, group, results)
                }
                _ => results,
            };
            if !not_sent(&results) {
                if slot.is_some() {
                    let failed = results
                        .iter()
                        .any(|r| matches!(r, ItemResult::Failed { status, .. } if *status >= 500));
                    self.owner_lost
                        .count(if failed { Held::Failed } else { Held::Resumed });
                }
                return results;
            }
        }
    }
}

/// Whether a forward found its owner's lease gone before sending anything.
fn gone(results: &[ItemResult]) -> bool {
    results.first().is_some_and(|r| {
        matches!(r, ItemResult::Failed { error, .. }
            if error.kind() == crate::cluster_owner::OWNER_GONE)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pause_doubles_from_25_ms_to_one_second() {
        assert_eq!(pause(0), Duration::from_millis(25));
        assert_eq!(pause(1), Duration::from_millis(50));
        assert_eq!(pause(5), Duration::from_millis(800));
        assert_eq!(pause(6), MAX_PAUSE);
        assert_eq!(pause(40), MAX_PAUSE);
    }

    #[test]
    fn the_wait_defaults_to_five_seconds_is_dynamic_and_takes_zero() {
        use std::collections::BTreeMap;
        let none: BTreeMap<String, String> = BTreeMap::new();
        assert_eq!(wait_of(&none), Duration::from_secs(5));
        assert!(OWNER_LOST_WAIT.setting().dynamic);
        let zero: BTreeMap<String, String> =
            [(OWNER_LOST_WAIT.key().to_owned(), "0".to_owned())].into();
        assert_eq!(wait_of(&zero), Duration::ZERO);
    }

    fn refused(kind: &'static str, reason: &'static str) -> ItemResult {
        ItemResult::Failed {
            status: 503,
            error: oss_rest::Exception::new(kind, reason),
        }
    }

    #[test]
    fn a_group_is_not_sent_only_when_every_item_says_so() {
        let not = refused(
            "unavailable_shards_exception",
            "Refused [serverless:not_sent]",
        );
        let gone = refused(crate::cluster_owner::OWNER_GONE, "gone");
        let other = refused("node_log_exception", "no epoch");
        assert!(not_sent(&[not.clone(), gone.clone()]));
        assert!(
            !not_sent(&[not.clone(), other.clone()]),
            "one item reached an owner"
        );
        assert!(!not_sent(&[other, not]));
        assert!(!not_sent(&[]));
        assert!(gone_only(&[gone]));
    }

    fn gone_only(results: &[ItemResult]) -> bool {
        gone(results)
    }

    #[test]
    fn past_the_cap_no_slot_is_given_and_a_dropped_slot_frees_one() {
        let lost = OwnerLost::default();
        let slots: Vec<_> = (0..MAX_HELD).map(|_| lost.enter().unwrap()).collect();
        assert!(lost.enter().is_none(), "past the cap");
        drop(slots);
        assert!(lost.enter().is_some());
    }
}
