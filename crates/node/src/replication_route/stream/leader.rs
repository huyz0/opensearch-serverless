//! Whether a follow's leader is still the index it follows
//! (docs/specs/replication AC-26): one read of the leader's descriptor,
//! made when a shard finds no leader commit for the first time since the
//! follow was taken on, when the leader is not a member of the bucket the
//! follow reads, and when the follow has landed nothing for
//! `leader_check_millis`. A leader deleted, or replaced by a new index under
//! its name, pauses the follow; a leader that moved into or out of a shared
//! bucket is followed to its new place.

use std::sync::Arc;

use oss_replication::{LeaderIndex, RemoteError, RemoteStore};

use super::super::ReplicationService;
use super::super::settings::Tuning;
use super::held::{Came, Held};
use super::settle::same_follow;
use super::step::{Outcome, kind};
use crate::writer::migrate::follow::{self, Follow, State, Why};

/// Steps in a row that may find the leader not a member of its bucket with
/// no other place named before the follow pauses: a move may drop the
/// member before its descriptor names the new place, and a remote may fail
/// for a while.
const NOT_MEMBER_TRIES: u8 = 3;

/// What a read of a follow's leader descriptor found.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Found {
    /// The leader is the index the follow follows, where it reads it.
    Same,
    /// The follow cannot go on, for this kind of reason and why.
    Gone(Why, String),
    /// The leader is the same index, now in this shared bucket, or in
    /// shard registers of its own when none.
    Moved(Option<String>),
    /// The descriptor could not be read.
    Unread,
}

/// What `read`, a read of `follow`'s leader descriptor, says of the leader.
pub(super) fn verdict(follow: &Follow, read: Result<LeaderIndex, RemoteError>) -> Found {
    let leader = &follow.leader_index;
    match read {
        Err(RemoteError::Missing) => Found::Gone(
            Why::LeaderDeleted,
            // ALLOC: one reason a follow paused.
            format!("the leader index [{leader}] was deleted"),
        ),
        Err(RemoteError::OnNodeDisks) => Found::Gone(
            Why::StepFailed,
            // ALLOC: as above.
            format!("the leader index [{leader}] now keeps its segments on node disks (ebs)"),
        ),
        Err(RemoteError::Store(_) | RemoteError::Format(_)) => Found::Unread,
        Ok(read) if read.uuid != follow.leader_uuid => Found::Gone(
            Why::LeaderReplaced,
            // ALLOC: as above.
            format!(
                "the leader index [{leader}] was deleted and created again: stop the follow and start it again"
            ),
        ),
        Ok(read) if read.number_of_shards != follow.shards => Found::Gone(
            Why::StepFailed,
            // ALLOC: as above.
            format!(
                "the leader index [{leader}] now has {} shards, not {}",
                read.number_of_shards, follow.shards
            ),
        ),
        Ok(read) if read.bucket != follow.leader_bucket => Found::Moved(read.bucket),
        Ok(_) => Found::Same,
    }
}

/// Whether a step of `held` that came to `outcome` at `now` has its leader
/// checked, with `every` the most a follow lands nothing before one; the
/// clock and the first no-commit check are kept on `held`.
pub(super) fn due(held: &mut Held, outcome: &Outcome, now: u64, every: u64) -> bool {
    if !matches!(outcome, Outcome::NotAMember(_)) {
        held.not_member = 0;
    }
    match outcome {
        Outcome::NotAMember(_) => true,
        Outcome::Came(Came::Landed) => {
            held.leader_at = now;
            false
        }
        Outcome::NoCommit if !held.no_commit_checked => {
            held.no_commit_checked = true;
            held.leader_at = now;
            true
        }
        Outcome::Came(Came::Idle) | Outcome::NoCommit | Outcome::Passing(_)
            if now.saturating_sub(held.leader_at) >= every =>
        {
            held.leader_at = now;
            true
        }
        _ => false,
    }
}

