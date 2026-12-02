//! The checkpoint age a node stages commits for, which the cluster register
//! may change while the node runs
//! (`serverless.wal.node_log.commits.checkpoint_millis`).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use oss_types::settings::Source;
use oss_writer::publish::staging::{self, CHECKPOINT_MILLIS};

/// How old a staged commit gets before its register is written: shared by
/// the publish pass, which reads it on every publish, and the thread that
/// follows the cluster register, which sets it.
#[derive(Clone, Debug)]
pub struct CheckpointAge {
    millis: Arc<AtomicU64>,
    commit_period_millis: u64,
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
        }
    }

    /// The age in force.
    #[must_use]
    pub fn get(&self) -> Duration {
        Duration::from_millis(self.millis.load(Ordering::Relaxed))
    }

    /// Puts the age `source` names in force: its value when it is in bounds
    /// for this node's commit period, the default (60,000 ms) when it names
    /// none. A value out of bounds keeps the age in force.
    ///
    /// # Errors
    ///
    /// Why a value was not taken.
    pub fn apply(&self, source: &dyn Source) -> Result<(), String> {
        let millis = CHECKPOINT_MILLIS.get(source).map_err(|e| e.message)?;
        let millis = u64::try_from(millis).map_err(|e| e.to_string())?;
        staging::check(millis, self.commit_period_millis)?;
        self.millis.store(millis, Ordering::Relaxed);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    const KEY: &str = "serverless.wal.node_log.commits.checkpoint_millis";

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

    #[test]
    fn an_age_under_two_commit_periods_keeps_the_one_in_force() {
        let age = CheckpointAge::new(Duration::from_secs(20), 5_000);
        assert!(age.apply(&named("9999")).is_err());
        assert_eq!(age.get(), Duration::from_secs(20));
        assert_eq!(age.apply(&named("10000")), Ok(()));
        assert_eq!(age.get(), Duration::from_secs(10));
    }
}
