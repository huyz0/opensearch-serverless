//! The last state the data plane has settled: every open, promote and
//! close it called for done, and its copies in the ledger, whether or not
//! its reports reached the manager. A shard request routed by a newer state
//! than the member has settled waits for this, not for the applied state,
//! which the data plane acts on after.

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

/// Told each version settled, on the data plane's thread, holding no lock
/// of the data plane's: it must only wake, never block.
pub(crate) type Listener = Arc<dyn Fn(i64) + Send + Sync>;

/// The last state version settled, and who is told of each.
pub(crate) struct Settled {
    version: AtomicI64,
    listeners: Mutex<Vec<Listener>>,
}

impl Default for Settled {
    fn default() -> Self {
        Self {
            version: AtomicI64::new(-1),
            listeners: Mutex::default(),
        }
    }
}

impl Settled {
    /// The last version settled; -1 before the first.
    #[cfg_attr(not(test), expect(dead_code, reason = "the shard actions wait on it"))]
    pub(crate) fn version(&self) -> i64 {
        self.version.load(Ordering::Acquire)
    }

    /// Tells `listener` of each version settled from now on.
    #[cfg_attr(not(test), expect(dead_code, reason = "the shard actions wait on it"))]
    pub(crate) fn subscribe(&self, listener: Listener) {
        // ALLOC: one entry a subscriber, a few for the process's life.
        self.listeners
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(listener);
    }

    /// Records `version` settled and tells each listener, outside the
    /// listeners' lock so one may subscribe another.
    pub(crate) fn set(&self, version: i64) {
        self.version.store(version, Ordering::Release);
        // ALLOC: the listeners, a few, once a state settled.
        let listeners = self
            .listeners
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        for listener in listeners {
            listener(version);
        }
    }
}
