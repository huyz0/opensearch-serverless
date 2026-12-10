//! How long a write waits for the new owner of a shard whose owner is gone
//! (`serverless.write.hold_millis`, docs/specs/write-hold-during-takeover).
//!
//! A group forwarded to an owner that refused the connection, or whose lease
//! is revoked, reached no one: nothing was applied, so it may be placed
//! again. Waiting costs no store request; each attempt reads the lease view
//! the node already holds.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use oss_types::settings::{LongSetting, Scope, Setting, Source};

/// `serverless.write.hold_millis`: how long a write forwarded to an owner
/// that is gone waits for the shard's new owner before it fails. Default 10 s:
/// the fault run saw the errors end within 2 s with no extra requests, and a
/// client timeout is usually longer. 0 fails at once. Dynamic.
pub const HOLD_MILLIS: LongSetting = LongSetting::new(
    "serverless.write.hold_millis",
    10_000,
    0,
    60_000,
    Scope::Node,
    "How long, in milliseconds, a write forwarded to a shard owner that is gone waits for the \
     shard's new owner before it fails with a 503. Default 10000; 0 fails at once.",
)
.dynamic();

/// `serverless.write.hold_max_groups`: the most groups one node holds at
/// once. A held group pins a request thread, so the count is bounded well
/// below the REST workers; a group past it fails at once as it did without
/// the hold. Default 32. Dynamic.
pub const HOLD_MAX_GROUPS: LongSetting = LongSetting::new(
    "serverless.write.hold_max_groups",
    32,
    0,
    1_024,
    Scope::Node,
    "The most write groups this node holds at once while their shard's owner is gone; a group \
     past it fails at once with a 503. 0 holds none.",
)
.dynamic();

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[HOLD_MILLIS.setting(), HOLD_MAX_GROUPS.setting()];

/// The first wait between two placements of a held group.
const FIRST_PAUSE: Duration = Duration::from_millis(250);

/// The longest a sleeping group goes without looking at the stop flag.
const SLICE: Duration = Duration::from_millis(50);
/// The least a resend waits for an answer when the window has all but run
/// out: a call given no time would fail without having been tried.
pub(super) const MIN_RESEND: Duration = Duration::from_millis(250);

/// The longest wait between two placements.
const LONGEST_PAUSE: Duration = Duration::from_secs(2);

/// The window in force, which the thread that follows the cluster register
/// sets and a write reads.
#[derive(Debug, Default)]
pub struct WriteHold {
    millis: AtomicU64,
    max_groups: AtomicU64,
    held: AtomicU64,
    stopped: AtomicBool,
}

/// A place among the groups being held; the group leaves it on drop.
#[derive(Debug)]
pub struct Held<'a>(&'a AtomicU64);

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// What the groups of one bulk share while they are held: where the window
/// starts, the client they wait for, and how many of the node's places they
/// occupy (at most half, so one wide bulk to a dead owner cannot take every
/// place and fail the other bulks at once).
#[derive(Debug)]
pub struct BulkHold {
    pub(super) started: std::time::Instant,
    pub(super) peer: Option<oss_rest::peer::Peer>,
    held: AtomicU64,
}

impl BulkHold {
    /// A bulk that started now, for the client on this thread's connection.
    #[must_use]
    pub fn start() -> Self {
        Self {
            started: std::time::Instant::now(),
            peer: oss_rest::peer::current(),
            held: AtomicU64::new(0),
        }
    }

    /// Whether the client has gone.
    pub(super) fn client_gone(&self) -> bool {
        self.peer.as_ref().is_some_and(oss_rest::peer::Peer::gone)
    }
}

/// A place of one bulk among the groups being held; leaves on drop.
#[derive(Debug)]
pub struct BulkPlace<'a> {
    /// Gives the node's place back on drop.
    _node: Held<'a>,
    bulk: &'a AtomicU64,
}

impl Drop for BulkPlace<'_> {
    fn drop(&mut self) {
        self.bulk.fetch_sub(1, Ordering::AcqRel);
    }
}

