//! What a gateway may reuse between requests without reading the source again.
//!
//! The security configuration is never reused: deleting an API token takes no
//! policy fence, so every admission reads it again (ADR 0213). The check that
//! a source index still exists as the child's branch is reused for
//! `serverless.branch.index_check_reuse_millis`, and only by requests that join the registration it was made
//! under: a new registration checks again.
use oss_blob::branch::live::Ticket;
use std::{
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};

/// The most verified indices remembered for one registration.
const MAX_INDICES: usize = 64;

#[derive(Default)]
struct Held {
    ticket: Weak<Ticket>,
    // ALLOC: at most MAX_INDICES names, each bounded by the index name limit.
    indices: Vec<(String, Instant)>,
}

/// The registration the cached reads were made under.
pub(super) struct Fresh {
    held: Mutex<Held>,
    reuse: Duration,
}

impl Fresh {
    /// A cache that reuses a verified index for `reuse`; zero never reuses.
    pub(super) fn new(reuse: Duration) -> Self {
        Self {
            held: Mutex::default(),
            reuse,
        }
    }

    /// Records that a request holds `ticket`. Returns true when the ticket
    /// is not the one the indices were verified under: they are forgotten.
    pub(super) fn enter(&self, ticket: &Arc<Ticket>) -> bool {
        let mut held = self
            .held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if std::ptr::eq(held.ticket.as_ptr(), Arc::as_ptr(ticket))
            && held.ticket.strong_count() != 0
        {
            return false;
        }
        held.ticket = Arc::downgrade(ticket);
        held.indices.clear();
        true
    }

    /// Whether `index` was verified under `ticket` within the reuse period.
    pub(super) fn verified(&self, ticket: &Arc<Ticket>, index: &str, now: Instant) -> bool {
        let held = self
            .held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::ptr::eq(held.ticket.as_ptr(), Arc::as_ptr(ticket))
            && held
                .indices
                .iter()
                .any(|(name, at)| name == index && now.saturating_duration_since(*at) < self.reuse)
    }

    /// Remembers that `index` was verified under `ticket` at `now`.
    pub(super) fn remember(&self, ticket: &Arc<Ticket>, index: &str, now: Instant) {
        let mut held = self
            .held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !std::ptr::eq(held.ticket.as_ptr(), Arc::as_ptr(ticket)) {
            return;
        }
        held.indices
            .retain(|(name, at)| name != index && now.saturating_duration_since(*at) < self.reuse);
        if held.indices.len() >= MAX_INDICES {
            held.indices.remove(0);
        }
        held.indices.push((index.to_owned(), now));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_blob::branch::live::LiveStore;

    const REUSE: Duration = Duration::from_secs(1);

    fn tickets() -> (Arc<oss_blob::Emulator>, oss_blob::branch::live::Access) {
        let store = Arc::new(oss_blob::Emulator::new(8 << 20, 11));
        LiveStore::initialize(&*store, "main/").unwrap();
        let access = LiveStore::open(store.clone(), "main/").unwrap().access();
        (store, access)
    }

    #[test]
    fn a_standing_registration_reuses_its_reads_and_a_new_one_does_not() {
        let (_store, access) = tickets();
        let fresh = Fresh::new(REUSE);
        let first = access.output().unwrap();
        assert!(fresh.enter(&first), "the first registration checks");
        assert!(!fresh.enter(&first), "a request joining it reuses");
        let now = Instant::now();
        assert!(!fresh.verified(&first, "logs", now));
        fresh.remember(&first, "logs", now);
        assert!(fresh.verified(&first, "logs", now));
        assert!(!fresh.verified(&first, "other", now));
        assert!(
            !fresh.verified(&first, "logs", now + REUSE),
            "past its time"
        );
        drop(first);
        let second = access.output().unwrap();
        assert!(fresh.enter(&second), "a new registration reads again");
        assert!(
            !fresh.verified(&second, "logs", now),
            "and forgets the indices"
        );
    }

    #[test]
    fn remembered_indices_are_bounded_and_belong_to_their_registration() {
        let (_store, access) = tickets();
        let fresh = Fresh::new(REUSE);
        let ticket = access.output().unwrap();
        fresh.enter(&ticket);
        let now = Instant::now();
        for n in 0..=MAX_INDICES {
            fresh.remember(&ticket, &format!("i{n}"), now);
        }
        assert!(!fresh.verified(&ticket, "i0", now), "the oldest is dropped");
        assert!(fresh.verified(&ticket, &format!("i{MAX_INDICES}"), now));
        let held = fresh.held.lock().unwrap();
        assert_eq!(held.indices.len(), MAX_INDICES);
        drop(held);
        drop(ticket);
        let other = access.output().unwrap();
        fresh.remember(&other, "late", now);
        assert!(
            !fresh.verified(&other, "late", now),
            "not under the held registration"
        );
    }

    #[test]
    fn zero_reuse_checks_every_request() {
        let (_store, access) = tickets();
        let fresh = Fresh::new(Duration::ZERO);
        let ticket = access.output().unwrap();
        fresh.enter(&ticket);
        let now = Instant::now();
        fresh.remember(&ticket, "logs", now);
        assert!(!fresh.verified(&ticket, "logs", now));
    }
}
