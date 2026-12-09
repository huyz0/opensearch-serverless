//! The checkpoint age a node stages commits for, which the cluster register
//! may change while the node runs
//! (`serverless.wal.node_log.commits.checkpoint_millis`).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use oss_types::settings::Source;
use oss_writer::publish::staging::{self, CHECKPOINT_MILLIS, PRESSURE_FLUSH};

/// How old a staged commit gets before its register is written: shared by
/// the publish pass, which reads it on every publish, and the thread that
/// follows the cluster register, which sets it.
#[derive(Clone, Debug)]
pub struct CheckpointAge {
    millis: Arc<AtomicU64>,
    commit_period_millis: u64,
    /// Whether a shard whose kept tail nears its bound is written early
    /// (`serverless.wal.node_log.commits.pressure_flush`).
    pressure: Arc<AtomicBool>,
}

impl CheckpointAge {
    /// An age of `age` for a node publishing every `commit_period_millis`.
    #[must_use]
    pub fn new(age: Duration, commit_period_millis: u64) -> Self {
        Self {
            millis: Arc::new(AtomicU64::new(
                u64::try_from(age.as_millis()).unwrap_or(u64::MAX),
            )),
            commit_period_millis,
            pressure: Arc::new(AtomicBool::new(PRESSURE_FLUSH.default())),
        }
    }

    /// Whether pressed shards are written before their checkpoint age.
    #[must_use]
    pub fn pressure_flush(&self) -> bool {
        self.pressure.load(Ordering::Relaxed)
    }

    /// Writes pressed shards early (`true`) or only at their age.
    pub fn set_pressure_flush(&self, on: bool) {
        self.pressure.store(on, Ordering::Relaxed);
    }

    /// The age in force.
    #[must_use]
    pub fn get(&self) -> Duration {
        Duration::from_millis(self.millis.load(Ordering::Relaxed))
    }

    /// Puts the age `source` names in force: its value when it is in bounds
    /// for this node's commit period, the default (60,000 ms) when it names
    /// none. A value out of bounds keeps the age in force. The pressure
    /// switch is put in force first, whatever the age: its value, or its
    /// default when `source` names none; a value that is not a boolean
    /// keeps the switch in force.
    ///
    /// # Errors
    ///
    /// Why a value was not taken.
    pub fn apply(&self, source: &dyn Source) -> Result<(), String> {
        let pressure = PRESSURE_FLUSH.get(source).map_err(|e| e.message);
        if let Ok(on) = pressure {
            self.set_pressure_flush(on);
        }
        let millis = CHECKPOINT_MILLIS.get(source).map_err(|e| e.message)?;
        let millis = u64::try_from(millis).map_err(|e| e.to_string())?;
        staging::check(millis, self.commit_period_millis)?;
        self.millis.store(millis, Ordering::Relaxed);
        pressure.map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    const KEY: &str = "serverless.wal.node_log.commits.checkpoint_millis";
    const PRESSURE: &str = "serverless.wal.node_log.commits.pressure_flush";

    fn named(value: &str) -> BTreeMap<String, String> {
        BTreeMap::from([(KEY.to_owned(), value.to_owned())])
    }

    #[test]
    fn the_registers_age_is_put_in_force_and_its_removal_returns_the_default() {
        let age = CheckpointAge::new(Duration::from_secs(60), 250);
        assert_eq!(age.apply(&named("10000")), Ok(()));
        assert_eq!(age.get(), Duration::from_secs(10));
        assert_eq!(age.apply(&BTreeMap::new()), Ok(()));
        assert_eq!(age.get(), Duration::from_secs(60));
    }

    #[test]
    fn an_age_out_of_bounds_keeps_the_one_in_force() {
        let age = CheckpointAge::new(Duration::from_secs(20), 250);
        for bad in ["999", "150001", "0", "soon"] {
            assert!(age.apply(&named(bad)).is_err(), "{bad}");
            assert_eq!(age.get(), Duration::from_secs(20), "{bad}");
        }
        assert_eq!(age.apply(&named("1000")), Ok(()));
        assert_eq!(age.apply(&named("150000")), Ok(()));
    }

    // docs/specs/tail-keep-pressure AC-6
    #[test]
    fn the_registers_pressure_switch_is_put_in_force_beside_any_age() {
        let age = CheckpointAge::new(Duration::from_secs(20), 250);
        assert_eq!(age.pressure_flush(), PRESSURE_FLUSH.default());
        let mut on = named("20000");
        on.insert(PRESSURE.to_owned(), "true".to_owned());
        assert_eq!(age.apply(&on), Ok(()));
        assert!(age.pressure_flush());
        let mut bad_age = named("999");
        bad_age.insert(PRESSURE.to_owned(), "false".to_owned());
        assert!(age.apply(&bad_age).is_err());
        assert!(!age.pressure_flush());
        assert_eq!(age.get(), Duration::from_secs(20));
        age.set_pressure_flush(true);
        let not_bool = BTreeMap::from([(PRESSURE.to_owned(), "soon".to_owned())]);
        assert!(age.apply(&not_bool).is_err());
        assert!(age.pressure_flush());
        age.set_pressure_flush(!PRESSURE_FLUSH.default());
        assert_eq!(age.apply(&BTreeMap::new()), Ok(()));
        assert_eq!(age.pressure_flush(), PRESSURE_FLUSH.default());
    }

    #[test]
    fn an_age_under_two_commit_periods_keeps_the_one_in_force() {
        let age = CheckpointAge::new(Duration::from_secs(20), 5_000);
        assert!(age.apply(&named("9999")).is_err());
        assert_eq!(age.get(), Duration::from_secs(20));
        assert_eq!(age.apply(&named("10000")), Ok(()));
        assert_eq!(age.get(), Duration::from_secs(10));
    }
}