/// What a step that came to `outcome` comes to once its leader check found
/// `found`, and the place to re-point the follow to, if it moved;
/// `retries` is whether a step that found the leader not a member, with no
/// other place named, is tried again rather than paused.
pub(super) fn after_check(
    outcome: Outcome,
    found: Found,
    retries: bool,
) -> (Outcome, Option<Option<String>>) {
    match (found, outcome) {
        (Found::Gone(why, text), _) => (Outcome::Failed(why, text), None),
        // The follow is held again at its new place: idle until then.
        (Found::Moved(bucket), Outcome::NotAMember(_) | Outcome::NoCommit) => {
            (Outcome::Came(Came::Idle), Some(bucket))
        }
        (Found::Moved(bucket), outcome) => (outcome, Some(bucket)),
        // Not known to have moved: asked again at its next step, a few
        // times, then paused.
        (Found::Unread | Found::Same, Outcome::NotAMember(_)) if retries => {
            (Outcome::Passing(kind::REMOTE), None)
        }
        (_, outcome) => (outcome, None),
    }
}

impl ReplicationService {
    /// `outcome`, of a step of `follow` at `now`, once its leader was
    /// checked when a check is due: one GET, drawn from the budget.
    pub(super) fn leader_checked(
        &self,
        follow: &Arc<Follow>,
        outcome: Outcome,
        tuning: &Tuning,
        now: u64,
    ) -> Outcome {
        let checks = {
            let mut inner = self.stream.lock();
            match inner.table.get_mut(&follow.follower) {
                Some(held) if same_follow(&held.follow, follow) => {
                    let due = due(held, &outcome, now, tuning.leader_check);
                    let retries = held.not_member < NOT_MEMBER_TRIES;
                    if due && matches!(outcome, Outcome::NotAMember(_)) {
                        held.not_member = held.not_member.saturating_add(1);
                    }
                    due.then_some(retries)
                }
                _ => None,
            }
        };
        let Some(retries) = checks else {
            return outcome;
        };
        let found = self.leader_found(follow);
        self.stream.lock().budget.spend(1, tuning.rate);
        let (outcome, moved) = after_check(outcome, found, retries);
        if let Some(bucket) = moved {
            let repointed = self.repoint(follow, bucket);
            let mut inner = self.stream.lock();
            inner.budget.spend(2, tuning.rate);
            // A re-point that failed is tried again at the next step, not
            // a check period later.
            if repointed.is_err()
                && let Some(held) = inner.table.get_mut(&follow.follower)
                && same_follow(&held.follow, follow)
            {
                held.leader_at = 0;
            }
        }
        outcome
    }

    /// Reads `follow`'s leader descriptor: what it says of the leader.
    fn leader_found(&self, follow: &Follow) -> Found {
        let Some((_, store, base)) = self.leader(&follow.leader_alias) else {
            return Found::Unread;
        };
        let read =
            RemoteStore::new(store, &base).and_then(|r| r.index_descriptor(&follow.leader_index));
        verdict(follow, read)
    }

    /// Re-points `follow`, still syncing, at its leader's new place, at the
    /// next epoch: one GET and one conditional PUT, then the worker reads
    /// it again and holds it there. Whether it moved the record, or the
    /// store's error.
    fn repoint(&self, follow: &Follow, bucket: Option<String>) -> Result<bool, String> {
        let moved = follow::read(&*self.store, &self.base, &follow.follower).and_then(|read| {
            let Some((record, generation)) = read else {
                return Ok(false);
            };
            if !same_follow(&record, follow) || record.state != State::Syncing {
                return Ok(false);
            }
            let next = Follow {
                leader_bucket: bucket,
                epoch: record.epoch.saturating_add(1),
                ..record
            };
            follow::swap(&*self.store, &self.base, generation, &next).map(|at| at.is_some())
        });
        match &moved {
            Ok(true) => {
                oss_obs::info!(
                    "replication leader moved: following it there",
                    index = follow.follower.as_str()
                );
                self.stream.nudged(&follow.follower);
            }
            Ok(false) => {}
            Err(e) => oss_obs::warn!(
                "replication leader moved: record not written",
                index = follow.follower.as_str(),
                reason = e.as_str()
            ),
        }
        moved
    }
}

#[cfg(test)]
#[path = "leader_tests.rs"]
mod tests;
