//! `LeaderChecker`: a follower pings its cluster manager every interval
//! and fails it after `retry_count` consecutive failed checks, or at once
//! when the connection drops or the manager answers that this node is
//! unhealthy.

use oss_transport::node::DiscoveryNode;
use oss_transport::stream::TaskId;

use super::outbox::{Outbox, Purpose};
use super::{CallFailure, same_node};
use crate::actions::LEADER_CHECK;
use crate::settings::{CheckSettings, Millis};
use crate::wire::LeaderCheckRequest;

/// The check of one leader (`CheckScheduler`).
#[derive(Debug)]
struct Check {
    leader: DiscoveryNode,
    generation: u64,
    failures: u32,
    next_at: Option<Millis>,
}

/// The leader checker's state.
#[derive(Debug, Default)]
pub(crate) struct LeaderChecker {
    current: Option<Check>,
    generation: u64,
}

/// What a step of the checker concluded.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Nothing changed.
    Fine,
    /// The leader failed; the follower becomes a candidate.
    Failed(&'static str),
}

impl LeaderChecker {
    pub(crate) fn leader(&self) -> Option<&DiscoveryNode> {
        self.current.as_ref().map(|check| &check.leader)
    }

    pub(crate) fn next_wake(&self) -> Option<Millis> {
        self.current.as_ref().and_then(|check| check.next_at)
    }

    /// `updateLeader`: stops checking the old leader, and checks the new
    /// one at once.
    pub(crate) fn update(
        &mut self,
        leader: Option<DiscoveryNode>,
        local: &DiscoveryNode,
        settings: &CheckSettings,
        now: Millis,
        out: &mut Outbox,
    ) -> Verdict {
        self.generation = self.generation.wrapping_add(1);
        self.current = leader.map(|leader| Check {
            leader,
            generation: self.generation,
            failures: 0,
            next_at: Some(now),
        });
        self.wake(local, settings, now, out)
    }

    /// Sends the check, if one is scheduled: the follower calls this only
    /// once [`LeaderChecker::next_wake`] is due.
    pub(crate) fn wake(
        &mut self,
        local: &DiscoveryNode,
        settings: &CheckSettings,
        now: Millis,
        out: &mut Outbox,
    ) -> Verdict {
        let Some(check) = self.current.as_mut() else {
            return Verdict::Fine;
        };
        if check.next_at.is_none() {
            return Verdict::Fine;
        }
        check.next_at = None;
        let request = LeaderCheckRequest {
            parent: TaskId::EMPTY,
            sender: local.clone(),
        };
        let sent = out.call(
            &check.leader,
            LEADER_CHECK,
            Purpose::LeaderCheck(check.generation),
            Some(now.saturating_add(settings.timeout)),
            |out| request.write(out),
        );
        let generation = check.generation;
        if sent.is_none() {
            return self.answered(generation, Err(CallFailure::TimedOut), settings, now);
        }
        Verdict::Fine
    }

    /// A check's answer.
    pub(crate) fn answered(
        &mut self,
        generation: u64,
        result: Result<(), CallFailure>,
        settings: &CheckSettings,
        now: Millis,
    ) -> Verdict {
        let Some(check) = self.current.as_mut() else {
            return Verdict::Fine;
        };
        if check.generation != generation {
            return Verdict::Fine;
        }
        let failure = match result {
            Ok(()) => {
                check.failures = 0;
                check.next_at = Some(now.saturating_add(settings.interval));
                return Verdict::Fine;
            }
            Err(failure) => failure,
        };
        match failure {
            CallFailure::Disconnected => return self.fail("disconnected during check"),
            CallFailure::Unhealthy => return self.fail("failed health checks"),
            CallFailure::TimedOut | CallFailure::Remote(_) => {}
        }
        check.failures = check.failures.saturating_add(1);
        if check.failures >= settings.retry_count {
            return self.fail("failed consecutive checks");
        }
        check.next_at = Some(now.saturating_add(settings.interval));
        Verdict::Fine
    }

    /// The connection to `node` dropped: the leader fails if it is the one.
    pub(crate) fn disconnected(&mut self, node: &DiscoveryNode) -> Verdict {
        if self.leader().is_some_and(|leader| same_node(leader, node)) {
            return self.fail("disconnected");
        }
        Verdict::Fine
    }

    fn fail(&mut self, why: &'static str) -> Verdict {
        self.current = None;
        Verdict::Failed(why)
    }
}
