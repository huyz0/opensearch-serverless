//! One step of one followed shard (docs/specs/replication AC-18, AC-20):
//! a poll on the worker thread, which reads the leader's commit and hands
//! the shard to a copy when there is anything to copy, and a copy on a
//! thread of its own, which copies the new files and lands them.

use std::cell::Cell;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_meta::{CopyBuffers, FollowCopy, Followed, NOT_A_MEMBER, RestoreError, Seen};

use super::super::ReplicationService;
use super::held::Came;
use crate::doc_route::scratch::{Detached, Scratch};
use crate::writer::migrate::follow::{Follow, Why};

/// The bytes of each copy buffer.
const COPY_BYTES: usize = 1 << 20;
/// The most a follower or leader commit register holds, as the writer reads it.
pub(super) const MANIFEST_BYTES: usize = 4 << 20;
/// How often a copy in progress reads its record, to stop with a stop.
const RECHECK_MILLIS: u64 = 5_000;

/// What a step of a shard takes from what the worker holds.
pub(super) struct Job {
    pub(super) follow: Arc<Follow>,
    pub(super) copy: Arc<FollowCopy>,
    pub(super) shard: u32,
    pub(super) seen: Seen,
}

/// What a step came to.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    /// Schedule it again.
    Came(Came),
    /// The leader shard has no commit: schedule it again as an idle step.
    /// The first after the follow is taken on asks whether its leader is
    /// still there.
    NoCommit,
    /// The leader is not a member of the bucket the follow reads, with
    /// why: its descriptor says whether it moved, or the follow pauses.
    NotAMember(String),
    /// Files are to copy: hand it to a copy, which may make the follower's
    /// first manifest only with `may_create`.
    Copy { may_create: bool },
    /// The follow was stopped or replaced: drop it.
    Ended,
    /// The follow cannot go on, for this kind of reason and why: drop it
    /// and write it paused, or failed when its follower is gone.
    Failed(Why, String),
    /// A failure that may pass, of this kind: back off as an idle step.
    Passing(kind::Kind),
}

/// The kinds of failure that may pass, as a record's reason names them.
pub(super) mod kind {
    use crate::writer::migrate::follow::Why;

    /// A kind of passing failure: its code and its text.
    pub(crate) type Kind = (Why, &'static str);

    pub(crate) const STORE: Kind = (Why::RetryingStore, "retrying: the object store failed");
    pub(crate) const CONFLICT: Kind = (
        Why::RetryingConflict,
        "retrying: another step moved the follower first",
    );
    pub(crate) const RECORD: Kind = (
        Why::RetryingRecord,
        "retrying: the follow's record could not be read",
    );
    pub(crate) const MEMORY: Kind = (
        Why::RetryingMemory,
        "retrying: no memory for the copy's buffers",
    );
    pub(crate) const REMOTE: Kind = (
        Why::RetryingRemote,
        "retrying: the leader's remote cannot be read",
    );
}

/// Why a follow whose follower is gone fails.
const FOLLOWER_GONE: &str = "the follower index was deleted or replaced";

/// The follower manifest reads a step made, from what it came to, what the
/// step before it saw (`held`) and what it saw: none when the leader had no
/// commit or its commit was the one remembered with the follower seen.
fn follower_reads(step: &Result<Followed, RestoreError>, held: &Seen, seen: &Seen) -> u64 {
    match step {
        Ok(Followed::NoCommit) => 0,
        Ok(Followed::Unchanged { .. }) if held.follower.is_some() && held.leader == seen.leader => {
            0
        }
        _ => 1,
    }
}

/// The outcome of a step that failed with `e`.
pub(super) fn failed(e: RestoreError) -> Outcome {
    match e {
        RestoreError::Conflict { .. } => Outcome::Passing(kind::CONFLICT),
        // A leader file retired between its commit's read and its copy is
        // a store miss too: the next step reads the newer commit.
        RestoreError::Blob(_) | RestoreError::Meta(_) => Outcome::Passing(kind::STORE),
        RestoreError::Cancelled => Outcome::Ended,
        // ALLOC: error path; one message.
        e @ RestoreError::Unsupported(NOT_A_MEMBER) => Outcome::NotAMember(e.to_string()),
        // ALLOC: error path; one message.
        e => Outcome::Failed(Why::StepFailed, e.to_string()),
    }
}

impl ReplicationService {
    /// Polls `job`'s shard: the leader's commit, and while the shard is
    /// unchanged nothing more. Anything to copy or land is handed to a copy
    /// rather than done here. The outcome, what the step saw, and the
    /// requests it made.
    pub(super) fn poll(&self, job: &Job, buf: &mut [u8]) -> (Outcome, Seen, u64) {
        self.poll_from(job, None, buf)
    }