impl WriteHold {
    /// A place for a group of `bulk`: the node's, and within the bulk's
    /// share of half the node's places (at least one).
    #[must_use]
    pub fn enter_for<'a>(&'a self, bulk: &'a BulkHold) -> Option<BulkPlace<'a>> {
        let share = (self.max_groups.load(Ordering::Relaxed) / 2).max(1);
        bulk.held
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < share).then(|| n.saturating_add(1))
            })
            .ok()?;
        match self.enter() {
            Some(place) => Some(BulkPlace {
                _node: place,
                bulk: &bulk.held,
            }),
            None => {
                bulk.held.fetch_sub(1, Ordering::AcqRel);
                None
            }
        }
    }

    /// How long a group waits; zero when it does not.
    #[must_use]
    pub fn window(&self) -> Duration {
        Duration::from_millis(self.millis.load(Ordering::Relaxed))
    }

    /// Takes a place among the groups being held, or none when the node
    /// holds as many as it may.
    #[must_use]
    pub fn enter(&self) -> Option<Held<'_>> {
        if self.stopped() {
            return None;
        }
        let max = self.max_groups.load(Ordering::Relaxed);
        self.held
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < max).then(|| n.saturating_add(1))
            })
            .ok()
            .map(|_| Held(&self.held))
    }

    /// Puts the window `source` names in force, the default (10 s) when it
    /// names none. A value out of bounds keeps the window in force.
    ///
    /// # Errors
    ///
    /// Why a value was not taken.
    pub fn apply(&self, source: &dyn Source) -> Result<(), String> {
        let millis = HOLD_MILLIS.get(source).map_err(|e| e.message)?;
        let millis = u64::try_from(millis).map_err(|e| e.to_string())?;
        let groups = HOLD_MAX_GROUPS.get(source).map_err(|e| e.message)?;
        let groups = u64::try_from(groups).map_err(|e| e.to_string())?;
        self.millis.store(millis, Ordering::Relaxed);
        self.max_groups.store(groups, Ordering::Relaxed);
        Ok(())
    }

    /// Ends every wait and refuses new ones: the node is shutting down.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
    }

    /// Whether the node is shutting down.
    #[must_use]
    pub fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    /// Sleeps `wait` in short slices, returning early when the node stops.
    pub fn sleep(&self, wait: Duration) {
        let end = std::time::Instant::now().checked_add(wait);
        loop {
            let left = end.map_or(wait, |e| {
                e.saturating_duration_since(std::time::Instant::now())
            });
            if left.is_zero() || self.stopped() {
                return;
            }
            std::thread::sleep(left.min(SLICE));
        }
    }

    /// Sets the window directly.
    #[cfg(test)]
    pub fn set(&self, window: Duration) {
        self.millis.store(
            u64::try_from(window.as_millis()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
        self.max_groups.store(32, Ordering::Relaxed);
    }
}

impl super::WriterRole {
    /// Puts the hold window `source` names in force.
    ///
    /// # Errors
    ///
    /// Why a value was not taken.
    pub fn apply_hold(&self, source: &dyn Source) -> Result<(), String> {
        self.hold.apply(source)
    }

    /// Ends the waits of held groups; called when the node stops.
    pub fn stop_hold(&self) {
        self.hold.stop();
    }

    /// The window a write waits for the new owner of a shard whose owner is gone.
    #[must_use]
    pub fn hold_window(&self) -> Duration {
        self.hold.window()
    }
}

/// The wait before placement number `attempt` (0 for the first retry):
/// 250 ms, doubling to 2 s.
#[must_use]
pub fn pause(attempt: u32) -> Duration {
    FIRST_PAUSE
        .saturating_mul(1u32.checked_shl(attempt).unwrap_or(u32::MAX))
        .min(LONGEST_PAUSE)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn named(value: &str) -> BTreeMap<String, String> {
        BTreeMap::from([("serverless.write.hold_millis".to_owned(), value.to_owned())])
    }

    #[test]
    fn a_node_that_has_read_nothing_does_not_wait() {
        assert_eq!(WriteHold::default().window(), Duration::ZERO);
    }

    #[test]
    fn the_registers_window_is_put_in_force_and_its_removal_returns_the_default() {
        let hold = WriteHold::default();
        assert_eq!(hold.apply(&named("5000")), Ok(()));
        assert_eq!(hold.window(), Duration::from_secs(5));
        assert_eq!(hold.apply(&named("0")), Ok(()));
        assert_eq!(hold.window(), Duration::ZERO);
        assert_eq!(hold.apply(&BTreeMap::new()), Ok(()));
        assert_eq!(hold.window(), Duration::from_secs(10));
    }

    #[test]
    fn a_window_out_of_bounds_keeps_the_one_in_force() {
        let hold = WriteHold::default();
        hold.set(Duration::from_secs(5));
        assert!(hold.apply(&named("999999999")).is_err());
        assert!(hold.apply(&named("-1")).is_err());
        assert_eq!(hold.window(), Duration::from_secs(5));
    }

    #[test]
    fn a_node_holds_no_more_groups_than_it_may_and_a_place_is_given_back() {
        let hold = WriteHold::default();
        let settings = BTreeMap::from([(
            "serverless.write.hold_max_groups".to_owned(),
            "2".to_owned(),
        )]);
        assert_eq!(hold.apply(&settings), Ok(()));
        let (a, b) = (hold.enter(), hold.enter());
        assert!(a.is_some() && b.is_some());
        assert!(hold.enter().is_none(), "a third is refused");
        drop(a);
        assert!(hold.enter().is_some(), "the place came back");
    }

    #[test]
    fn a_node_that_has_read_nothing_holds_no_group() {
        assert!(WriteHold::default().enter().is_none());
    }

    #[test]
    fn the_pause_doubles_from_a_quarter_second_to_two_seconds() {
        let secs: Vec<u128> = (0..5).map(|a| pause(a).as_millis()).collect();
        assert_eq!(secs, [250, 500, 1_000, 2_000, 2_000]);
        assert_eq!(pause(200), LONGEST_PAUSE);
    }

    #[test]
    fn a_stopped_hold_takes_no_place_and_ends_a_sleep_at_once() {
        let hold = WriteHold::default();
        hold.set(Duration::from_secs(10));
        let place = hold.enter();
        assert!(place.is_some());
        hold.stop();
        assert!(hold.enter().is_none());
        let begun = std::time::Instant::now();
        hold.sleep(Duration::from_secs(30));
        assert!(begun.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_sleep_lasts_its_time_while_the_node_runs() {
        let hold = WriteHold::default();
        let begun = std::time::Instant::now();
        hold.sleep(Duration::from_millis(120));
        assert!(begun.elapsed() >= Duration::from_millis(120));
    }

    #[test]
    fn one_bulk_holds_at_most_half_the_places_and_gives_them_back() {
        let hold = WriteHold::default();
        hold.set(Duration::from_secs(1));
        hold.max_groups.store(4, Ordering::Relaxed);
        let bulk = BulkHold::start();
        let a = hold.enter_for(&bulk).expect("first");
        let b = hold.enter_for(&bulk).expect("second");
        assert!(hold.enter_for(&bulk).is_none(), "a bulk's half is two");
        let other = BulkHold::start();
        let c = hold
            .enter_for(&other)
            .expect("another bulk has places left");
        let d = hold.enter_for(&other).expect("the fourth place");
        let third = BulkHold::start();
        assert!(hold.enter_for(&third).is_none(), "the node's four are used");
        drop((a, b, c, d));
        assert!(hold.enter_for(&bulk).is_some(), "places come back on drop");
    }

    #[test]
    fn a_node_that_holds_one_place_gives_a_bulk_that_one() {
        let hold = WriteHold::default();
        hold.set(Duration::from_secs(1));
        hold.max_groups.store(1, Ordering::Relaxed);
        let bulk = BulkHold::start();
        assert!(hold.enter_for(&bulk).is_some());
    }
}
