//! The group's configuration inside the core (ADR 0905): it is computed
//! from a base (the snapshot's, or the bootstrap list) and the member
//! entries of the log, takes effect when an entry is appended, and is
//! computed again when the log is cut.

use std::collections::BTreeSet;

use super::{Raft, Role, inc};
use crate::command::{NodeId, Op, Reply};
use crate::members::{MemberOp, Members};
use crate::raft::types::{Action, Bug, Entry};

/// Election timeouts a leader keeps sending to a removed replica for.
const FAREWELL_TIMEOUTS: u32 = 10;

impl Raft {
    /// Ids that count toward quorums: the voters.
    pub(super) fn counted(&self) -> BTreeSet<NodeId> {
        let mut ids = self.members.voters.clone();
        if self.cfg.bug(Bug::LearnersCount) {
            ids.extend(self.members.learners.iter().copied());
        }
        ids
    }

    /// The highest index a majority of the voters alone hold.
    pub(super) fn voters_only_quorum_point(&self) -> u64 {
        let mut matches: Vec<u64> = self
            .members
            .voters
            .iter()
            .map(|v| {
                if *v == self.id {
                    self.stable
                } else {
                    self.matched.get(v).copied().unwrap_or(0)
                }
            })
            .collect();
        matches.sort_unstable_by(|a, b| b.cmp(a));
        let need = (self.members.voters.len() / 2).saturating_add(1);
        matches.get(need.saturating_sub(1)).copied().unwrap_or(0)
    }

    pub(super) fn is_voter(&self) -> bool {
        self.members.voters.contains(&self.id)
    }

    /// Everyone the leader replicates to: voters, learners, and removed
    /// replicas still being told.
    pub(super) fn peers(&self) -> Vec<NodeId> {
        self.members
            .voters
            .iter()
            .chain(self.members.learners.iter())
            .chain(self.farewell.keys())
            .copied()
            .filter(|v| *v != self.id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// Voters other than this replica: who is asked for votes.
    pub(super) fn voter_peers(&self) -> Vec<NodeId> {
        self.members
            .voters
            .iter()
            .copied()
            .filter(|v| *v != self.id)
            .collect()
    }

    /// The configuration as of log index `index`.
    pub(super) fn members_at(&self, index: u64) -> Members {
        let mut members = self.base.clone();
        for op in self
            .member_ops()
            .filter(|(i, _)| *i <= index)
            .map(|(_, op)| op)
        {
            let _ = members.apply(&op);
        }
        members
    }

    /// The configuration as of `index`, for a snapshot's metadata.
    #[must_use]
    pub fn snapshot_members(&self, index: u64) -> Members {
        self.members_at(index)
    }

    /// The configuration in effect: the log's latest member entry, applied
    /// or not.
    #[must_use]
    pub fn members(&self) -> &Members {
        &self.members
    }

    fn member_ops(&self) -> impl Iterator<Item = (u64, MemberOp)> + '_ {
        self.cfg_at.iter().filter_map(|i| match self.entry(*i) {
            Some(Entry {
                op: Op::Member(op), ..
            }) => Some((*i, op.clone())),
            _ => None,
        })
    }

    /// Notes member entries just added to the log at `indices`, and takes
    /// the configuration they make.
    pub(super) fn note_member_entries(&mut self, indices: impl IntoIterator<Item = u64>) {
        let before = self.cfg_at.len();
        self.cfg_at.extend(indices);
        if self.cfg_at.len() != before {
            self.recompute_members();
        }
    }

    /// The log was cut so that nothing at or above `from` remains.
    pub(super) fn cut_member_entries(&mut self, from: u64) {
        if self.cfg.bug(Bug::NoRevert) {
            return;
        }
        let before = self.cfg_at.len();
        self.cfg_at.retain(|i| *i < from);
        if self.cfg_at.len() != before {
            self.recompute_members();
        }
    }

    /// Takes the configuration the base and the member entries make.
    pub(super) fn recompute_members(&mut self) {
        let mut members = self.base.clone();
        for (_, op) in self.member_ops() {
            let _ = members.apply(&op);
        }
        if members == self.members {
            return;
        }
        let old = std::mem::replace(&mut self.members, members);
        self.members_changed(&old);
    }

    fn members_changed(&mut self, old: &Members) {
        self.out.push(Action::Members(self.members.clone()));
        if self.role != Role::Leader {
            return;
        }
        let at = self.cfg_at.last().copied().unwrap_or(0);
        let ticks = self.cfg.election_ticks.saturating_mul(FAREWELL_TIMEOUTS);
        for id in &self.members.removed {
            if old.contains(*id) && *id != self.id {
                self.farewell.insert(*id, (at, ticks));
            }
        }
        let next = inc(self.last_index());
        for peer in self.peers() {
            self.next.entry(peer).or_insert(next);
            self.matched.entry(peer).or_insert(0);
            self.acked.entry(peer).or_insert(0);
        }
        self.broadcast_append();
    }

    /// Ticks the farewells: a removed replica is told until it matches the
    /// removal and the commit reached it, or for a while.
    pub(super) fn tick_farewell(&mut self) {
        let mut done = Vec::new();
        for (id, (_, left)) in &mut self.farewell {
            *left = left.saturating_sub(1);
            if *left == 0 {
                done.push(*id);
            }
        }
        for id in done {
            self.farewell.remove(&id);
        }
    }

    /// Why the leader refuses `op` now, if it does.
    pub(super) fn check_member(&mut self, op: &MemberOp) -> Result<(), &'static str> {
        if self.commit < self.start && !self.cfg.bug(Bug::NoTermGuard) {
            return Err("no entry of this term committed yet");
        }
        if self.cfg_at.last().is_some_and(|i| *i > self.commit) && !self.cfg.bug(Bug::TwoInFlight) {
            return Err("membership change in flight");
        }
        if let MemberOp::Promote { id } = op
            && self.matched.get(id).copied().unwrap_or(0) < self.commit
            && !self.cfg.bug(Bug::PromoteEarly)
        {
            return Err("the learner has not caught up");
        }
        if self.split_in_flight() && !self.cfg.bug(Bug::MemberDuringSplit) {
            return Err("a split is pending");
        }
        let mut probe = self.members.clone();
        probe.apply(op)
    }

