//! The reader contexts a query phase leaves for its fetch phase: each
//! shard's result kept under a stock context id until the coordinator
//! fetches from it, frees it, or its keep-alive passes.
//!
//! Bounded by count and by the bytes the results hold; a query phase that
//! would pass either bound, after expired contexts are dropped, is refused
//! as a rejection the coordinator reports as that shard's failure. Expired
//! contexts are dropped on every put and get, not by a timer, so an idle
//! node keeps what its last queries left, within the bounds, until the next
//! search phase reaches it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_stock_wire::search::ContextId;
use oss_transport::exception::RemoteException;

use super::Searched;

/// The bounds of one node's contexts.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    /// Contexts open at once.
    pub(crate) count: usize,
    /// Bytes the open contexts' results hold.
    pub(crate) bytes: usize,
}

impl Limits {
    /// A thousand contexts and 64 MiB of results.
    pub(crate) const DEFAULT: Self = Self {
        count: 1_000,
        bytes: 64 << 20,
    };
}

struct Entry {
    searched: Arc<dyn Searched>,
    bytes: usize,
    expires: Instant,
}

#[derive(Default)]
struct Open {
    entries: HashMap<i64, Entry>,
    bytes: usize,
    next: i64,
}

/// One node's open contexts, all in one session.
pub(crate) struct Contexts {
    session: String,
    limits: Limits,
    open: Mutex<Open>,
}

impl Contexts {
    /// Contexts in `session` (the node's ephemeral id, so a restarted node's
    /// ids never name an older one's), bounded by `limits`.
    pub(crate) fn new(session: &str, limits: Limits) -> Self {
        Self {
            // ALLOC: one session name a node.
            session: session.to_owned(),
            limits,
            open: Mutex::new(Open::default()),
        }
    }

    fn open(&self) -> std::sync::MutexGuard<'_, Open> {
        // A panic while holding the map leaves it whole: each change below
        // is one insert or remove with its byte count beside it.
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keeps `searched` until `now + keep_alive`, and names it.
    ///
    /// # Errors
    ///
    /// A rejection when the contexts would pass a bound.
    pub(crate) fn put(
        &self,
        searched: Arc<dyn Searched>,
        keep_alive: Duration,
        now: Instant,
    ) -> Result<ContextId, RemoteException> {
        let bytes = searched.bytes();
        let mut open = self.open();
        expire(&mut open, now);
        let fits = open.entries.len() < self.limits.count
            && open
                .bytes
                .checked_add(bytes)
                .is_some_and(|b| b <= self.limits.bytes);
        if !fits {
            // ALLOC: one message per refused query phase.
            return Err(RemoteException::rejected(&format!(
                "too many open search contexts on this node: {} holding {} bytes (bounds {} and {})",
                open.entries.len(),
                open.bytes,
                self.limits.count,
                self.limits.bytes
            )));
        }
        let id = open.next;
        open.next = open.next.wrapping_add(1);
        open.bytes = open.bytes.saturating_add(bytes);
        open.entries.insert(
            id,
            Entry {
                searched,
                bytes,
                expires: now.checked_add(keep_alive).unwrap_or(now),
            },
        );
        Ok(ContextId {
            // ALLOC: the session name, once a context.
            session: self.session.clone(),
            id,
        })
    }

    /// An id no context is kept under, for a query phase that leaves
    /// nothing to fetch: a fetch or free naming it finds nothing.
    pub(crate) fn unkept(&self) -> ContextId {
        let mut open = self.open();
        let id = open.next;
        open.next = open.next.wrapping_add(1);
        ContextId {
            // ALLOC: the session name, once a query phase.
            session: self.session.clone(),
            id,
        }
    }

    /// The result `id` names, if still open; reading it extends nothing,
    /// as the fetch that reads it frees it next.
    pub(crate) fn get(&self, id: &ContextId, now: Instant) -> Option<Arc<dyn Searched>> {
        if id.session != self.session {
            return None;
        }
        let mut open = self.open();
        expire(&mut open, now);
        open.entries.get(&id.id).map(|e| Arc::clone(&e.searched))
    }

    /// Drops the context `id` names; whether it was open.
    pub(crate) fn free(&self, id: &ContextId) -> bool {
        if id.session != self.session {
            return false;
        }
        let mut open = self.open();
        match open.entries.remove(&id.id) {
            Some(entry) => {
                open.bytes = open.bytes.saturating_sub(entry.bytes);
                true
            }
            None => false,
        }
    }

    /// The contexts open and the bytes they hold.
    #[cfg(test)]
    pub(crate) fn held(&self) -> (usize, usize) {
        let open = self.open();
        (open.entries.len(), open.bytes)
    }
}

fn expire(open: &mut Open, now: Instant) {
    let mut freed = 0usize;
    open.entries.retain(|_, e| {
        let keep = e.expires > now;
        if !keep {
            freed = freed.saturating_add(e.bytes);
        }
        keep
    });
    open.bytes = open.bytes.saturating_sub(freed);
}
