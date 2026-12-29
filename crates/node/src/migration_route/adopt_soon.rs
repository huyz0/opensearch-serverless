//! Failed runs a node resumes on its own: when one is due, by its
//! reason and attempts, and the queue the adopter takes them from.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;
use std::time::Duration;

use super::{MAX_AGAIN, RETRY_MAX};

/// When a run that failed for `reason`, resumed on its own `attempts`
/// times already, is resumed again, given the most attempts and the first
/// wait: never once the most were made, or for a failure another try would
/// meet again. The wait doubles each attempt, to [`RETRY_MAX`].
pub(in crate::index_assemble::migration_route) fn retry_at(
    reason: &str,
    attempts: u32,
    (max, first): (u32, u64),
) -> Option<u64> {
    if attempts >= max || !crate::writer::migrate::run::may_pass(reason) {
        return None;
    }
    let wait = first
        .saturating_mul(1u64 << attempts.min(16))
        .min(u64::try_from(RETRY_MAX.as_millis()).unwrap_or(u64::MAX));
    Some(crate::writer::now_millis().saturating_add(wait))
}

/// Failed runs this node resumes on its own once due, by id: each with
/// when, and the tries made to resume it; and what wakes the adopter.
#[derive(Default)]
pub(crate) struct Soon {
    due: std::sync::Mutex<Vec<(u64, String, u32)>>,
    /// Set when the live processes changed, so a queued run's wake never
    /// stands in for a pass over the owned buckets.
    pub(super) members: AtomicBool,
    pub(super) tell: std::sync::OnceLock<SyncSender<()>>,
}

impl Soon {
    /// Queues run `id` to be resumed at `at`, epoch milliseconds, keeping
    /// the tries made if it is queued already.
    pub(in crate::index_assemble::migration_route) fn add(&self, at: u64, id: &str) {
        let tries = self
            .due
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|(_, queued, _)| queued == id)
            .map_or(0, |(_, _, tries)| *tries);
        self.add_try(at, id, tries);
    }

    /// Asks for a pass over the owned buckets.
    pub(super) fn members_changed(&self) {
        self.members.store(true, Ordering::Release);
        self.wake();
    }

    /// Whether run `id` is queued here.
    pub(super) fn holds(&self, id: &str) -> bool {
        self.due
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .any(|(_, queued, _)| queued == id)
    }

    /// Wakes the adopter; a wake already sent covers this one.
    pub(in crate::index_assemble::migration_route) fn wake(&self) {
        if let Some(tell) = self.tell.get() {
            let _ = tell.try_send(());
        }
    }

    pub(super) fn add_try(&self, at: u64, id: &str, tries: u32) {
        {
            let mut due = self
                .due
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            due.retain(|(_, queued, _)| queued != id);
            if due.len() >= MAX_AGAIN {
                oss_obs::warn!(
                    "migration not queued to be resumed: the queue is full",
                    id = id
                );
                return;
            }
            // ALLOC: one entry a failed run here, bounded by MAX_AGAIN.
            due.push((at, id.to_owned(), tries));
        }
        self.wake();
    }

    /// The runs due by `now`, taken from the queue.
    pub(super) fn take_due(&self, now: u64) -> Vec<(String, u32)> {
        let mut due = self
            .due
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (ready, later): (Vec<_>, Vec<_>) = due.drain(..).partition(|(at, _, _)| *at <= now);
        *due = later;
        ready
            .into_iter()
            .map(|(_, id, tries)| (id, tries))
            .collect()
    }

    /// How long until the next run is due, if any is queued.
    pub(super) fn next(&self, now: u64) -> Option<Duration> {
        let due = self
            .due
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        due.iter()
            .map(|(at, _, _)| Duration::from_millis(at.saturating_sub(now)))
            .min()
    }
}

#[cfg(test)]
mod tests {
    use super::{RETRY_MAX, Soon, retry_at};

    #[test]
    fn a_failure_that_may_pass_is_due_after_a_wait_that_doubles() {
        let reason = "[src][0] was let go";
        let now = crate::writer::now_millis();
        let first = retry_at(reason, 0, (3, 1_000)).expect("due");
        assert!((now + 1_000..now + 2_000).contains(&first), "{first}");
        let third = retry_at(reason, 2, (3, 1_000)).expect("due");
        assert!(third >= now + 4_000, "{third}");
        assert_eq!(retry_at(reason, 3, (3, 1_000)), None, "the most made");
        assert_eq!(retry_at(reason, 0, (0, 1_000)), None, "none at 0");
        let capped = retry_at(reason, 40, (100, 1_000)).expect("due");
        let most = u64::try_from(RETRY_MAX.as_millis()).expect("fits");
        assert!(capped <= crate::writer::now_millis() + most, "{capped}");
    }

    #[test]
    fn a_failure_another_try_meets_again_is_never_due() {
        for reason in [
            "the check before the cutover failed: source [s] has 3",
            "another migration into [t] started, which ended this one",
            "the migration panicked",
            "the target refused a migrated document (400): mapper_parsing_exception",
            "[src][0]: the target bulk failed (404): no such index [dst]",
            "[src][0] is on node disks: it cannot be migrated yet",
            "[d1] has a source that is not UTF-8",
            "source [src] was deleted",
            "the target refused a migrated document (500): migration_sealed_exception: sealed",
        ] {
            assert_eq!(retry_at(reason, 0, (3, 1_000)), None, "{reason}");
        }
        for reason in [
            "the target refused a migrated document (429): too many",
            "the target refused a migrated document (503): unavailable",
            "[src][0]: the target bulk failed (429): too many requests",
            "[src][0]: the pin on its log records passed its time",
            "[src][0] was let go while it was migrated",
        ] {
            assert!(retry_at(reason, 0, (3, 1_000)).is_some(), "{reason}");
        }
    }

    #[test]
    fn the_queue_hands_over_what_is_due_once() {
        let soon = Soon::default();
        assert_eq!(soon.next(0), None);
        soon.add(100, "a");
        soon.add(50, "b");
        soon.add_try(90, "a", 3);
        soon.add(70, "a");
        assert_eq!(soon.next(10), Some(std::time::Duration::from_millis(40)));
        assert_eq!(soon.take_due(60), [("b".to_owned(), 0)]);
        soon.add_try(200, "c", 2);
        assert_eq!(
            soon.take_due(70),
            [("a".to_owned(), 3)],
            "queued once, its tries kept"
        );
        assert_eq!(soon.take_due(300), [("c".to_owned(), 2)]);
        assert_eq!(soon.next(0), None);
    }

    #[test]
    fn a_full_queue_takes_no_more_and_keeps_what_it_holds() {
        let soon = Soon::default();
        for n in 0..super::MAX_AGAIN {
            soon.add(5, &format!("r{n}"));
        }
        soon.add(5, "one-more");
        let due = soon.take_due(5);
        assert_eq!(due.len(), super::MAX_AGAIN);
        assert!(due.iter().all(|(id, _)| id != "one-more"));
    }

    #[test]
    fn a_change_of_members_is_kept_however_many_runs_wake_the_adopter() {
        let soon = Soon::default();
        let (tell, told) = std::sync::mpsc::sync_channel(1);
        assert!(soon.tell.set(tell).is_ok());
        for n in 0..8 {
            soon.add(5, &format!("r{n}"));
        }
        soon.members_changed();
        assert!(told.try_recv().is_ok());
        assert!(
            soon.members
                .swap(false, std::sync::atomic::Ordering::AcqRel)
        );
    }
}