    /// Whether a split is pending or sits in the log above the commit.
    fn split_in_flight(&self) -> bool {
        self.kv.range().pending.is_some()
            || (self.commit.saturating_add(1)..=self.last_index()).any(|i| {
                matches!(
                    self.entry(i),
                    Some(Entry {
                        op: Op::Range(crate::range::RangeOp::Split { .. }),
                        ..
                    })
                )
            })
    }

    /// Why the leader refuses a split now, if it does.
    pub(super) fn check_split(&self, replicas: &[NodeId]) -> Result<(), &'static str> {
        if !self.cfg.bug(Bug::SplitDuringMember)
            && (replicas.len() != self.members.voters.len()
                || !replicas.iter().all(|r| self.members.voters.contains(r)))
        {
            return Err("the replicas are not the group's voters");
        }
        if self.cfg_at.last().is_some_and(|i| *i > self.commit)
            && !self.cfg.bug(Bug::SplitDuringMember)
        {
            return Err("membership change in flight");
        }
        Ok(())
    }

    /// A proposal of a member change: refused with a reason, or appended.
    pub(super) fn propose_member(&mut self, req: u64, op: Op, member: &MemberOp) -> bool {
        if !self.is_voter() {
            // A leader that removed itself proposes nothing more.
            let hint = None;
            self.respond(req, Reply::NotLeader(hint));
            return true;
        }
        if let Err(why) = self.check_member(member) {
            self.respond(req, Reply::Refused(why));
            return true;
        }
        // Held against the rules themselves, not the guards, so a guard
        // that lets one through shows.
        let lagging = matches!(member, MemberOp::Promote { id }
            if self.matched.get(id).copied().unwrap_or(0) < self.commit);
        if self.commit < self.start || lagging {
            self.breaches = self.breaches.saturating_add(1);
        }
        let _ = op;
        false
    }

    /// A snapshot or a restart showed this replica removed: it stops.
    pub(super) fn retire_if_removed_in_config(&mut self) {
        if self.retired || !self.members.removed.contains(&self.id) {
            return;
        }
        self.retired = true;
        self.role = Role::Follower;
        self.out.push(Action::Removed);
    }

    /// An applied entry removed this replica: it stops.
    pub(super) fn retire_if_removed(&mut self, op: &Op) {
        let Op::Member(MemberOp::Remove { id }) = op else {
            return;
        };
        if *id != self.id {
            return;
        }
        if self.role == Role::Leader {
            // One more append carries the commit to the others.
            self.broadcast_append();
            self.fail_waiting();
        }
        self.retired = true;
        self.role = Role::Follower;
        self.out.push(Action::Removed);
    }
}

#[cfg(any(test, feature = "sim"))]
impl Raft {
    /// The configuration read afresh from the log's member entries, for the
    /// simulation to hold against the one in effect.
    #[must_use]
    pub fn config_from_log(&self) -> Members {
        let mut members = self.base.clone();
        for e in &self.log {
            if let Op::Member(op) = &e.op {
                let _ = members.apply(op);
            }
        }
        members
    }

    /// Guard breaches the leader let through (a change before its term
    /// committed, a promotion of a lagging learner, a commit that voters
    /// alone would not make), for the simulation; zero unless planted.
    #[must_use]
    pub fn breaches(&self) -> u32 {
        self.breaches
    }

    /// Member entries in the log above the commit index, for the
    /// simulation.
    #[must_use]
    pub fn uncommitted_member_entries(&self) -> usize {
        if self.commit < self.start {
            // A fresh leader's commit index lags what is really committed.
            return 0;
        }
        self.cfg_at.iter().filter(|i| **i > self.commit).count()
    }
}
