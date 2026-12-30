//! A follower node's pull of a shared leader bucket from the bucket's
//! poller (docs/specs/replication AC-23): the live member that ranks first
//! for `replication-leader-<alias>-<bucket>` answers from its own read of
//! the bucket's manifest, so the K nodes following one bucket make one GET
//! an interval between them. A node that is the poller asks itself; with
//! no poller, an answer that sends it to read, or an ask that fails, the
//! node reads the bucket itself (AC-22).

use std::collections::HashMap;
use std::sync::Arc;

use oss_meta::{NOT_A_MEMBER, RestoreError, Seen};
use oss_transport::actions::leader_poll::{Asked, LeaderPollRequest, LeaderPollResponse, Member};
use oss_transport::stream::TaskId;

use super::super::ReplicationService;
use super::step::Job;
use crate::writer::migrate::follow::Follow;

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
    /// The answer as a pull, `None` when the follower reads the bucket
    /// itself: the poller said so, or could not read a member.
    pub(super) fn of_answer(answer: LeaderPollResponse) -> Option<Self> {
        let LeaderPollResponse::Changed {
            generation,
            members,
        } = answer
        else {
            return None;
        };
        if members
            .iter()
            .any(|(_, member)| matches!(member, Member::Unreadable(_)))
        {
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
            Some(Member::NotAMember) => Found::Commit(Err(RestoreError::Unsupported(NOT_A_MEMBER))),
            // Never kept: an answer with one is read here instead.
            Some(Member::Unreadable(_)) => Found::Unchanged,
        }
    }
}

/// The ask for `follows` of `bucket` of remote `alias`: each leader once,
/// with the digest of its commit when every follow of it saw that commit
/// and its follower, so its step would read nothing more.
pub(super) fn ask<'f>(
    (alias, bucket): (&str, &str),
    follows: impl Iterator<Item = (&'f str, &'f Seen)>,
) -> LeaderPollRequest {
    // ALLOC: one entry a leader asked about, at most the follows held of the bucket.
    let mut seen: Vec<Asked> = Vec::new();
    for (uuid, last) in follows {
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
    }
}

/// The name a leader bucket's poller is ranked for.
fn poller_role(alias: &str, bucket: &str) -> String {
    // ALLOC: one name a pull.
    format!("replication-leader-{alias}-{bucket}")
}

impl ReplicationService {
    /// Asks the poller of `job`'s leader bucket for `job`'s and `mates`'
    /// members; `None` when this node reads the bucket itself.
    pub(super) fn pull(&self, job: &Job, mates: &[(Arc<Follow>, Seen)]) -> Option<Pulled> {
        let bucket = job.follow.leader_bucket.as_deref()?;
        let live = self.fleet.as_ref()?.get();
        let role = poller_role(&job.follow.leader_alias, bucket);
        let poller = oss_cluster::placement::reapers_for(&role, live.iter(), 1)
            .first()
            .map(|n| (*n).to_owned())?;
        let follows = std::iter::once((&*job.follow.leader_uuid, &job.seen)).chain(
            mates
                .iter()
                .map(|(follow, seen)| (&*follow.leader_uuid, seen)),
        );
        let ask = ask((&job.follow.leader_alias, bucket), follows);
        let answer = if poller == self.node {
            self.leader_poll(&ask)
        } else {
            match self.role.leader_poll_remote(&poller, &ask) {
                Ok(answer) => answer,
                Err(e) => {
                    oss_obs::debug!(
                        "leader poller not reached",
                        poller = poller.as_str(),
                        reason = e.as_str()
                    );
                    return None;
                }
            }
        };
        Pulled::of_answer(answer)
    }
}

#[cfg(test)]
#[path = "pull_tests.rs"]
mod tests;
