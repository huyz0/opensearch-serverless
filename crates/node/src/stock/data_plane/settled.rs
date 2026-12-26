//! The last state the data plane has settled: every open, promote and
//! close it called for done, and its copies in the ledger, whether or not
//! its reports reached the manager. A shard request routed by a newer state
//! than the member has settled waits for this, not for the applied state,
//! which the data plane acts on after.
//!
//! The version only rises: a lower one, as a re-bootstrapped cluster
//! publishes, is not recorded, so a waiter keeps a deadline. A state whose
//! reports stay owed is settled again on each retry, so a listener is told
//! the same version more than once. A promotion waiting on a listed holder
//! holds the data plane up to about five seconds, each in turn.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Told each version settled, on the data plane's thread, holding no lock
/// of the data plane's: it must only wake, never block. A listener that
/// panics is dropped.
pub(crate) type Listener = Arc<dyn Fn(i64) + Send + Sync>;

/// The last state version settled, and who is told of each.
pub(crate) struct Settled {
    inner: Mutex<Inner>,
}

struct Inner {
    version: i64,
    listeners: Vec<Listener>,
}

impl Default for Settled {
    fn default() -> Self {
        Self {
            inner: Mutex::new(Inner {
                version: -1,
                listeners: Vec::new(),
            }),
        }
    }
}

impl Settled {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The last version settled; -1 before the first.
    #[cfg_attr(not(test), expect(dead_code, reason = "the shard actions wait on it"))]
    pub(crate) fn version(&self) -> i64 {
        self.lock().version
    }

    /// Tells `listener` of each version settled from now on, and answers
    /// the version settled as it was subscribed: a waiter that checks
    /// this answer misses no version.
    #[cfg_attr(not(test), expect(dead_code, reason = "the shard actions wait on it"))]
    pub(crate) fn subscribe(&self, listener: Listener) -> i64 {
        let mut inner = self.lock();
        // ALLOC: one entry a subscriber, a few for the process's life.
        inner.listeners.push(listener);
        inner.version
    }

    /// Records `version` settled, when it is not below the last, and tells
    /// each listener outside the lock, so one may subscribe another.
    pub(crate) fn set(&self, version: i64) {
        // ALLOC: the listeners, a few, once a state settled.
        let listeners = {
            let mut inner = self.lock();
            if version < inner.version {
                return;
            }
            inner.version = version;
            inner.listeners.clone()
        };
        for listener in listeners {
            if catch_unwind(AssertUnwindSafe(|| listener(version))).is_err() {
                oss_obs::error!(
                    "a settled-state listener panicked and was dropped",
                    version = version
                );
                self.lock()
                    .listeners
                    .retain(|kept| !Arc::ptr_eq(kept, &listener));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::Settled;

    #[test]
    fn the_version_only_rises_and_a_panicking_listener_is_dropped() {
        let settled = Arc::new(Settled::default());
        let told = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&told);
        assert_eq!(
            settled.subscribe(Arc::new(|_| panic!("a listener's bug"))),
            -1
        );
        let inner = Arc::clone(&settled);
        let later = Arc::clone(&told);
        let at = settled.subscribe(Arc::new(move |version| {
            seen.lock().unwrap().push(version);
            // A listener may subscribe another.
            let later = Arc::clone(&later);
            if version == 5 {
                inner.subscribe(Arc::new(move |v| later.lock().unwrap().push(-v)));
            }
        }));
        assert_eq!(at, -1);
        settled.set(5);
        settled.set(3);
        settled.set(7);
        assert_eq!(settled.version(), 7);
        assert_eq!(*told.lock().unwrap(), vec![5, 7, -7]);
        assert_eq!(settled.subscribe(Arc::new(|_| {})), 7);
    }
}
