//! What a drain needs to know of this node's confirmations: how many are
//! in flight, and when the last one was given; and what node stats show of
//! them: the answers by outcome.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering, fence};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// This node's confirmations in flight and the last one given.
#[derive(Debug, Default)]
pub struct Activity {
    in_flight: AtomicUsize,
    last: Mutex<Option<Instant>>,
    expired: AtomicU64,
    answers: super::Answers,
}

/// One request counted in flight until dropped.
pub struct InFlight<'a>(&'a Activity);

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Activity {
    /// Counts a request in flight: taken before the request reads whether
    /// the node drains, and held until its answer is built.
    #[must_use = "the request is in flight only while the guard lives"]
    pub fn enter(&self) -> InFlight<'_> {
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        // Pairs with the fence in `quiet_for`: either the drain sees this
        // request in flight, or this request sees the node draining.
        fence(Ordering::SeqCst);
        InFlight(self)
    }

    /// Records a confirmation given now; called before its request leaves
    /// the in-flight count.
    pub fn confirmed(&self) {
        *self.last.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
    }

    /// Counts a request answered expired: it waited for a worker past the
    /// time its asker gave it, and copied nothing.
    pub fn expired(&self) {
        self.expired.fetch_add(1, Ordering::Relaxed);
    }

    /// The answers given since start, by outcome and class.
    #[must_use]
    pub fn answers(&self) -> &super::Answers {
        &self.answers
    }

    /// Requests answered expired since start.
    #[must_use]
    pub fn expired_count(&self) -> u64 {
        self.expired.load(Ordering::Relaxed)
    }

    /// `None` while a request is in flight; else how long since the last
    /// confirmation (`Duration::MAX` if none).
    #[must_use]
    pub fn quiet_for(&self) -> Option<Duration> {
        // Pairs with the fence in `enter`, after the drain set its flag.
        fence(Ordering::SeqCst);
        if self.in_flight.load(Ordering::SeqCst) > 0 {
            return None;
        }
        let last = *self.last.lock().unwrap_or_else(PoisonError::into_inner);
        Some(last.map_or(Duration::MAX, |at| at.elapsed()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // docs/specs/ebs-drain AC-10
    #[test]
    fn a_request_is_in_flight_until_its_answer_and_a_confirmation_restarts_the_quiet() {
        let activity = Activity::default();
        assert_eq!(activity.quiet_for(), Some(Duration::MAX));
        let flight = activity.enter();
        let second = activity.enter();
        assert_eq!(activity.quiet_for(), None);
        activity.confirmed();
        drop(flight);
        assert_eq!(activity.quiet_for(), None, "one still in flight");
        drop(second);
        assert!(
            activity
                .quiet_for()
                .is_some_and(|q| q < Duration::from_secs(5))
        );
    }
}
