//! A follower node's pull of a shared leader bucket from the bucket's
//! poller (docs/specs/replication AC-23): the live member that ranks first
//! for `replication-leader-<alias>-<bucket>` answers from its own read of
//! the bucket's manifest, so the K nodes following one bucket make one GET
//! an interval between them. A node that is the poller asks itself; with
//! no poller, an answer that sends it to read, or an ask that fails, the
//! node reads the bucket itself (AC-22).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use oss_meta::{NOT_A_MEMBER, RestoreError, Seen};
use oss_transport::actions::leader_poll::{Asked, LeaderPollRequest, LeaderPollResponse, Member};
use oss_transport::stream::TaskId;

use super::super::ReplicationService;
use super::step::Job;
use crate::writer::migrate::follow::Follow;

/// How long a poller that could not be asked is not asked again.
const UNREACHED_MILLIS: u64 = 30_000;
/// The most pollers remembered as not reached.
const MAX_UNREACHED: usize = 1_024;

/// Pollers this node could not ask, each with when it is asked again.
#[derive(Default)]
pub(super) struct Unreached {
    until: Mutex<HashMap<String, u64>>,
}

impl Unreached {
    /// Whether `node` is not to be asked at `now`.
    fn holds(&self, node: &str, now: u64) -> bool {
        let until = self.until.lock().unwrap_or_else(PoisonError::into_inner);
        until.get(node).is_some_and(|at| now < *at)
    }

    /// Remembers that `node` could not be asked at `now`.
    fn mark(&self, node: &str, now: u64) {
        let mut until = self.until.lock().unwrap_or_else(PoisonError::into_inner);
        until.retain(|_, at| now < *at);
        if until.len() < MAX_UNREACHED {
            // ALLOC: one name a poller not reached, at most MAX_UNREACHED.
            until.insert(node.to_owned(), now.saturating_add(UNREACHED_MILLIS));
        }
    }
}

/// A member's commit, `None` before its first, at the generation read.
pub(super) type Commit = Result<Option<(Vec<u8>, u64)>, RestoreError>;

/// What a pull says of one member.
#[derive(Debug)]
pub(super) enum Found {
    /// Its commit is the one the follow's last step saw, follower seen.
    Unchanged,
    /// Its commit, as a read of the bucket here would find it.
    Commit(Commit),
}

/// A poller's answer: the members that moved.
#[derive(Debug)]
pub(super) struct Pulled {
    generation: u64,
    moved: HashMap<String, Member>,
}

impl Pulled {
    /// The answer to an ask that saw generation `floor`, as a pull;
    /// `None` when the follower reads the bucket itself: the poller said
    /// so, answered from an older read, could not read a member, or found
    /// a member gone, which a read here confirms before its follow fails.
    pub(super) fn of_answer(answer: LeaderPollResponse, floor: u64) -> Option<Self> {
        let LeaderPollResponse::Changed {
            generation,
            members,
        } = answer
        else {
            return None;
        };
        let doubtful =
            |member: &Member| matches!(member, Member::Unreadable(_) | Member::NotAMember);
        if generation < floor || members.iter().any(|(_, member)| doubtful(member)) {
            return None;
        }
        // ALLOC: one entry a member that moved, at most the members asked about.
        let moved = members.into_iter().collect();
        Some(Self { generation, moved })
    }

    /// What the pull says of member `uuid`: one not answered is unchanged.
    pub(super) fn of(&self, uuid: &str) -> Found {
        match self.moved.get(uuid) {
            None => Found::Unchanged,
            // ALLOC: one commit a member that moved, as a read here would make.
            Some(Member::Commit(commit)) => {
                Found::Commit(Ok(Some((commit.clone(), self.generation))))
            }
            Some(Member::NoCommit) => Found::Commit(Ok(None)),
            // Never kept: an answer with one is read here instead.
            Some(Member::NotAMember | Member::Unreadable(_)) => {
                Found::Commit(Err(RestoreError::Unsupported(NOT_A_MEMBER)))
            }
        }
    }
}

/// What a pull came to.
#[derive(Debug)]
pub(super) enum Pull {
    /// The poller's answer stands in for a read of the bucket here.
    Answered(Pulled),
    /// The poller is reading the bucket itself: asked again a pause later,
    /// that read usually answers.
    Busy,
    /// The node reads the bucket itself: `asked` when it asked a poller,
    /// which said no, answered from an older read, or could not be asked.
    ReadHere { asked: bool },
}