    /// [`Self::poll`] from the leader commit `given`, as one read of the
    /// leader's bucket found it, or read here when `None`: a given commit
    /// costs no request of this step's own.
    pub(super) fn poll_from(
        &self,
        job: &Job,
        given: Option<Option<(Vec<u8>, u64)>>,
        buf: &mut [u8],
    ) -> (Outcome, Seen, u64) {
        let handed = Cell::new(false);
        let hand = || {
            handed.set(true);
            true
        };
        let land = || {
            handed.set(true);
            false
        };
        let mut seen = job.seen;
        let shards = (
            (
                &*job.follow.leader_index,
                &*job.follow.leader_uuid,
                job.shard,
            ),
            (&*job.follow.follower, &*job.follow.follower_uuid, job.shard),
        );
        let mut none = CopyBuffers {
            read: &mut [],
            write: &mut [],
        };
        let leader_read = u64::from(given.is_none());
        let step = match given {
            None => {
                job.copy
                    .follow_shard_seen(shards, buf, &mut none, (&hand, &land), &mut seen, false)
            }
            Some(commit) => job.copy.follow_shard_given(
                shards,
                commit,
                buf,
                &mut none,
                (&hand, &land),
                &mut seen,
                false,
            ),
        };
        // A step whose leader commit is the one remembered, or that found
        // none, read only that; any other read the follower's manifest too.
        let reads = leader_read.saturating_add(follower_reads(&step, &job.seen, &seen));
        let outcome = match step {
            Ok(Followed::NoCommit) => Outcome::NoCommit,
            Ok(Followed::Unchanged { .. }) => Outcome::Came(Came::Idle),
            Ok(Followed::Landed { .. }) => Outcome::Came(Came::Landed),
            Ok(Followed::NoFollower) => {
                return (
                    self.no_follower(&job.follow, buf),
                    seen,
                    reads.saturating_add(1),
                );
            }
            Err(RestoreError::Cancelled) if handed.get() => Outcome::Copy { may_create: false },
            Err(e) => failed(e),
        };
        (outcome, seen, reads)
    }

    /// A step found no follower manifest: one descriptor read says whether
    /// the follower is still the index this follow made, which has never
    /// been copied into (its leader had published nothing), or is gone.
    fn no_follower(&self, follow: &Follow, buf: &mut [u8]) -> Outcome {
        match self.descriptors.get(&follow.follower, buf) {
            Ok(Some(record)) if *record.uuid == *follow.follower_uuid => {
                Outcome::Copy { may_create: true }
            }
            // ALLOC: error path; one message.
            Ok(_) => Outcome::Failed(Why::FollowerGone, FOLLOWER_GONE.to_owned()),
            Err(_) => Outcome::Passing(kind::STORE),
        }
    }

