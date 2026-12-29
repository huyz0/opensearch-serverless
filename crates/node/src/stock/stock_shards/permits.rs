//! A stock primary's operation permits (`IndexShardOperationPermits`): each
//! write or broadcast holds one from before its primary phase until its
//! replica phases are answered, and a relocation handoff blocks new ones and
//! waits for the held ones to finish. The copy's lock is never held across
//! that wait, so the operations finishing can take it.

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// The permits of one copy.
#[derive(Debug, Default)]
pub(crate) struct Permits {
    held: Mutex<Held>,
    released: Condvar,
}

#[derive(Debug, Default)]
struct Held {
    /// Operations holding a permit.
    active: usize,
    /// Whether new permits are refused.
    blocked: bool,
}

/// A permit held: given back on drop.
#[derive(Debug)]
pub(crate) struct Permit(Arc<Permits>);

impl Drop for Permit {
    fn drop(&mut self) {
        let mut held = self.0.lock();
        held.active = held.active.saturating_sub(1);
        if held.active == 0 {
            self.0.released.notify_all();
        }
    }
}

/// Permits blocked: new ones refused until dropped.
#[derive(Debug)]
pub(crate) struct Blocked(Arc<Permits>);

impl Drop for Blocked {
    fn drop(&mut self) {
        self.0.lock().blocked = false;
    }
}

impl Permits {
    fn lock(&self) -> std::sync::MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A permit; `None` while they are blocked.
    pub(crate) fn acquire(self: &Arc<Self>) -> Option<Permit> {
        let mut held = self.lock();
        if held.blocked {
            return None;
        }
        held.active = held.active.saturating_add(1);
        Some(Permit(Arc::clone(self)))
    }

    /// Blocks new permits and waits up to `wait` for every held one to be
    /// given back (`blockOperations`); `None`, unblocked again, when they
    /// are not given back in time or another block is under way.
    pub(crate) fn block(self: &Arc<Self>, wait: Duration) -> Option<Blocked> {
        let now = Instant::now();
        let until = now.checked_add(wait).unwrap_or(now);
        let mut held = self.lock();
        if held.blocked {
            return None;
        }
        held.blocked = true;
        while held.active > 0 {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                held.blocked = false;
                return None;
            }
            held = self
                .released
                .wait_timeout(held, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        Some(Blocked(Arc::clone(self)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_block_waits_for_the_permits_held_and_refuses_new_ones() {
        let permits = Arc::new(Permits::default());
        let held = permits.acquire().unwrap();
        assert!(
            permits.block(Duration::from_millis(20)).is_none(),
            "a permit held past the wait"
        );
        assert!(permits.acquire().is_some(), "a failed block unblocks");
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            drop(held);
        });
        let blocked = permits.block(Duration::from_secs(10)).unwrap();
        releaser.join().unwrap();
        assert!(permits.acquire().is_none());
        assert!(permits.block(Duration::ZERO).is_none(), "one block at once");
        drop(blocked);
        assert!(permits.acquire().is_some());
    }
}