/// The ask for `follows` of `bucket` of remote `alias`: each leader once,
/// with the digest of its commit when every follow of it saw that commit
/// and its follower, so its step would read nothing more; and the newest
/// generation of the bucket any of them was stepped from.
pub(super) fn ask<'f>(
    (alias, bucket): (&str, &str),
    follows: impl Iterator<Item = (&'f str, &'f Seen)>,
) -> LeaderPollRequest {
    // ALLOC: one entry a leader asked about, at most the follows held of the bucket.
    let mut seen: Vec<Asked> = Vec::new();
    let mut min_generation = 0;
    for (uuid, last) in follows {
        min_generation = min_generation.max(last.generation.unwrap_or(0));
        let digest = last.follower.and(last.leader);
        match seen.iter_mut().find(|asked| asked.uuid == uuid) {
            Some(asked) if asked.seen != digest => asked.seen = None,
            Some(_) => {}
            // ALLOC: one uuid a leader asked about.
            None => seen.push(Asked {
                uuid: uuid.to_owned(),
                seen: digest,
            }),
        }
    }
    LeaderPollRequest {
        parent: TaskId::default(),
        // ALLOC: one ask's names.
        alias: alias.to_owned(),
        bucket: bucket.to_owned(),
        members: seen,
        min_generation,
    }
}

/// The name a leader bucket's poller is ranked for.
fn poller_role(alias: &str, bucket: &str) -> String {
    // ALLOC: one name a pull.
    format!("replication-leader-{alias}-{bucket}")
}

impl ReplicationService {
    /// Asks the poller of `job`'s leader bucket for `job`'s and `mates'`
    /// members: what the pull came to, and the requests this node made to
    /// the store for it.
    pub(super) fn pull(&self, job: &Job, mates: &[(Arc<Follow>, Seen)], on: bool) -> (Pull, u64) {
        let here = Pull::ReadHere { asked: false };
        let Some(bucket) = job.follow.leader_bucket.as_deref().filter(|_| on) else {
            return (here, 0);
        };
        let Some(fleet) = self.fleet.as_ref() else {
            return (here, 0);
        };
        let live = fleet.get();
        let role = poller_role(&job.follow.leader_alias, bucket);
        let Some(poller) = oss_cluster::placement::reapers_for(&role, live.iter(), 1)
            .first()
            .map(|n| (*n).to_owned())
        else {
            return (here, 0);
        };
        let (pulled, requests, busy) = self.pull_from(job, mates, (&poller, bucket));
        let pull = match (pulled, busy) {
            (Some(pulled), _) => Pull::Answered(pulled),
            (None, true) => Pull::Busy,
            (None, false) => Pull::ReadHere { asked: true },
        };
        (pull, requests)
    }

    /// [`Self::pull`] from `poller`, the designated poller of `bucket`,
    /// and whether a no came from a poller busy reading the bucket.
    fn pull_from(
        &self,
        job: &Job,
        mates: &[(Arc<Follow>, Seen)],
        (poller, bucket): (&str, &str),
    ) -> (Option<Pulled>, u64, bool) {
        let now = crate::clock::now_millis();
        if self.stream.unreached.holds(poller, now) {
            return (None, 0, false);
        }
        let follows = std::iter::once((&*job.follow.leader_uuid, &job.seen)).chain(
            mates
                .iter()
                .map(|(follow, seen)| (&*follow.leader_uuid, seen)),
        );
        let ask = ask((&job.follow.leader_alias, bucket), follows);
        let (answer, requests) = if poller == self.node {
            let (answer, read) = self.poll_answer(&ask, super::poller::Wait::ForRead);
            (answer, u64::from(read))
        } else {
            match self.role.leader_poll_remote(poller, &ask) {
                Ok(answer) => (answer, 0),
                Err(e) => {
                    self.stream.unreached.mark(poller, now);
                    oss_obs::info!(
                        "leader poller not reached; reading the bucket here",
                        poller = poller,
                        reason = e.as_str()
                    );
                    return (None, 0, false);
                }
            }
        };
        let busy = busy(&answer);
        (
            Pulled::of_answer(answer, ask.min_generation),
            requests,
            busy,
        )
    }
}

/// Whether `answer` is a poller's no while it reads the bucket itself.
fn busy(answer: &LeaderPollResponse) -> bool {
    matches!(answer, LeaderPollResponse::ReadYourself(why) if why == super::poller::BUSY)
}

#[cfg(test)]
#[path = "pull_tests.rs"]
mod tests;
