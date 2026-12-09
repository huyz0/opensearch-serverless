//! How long a write waits for the new owner of a shard whose owner is gone
//! (`serverless.write.hold_millis`, docs/specs/write-hold-during-takeover).
//!
//! A group forwarded to an owner that refused the connection, or whose lease
//! is revoked, reached no one: nothing was applied, so it may be placed
//! again. Waiting costs no store request; each attempt reads the lease view
//! the node already holds.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use oss_types::settings::{LongSetting, Scope, Setting, Source};

/// `serverless.write.hold_millis`: how long a write forwarded to an owner
/// that is gone waits for the shard's new owner before it fails. Default 0
/// (fail at once) until a fault run shows the wait ends the errors with no
/// extra requests. Dynamic.
pub const HOLD_MILLIS: LongSetting = LongSetting::new(
    "serverless.write.hold_millis",
    0,
    0,
    120_000,
    Scope::Node,
    "How long, in milliseconds, a write forwarded to a shard owner that is gone waits for the \
     shard's new owner before it fails with a 503. 0 fails at once.",
)
.dynamic();

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[HOLD_MILLIS.setting()];

/// The first wait between two placements of a held group.
const FIRST_PAUSE: Duration = Duration::from_millis(250);

/// The longest wait between two placements.
const LONGEST_PAUSE: Duration = Duration::from_secs(2);

/// The window in force, which the thread that follows the cluster register
/// sets and a write reads.
#[derive(Debug, Default)]
pub struct WriteHold {
    millis: AtomicU64,
}

impl WriteHold {
    /// How long a group waits; zero when it does not.
    #[must_use]
    pub fn window(&self) -> Duration {
        Duration::from_millis(self.millis.load(Ordering::Relaxed))
    }

    /// Puts the window `source` names in force, the default (0) when it
    /// names none. A value out of bounds keeps the window in force.
    ///
    /// # Errors
    ///
    /// Why a value was not taken.
    pub fn apply(&self, source: &dyn Source) -> Result<(), String> {
        let millis = HOLD_MILLIS.get(source).map_err(|e| e.message)?;
        let millis = u64::try_from(millis).map_err(|e| e.to_string())?;
        self.millis.store(millis, Ordering::Relaxed);
        Ok(())
    }

    /// Sets the window directly.
    #[cfg(test)]
    pub fn set(&self, window: Duration) {
        self.millis.store(
            u64::try_from(window.as_millis()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
    }
}

impl super::WriterRole {
    /// Puts the hold window `source` names in force; see [`WriteHold::apply`].
    ///
    /// # Errors
    ///
    /// Why a value was not taken.
    pub fn apply_hold(&self, source: &dyn Source) -> Result<(), String> {
        self.hold.apply(source)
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
    fn the_registers_window_is_put_in_force_and_its_removal_returns_zero() {
        let hold = WriteHold::default();
        assert_eq!(hold.apply(&named("30000")), Ok(()));
        assert_eq!(hold.window(), Duration::from_secs(30));
        assert_eq!(hold.apply(&BTreeMap::new()), Ok(()));
        assert_eq!(hold.window(), Duration::ZERO);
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
    fn the_pause_doubles_from_a_quarter_second_to_two_seconds() {
        let secs: Vec<u128> = (0..5).map(|a| pause(a).as_millis()).collect();
        assert_eq!(secs, [250, 500, 1_000, 2_000, 2_000]);
        assert_eq!(pause(200), LONGEST_PAUSE);
    }
}
