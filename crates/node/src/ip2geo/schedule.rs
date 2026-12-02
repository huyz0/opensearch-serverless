//! When each datasource refreshes: a registry of the datasources and one
//! compare-and-swap claim for each interval's slot.
//!
//! Each datasource is a registered name in the `ip2geo` namespace of the
//! schedule registry, so a tick finds them in the registry's shards with no
//! LIST. A slot is the epoch time divided by the datasource's interval; the
//! first node to claim `(name, "refresh", slot)` runs the refresh and every
//! other node sees the claim and does nothing. A node that already saw a slot
//! asks no more of it. No lock, lease or leader.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use oss_blob::BlobStore;
use oss_meta::{MetaError, ScheduleRegistry};

/// The registry's namespace.
const NAMESPACE: &str = "ip2geo";

/// The claim register's monitor id: one monitor a datasource.
const MONITOR: &str = "refresh";

/// Milliseconds in a day.
const DAY_MILLIS: u64 = 86_400_000;

/// The refresh schedule of a deployment's datasources.
pub struct Schedule {
    registry: ScheduleRegistry,
    /// The slot this node last saw for each name, so it asks once a slot.
    seen: Mutex<HashMap<String, u64>>,
}

impl Schedule {
    /// The schedule under `base` (empty, or ending in `/`) of `store`.
    ///
    /// # Errors
    ///
    /// A base that is not empty and does not end in `/`.
    pub fn new(store: &Arc<dyn BlobStore>, base: &str) -> Result<Self, MetaError> {
        Ok(Self {
            registry: ScheduleRegistry::in_namespace(Arc::clone(store), base, NAMESPACE)?
                .with_active_shards(),
            // ALLOC: one entry a datasource, at most 10.
            seen: Mutex::new(HashMap::new()),
        })
    }

    /// Records that `name` is a datasource; safe to repeat.
    ///
    /// # Errors
    ///
    /// A store failure or a name that is not a plain path segment.
    pub fn register(&self, name: &str) -> Result<(), MetaError> {
        self.registry.register(name)
    }

    /// Forgets `name`.
    ///
    /// # Errors
    ///
    /// A store failure.
    pub fn unregister(&self, name: &str) -> Result<(), MetaError> {
        self.registry.unregister_unless(name, &mut || Ok(false))?;
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(name);
        Ok(())
    }

    /// Every registered name: one read of the active-shard bitmap and one of
    /// each shard it names.
    ///
    /// # Errors
    ///
    /// A store failure.
    pub fn names(&self) -> Result<Vec<String>, MetaError> {
        let mut all = Vec::new();
        for shard in self.registry.visit_shards()? {
            all.extend(self.registry.tenants(shard)?);
        }
        Ok(all)
    }

    /// Whether this node wins the refresh of `name` for the slot `now_millis`
    /// falls in, with a refresh every `interval_days`. False when another node
    /// won it, or this one already saw the slot.
    ///
    /// # Errors
    ///
    /// A store failure, or contention past the registry's attempts.
    pub fn due(&self, name: &str, interval_days: u64, now_millis: u64) -> Result<bool, MetaError> {
        let period = interval_days.max(1).saturating_mul(DAY_MILLIS);
        let slot = now_millis.checked_div(period).unwrap_or(0);
        {
            let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
            if seen.get(name) == Some(&slot) {
                return Ok(false);
            }
            // ALLOC: one entry a datasource.
            seen.insert(name.to_owned(), slot);
        }
        Ok(self.registry.claim(name, MONITOR, slot, None)?.won)
    }
}