    /// Copies `job`'s shard and lands it, asking the record just before:
    /// the outcome, and what the step saw.
    pub(super) fn copy_step(&self, job: &Job, may_create: bool) -> (Outcome, Seen) {
        let record = &*job.follow;
        let mut scratch = Detached::new(self.budget.clone());
        let held = COPY_BYTES.saturating_mul(2).saturating_add(MANIFEST_BYTES);
        if scratch.reserve(held).is_err() {
            return (Outcome::Passing(kind::MEMORY), Seen::default());
        }
        // ALLOC: two copy buffers and one register buffer a copy, reserved above.
        let (mut read, mut write) = (vec![0u8; COPY_BYTES], vec![0u8; COPY_BYTES]);
        let mut manifest = vec![0u8; MANIFEST_BYTES];
        let unread = Cell::new(false);
        // A node whose own lease lapsed lands nothing, and steps again later.
        let lapsed = Cell::new(false);
        let ask = || {
            if !self.role.lease_standing() {
                lapsed.set(true);
                return false;
            }
            match self.still_following(record) {
                Ok(following) => following,
                Err(_) => {
                    unread.set(true);
                    false
                }
            }
        };
        let checked = Cell::new(Instant::now());
        let cancel = || {
            if checked.get().elapsed() < Duration::from_millis(RECHECK_MILLIS) {
                return false;
            }
            checked.set(Instant::now());
            !ask()
        };
        let mut seen = Seen::default();
        let step = job.copy.follow_shard_seen(
            (
                (&record.leader_index, &record.leader_uuid, job.shard),
                (&record.follower, &record.follower_uuid, job.shard),
            ),
            &mut manifest,
            &mut CopyBuffers {
                read: &mut read,
                write: &mut write,
            },
            (&cancel, &ask),
            &mut seen,
            may_create,
        );
        let outcome = match step {
            Ok(Followed::Landed { term, manifest, .. }) => {
                // The files the landed manifest drops are the janitor's to
                // judge; its readers move to it at once.
                let (name, uuid) = (&record.follower, &record.follower_uuid);
                self.role.follow_landed(name, uuid, job.shard, term);
                self.role.follow_published(name, uuid, job.shard, &manifest);
                Outcome::Came(Came::Landed)
            }
            Ok(Followed::NoFollower) => self.no_follower(record, &mut manifest),
            Ok(_) => Outcome::Came(Came::Idle),
            Err(RestoreError::Cancelled) if lapsed.get() => Outcome::Came(Came::Idle),
            Err(RestoreError::Cancelled) if unread.get() => Outcome::Passing(kind::RECORD),
            Err(e) => failed(e),
        };
        (outcome, seen)
    }
}

#[cfg(test)]
mod tests {
    use oss_blob::BlobError;
    use oss_meta::RestoreError;

    use oss_meta::{Followed, Seen};

    use super::{Outcome, failed, follower_reads, kind};

    #[test]
    fn a_step_reads_the_follower_unless_nothing_moved() {
        let held = Seen {
            leader: Some([1; 16]),
            follower: Some((3, 1)),
            generation: None,
        };
        let unchanged = Ok(Followed::Unchanged { term: 1 });
        assert_eq!(follower_reads(&Ok(Followed::NoCommit), &held, &held), 0);
        assert_eq!(follower_reads(&unchanged, &held, &held), 0);
        let other = Seen {
            leader: Some([2; 16]),
            ..held
        };
        assert_eq!(follower_reads(&unchanged, &held, &other), 1);
        let unseen = Seen {
            follower: None,
            ..held
        };
        assert_eq!(follower_reads(&unchanged, &unseen, &held), 1);
        assert_eq!(follower_reads(&Ok(Followed::NoFollower), &held, &held), 1);
    }

    #[test]
    fn failures_that_may_pass_are_told_from_those_that_end_the_follow() {
        assert_eq!(
            failed(RestoreError::Conflict { shard: 0 }),
            Outcome::Passing(kind::CONFLICT)
        );
        assert_eq!(
            failed(RestoreError::Blob(BlobError::NotFound)),
            Outcome::Passing(kind::STORE)
        );
        assert_eq!(failed(RestoreError::Cancelled), Outcome::Ended);
        assert!(matches!(
            failed(RestoreError::Unsupported(oss_meta::NOT_A_MEMBER)),
            Outcome::NotAMember(_)
        ));
        assert!(matches!(
            failed(RestoreError::Unsupported("no")),
            Outcome::Failed(super::Why::StepFailed, _)
        ));
    }
}
