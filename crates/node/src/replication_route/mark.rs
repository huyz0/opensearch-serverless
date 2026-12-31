//! A follow's registry entry marked paused or active again
//! (`docs/specs/replication` AC-24), and the state a follow that cannot go
//! on ends in (AC-25).
//!
//! The entry is what a read of its bucket goes by: a paused entry is
//! skipped without reading its record, an active one has its record read.
//! So a mark is never left `paused` over a record that is not: a paused
//! mark reads the record again after it and marks the entry active once
//! more when the record moved (a resume raced it) or could not be read,
//! since an active entry over a paused record costs one record read and is
//! put right by it, while a paused entry over a syncing record is never
//! read again.

use super::ReplicationService;
use super::stream::same_follow;
use crate::writer::migrate::bucket;
use crate::writer::migrate::follow::{self, Follow, State, Why};

/// What the reason of a follow a step paused begins with, as stock's.
pub(super) const AUTO_PAUSED: &str = "AutoPaused: ";

/// The state a follow that cannot go on for `why` ends in, and its reason:
/// paused, as stock's is, to be resumed once what stopped it passes;
/// failed when its follower is gone, which nothing resumes into.
pub(super) fn ends_as(why: Why, text: String) -> (State, String) {
    if why == Why::FollowerGone {
        return (State::Failed, text);
    }
    // ALLOC: one reason a follow paused.
    (State::Paused, format!("{AUTO_PAUSED}{text}"))
}

/// Marks `follow`'s entry through `mark` (`true` paused, `false` active).
/// A paused mark then asks `read` for the record and marks the entry
/// active again unless it is still `follow`, paused; a read that fails
/// marks it active too, and the read's error is returned.
pub(super) fn mark_entry(
    mark: &dyn Fn(bool) -> Result<(), String>,
    read: &dyn Fn() -> Result<Option<Follow>, String>,
    follow: &Follow,
    paused: bool,
) -> Result<(), String> {
    mark(paused)?;
    if !paused {
        return Ok(());
    }
    let still = match read() {
        Ok(still) => still,
        Err(e) => {
            // Not known to be paused: the entry is left where a read of its
            // bucket reads the record.
            let _ = mark(false);
            return Err(e);
        }
    };
    let paused_now = still.is_some_and(|r| r.state == State::Paused && same_follow(&r, follow));
    if paused_now {
        return Ok(());
    }
    mark(false)
}

impl ReplicationService {
    /// Marks `follow`'s registry entry paused, or active again, as
    /// [`mark_entry`] does: a page walk and at most one write a mark, and
    /// one GET of the record after a paused one.
    pub(super) fn mark_paused(&self, follow: &Follow, paused: bool) -> Result<(), String> {
        let count = self.bucket_count()?;
        let root = bucket::replications(&self.base);
        let key = (follow.follower.as_str(), follow.started_millis);
        let mark = |paused| bucket::mark_paused(&*self.store, &root, count, key, paused);
        let read =
            || follow::read(&*self.store, &self.base, &follow.follower).map(|r| r.map(|(r, _)| r));
        mark_entry(&mark, &read, follow, paused)
    }

    /// [`Self::mark_paused`], a failure logged: a mark the stream makes is
    /// put right when its bucket's server next reads the record.
    pub(super) fn mark_paused_or_warn(&self, follow: &Follow, paused: bool) {
        if let Err(e) = self.mark_paused(follow, paused) {
            oss_obs::warn!(
                "replication entry not marked",
                index = follow.follower.as_str(),
                paused = paused,
                reason = e.as_str()
            );
        }
    }
}

#[cfg(test)]
#[path = "mark_tests.rs"]
mod tests;
