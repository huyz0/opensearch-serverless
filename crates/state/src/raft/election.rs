//! Timers, pre-vote, votes and leadership.

use std::collections::{BTreeMap, BTreeSet};

use super::{Raft, Role, inc};
use crate::command::{NodeId, Op};
use crate::members::MemberOp;
use crate::raft::types::Msg;

impl Raft {
    pub(super) fn tick(&mut self) {
        if self.quiet {
            return;
        }
        self.elapsed = self.elapsed.saturating_add(1);
        if self.role == Role::Leader {
            self.heartbeat = self.heartbeat.saturating_add(1);
            if self.elapsed >= self.cfg.election_ticks {
                self.elapsed = 0;
                let live = self
                    .counted()
                    .iter()
                    .filter(|v| self.active.contains(v))
                    .count();
                if live < self.quorum() {
                    self.become_follower(self.term, None);
                    return;
                }
                self.active = BTreeSet::from([self.id]);
                self.age_snapshot_sends();
            }
            self.tick_farewell();
            if self.tick_quiesce() {
                return;
            }
            if self.heartbeat >= self.cfg.heartbeat_ticks {
                self.heartbeat = 0;
                self.broadcast_append();
            }
        } else if self.elapsed >= self.soon.unwrap_or(self.timeout) {
            // Only a voter campaigns: a learner, or a replica no
            // configuration names yet, waits to be led.
            if self.is_voter() {
                self.campaign_pre();
            } else {
                self.reset_timer();
            }
        }
    }

    /// Whether a leader was heard from recently enough that a campaign
    /// from elsewhere is ignored (leader stickiness, with CheckQuorum).
    fn in_lease(&self) -> bool {
        self.leader.is_some() && self.elapsed < self.cfg.election_ticks
    }

    fn campaign_pre(&mut self) {
        if self.members.voters.len() == 1 {
            self.campaign();
            return;
        }
        self.role = Role::PreCandidate;
        self.leader = None;
        self.votes = BTreeMap::new();
        self.reset_timer();
        if std::mem::take(&mut self.retry) {
            // A peer woken by this round refuses it for two heartbeats.
            let hb = self.cfg.heartbeat_ticks;
            let at = hb.saturating_mul(2).saturating_add(1);
            let jitter = self.jitter(hb);
            self.soon = Some(at.saturating_add(jitter));
        }
        let (last_index, last_term) = (self.last_index(), self.last_term());
        let term = inc(self.term);
        for peer in self.voter_peers() {
            self.send(
                peer,
                Msg::PreVote {
                    term,
                    last_index,
                    last_term,
                },
            );
        }
    }

    fn campaign(&mut self) {
        self.term = inc(self.term);
        self.vote = Some(self.id);
        self.role = Role::Candidate;
        self.leader = None;
        self.votes = BTreeMap::new();
        self.persist_hard();
        self.vote_seq = self.issued;
        self.reset_timer();
        let (last_index, last_term, term) = (self.last_index(), self.last_term(), self.term);
        for peer in self.voter_peers() {
            self.send_gated(
                peer,
                Msg::Vote {
                    term,
                    last_index,
                    last_term,
                },
            );
        }
        self.maybe_win();
    }

    fn granted(&self) -> usize {
        self.votes
            .iter()
            .filter(|(from, granted)| **granted && self.members.voters.contains(from))
            .count()
    }

    /// Wins when the votes in hand, with its own once synced, are a quorum.
    pub(super) fn maybe_win(&mut self) {
        if self.role != Role::Candidate {
            return;
        }
        let own = usize::from(self.synced >= self.vote_seq && self.is_voter());
        if self.granted().saturating_add(own) >= self.quorum() {
            self.become_leader();
        }
    }

    fn become_leader(&mut self) {
        self.role = Role::Leader;
        self.retry = false;
        self.settle_awake();
        self.leader = Some(self.id);
        self.heartbeat = 0;
        self.elapsed = 0;
        let next = inc(self.last_index());
        self.farewell.clear();
        self.next = self.peers().into_iter().map(|p| (p, next)).collect();
        self.matched = self.peers().into_iter().map(|p| (p, 0)).collect();
        self.acked = self.peers().into_iter().map(|p| (p, 0)).collect();
        self.active = BTreeSet::from([self.id]);
        self.reads.clear();
        self.parked.clear();
        self.waiting.clear();
        self.uncommitted = 0;
        // The first entry of a group's log carries its voters, so a replica
        // sent the log from the start learns them.
        let first = if self.last_index() == 0 {
            Op::Member(MemberOp::Bootstrap {
                voters: self.members.voters.iter().copied().collect(),
            })
        } else {
            Op::Noop
        };
        self.start = self.append_op(first);
        self.broadcast_append();
        self.maybe_commit();
    }

    fn up_to_date(&self, last_index: u64, last_term: u64) -> bool {
        (last_term, last_index) >= (self.last_term(), self.last_index())
    }

    pub(super) fn recv(&mut self, from: NodeId, msg: Msg) {
        // A removed replica is ignored, except that the leader still telling
        // it hears its answers.
        let term = msg.term();
        if self.members.removed.contains(&from) {
            // The leader that is leaving still sends the commit that
            // carries its removal; a replica being told it is removed may
            // not raise our term with what it campaigned for.
            let leaving = matches!(msg, Msg::Append { .. } | Msg::SnapChunk { .. })
                && self.leader == Some(from);
            let farewell = self.farewell.contains_key(&from) && term <= self.term;
            if !leaving && !farewell {
                return;
            }
        }
        if term > self.term {
            match &msg {
                Msg::PreVote { .. } => {}
                // Stuck and Ping only matter within this replica's term.
                Msg::Stuck { .. } | Msg::Ping { .. } => return,
                Msg::PreVoteReply { granted: true, .. } => {}
                Msg::Vote { .. } => {
                    if self.in_lease() {
                        return;
                    }
                    self.become_follower(term, None);
                }
                Msg::Append { .. } | Msg::SnapChunk { .. } => {
                    self.become_follower(term, Some(from));
                }
                _ => self.become_follower(term, None),
            }
        } else if term < self.term {
            match msg {
                Msg::Append { ctx, .. } => {
                    let term = self.term;
                    self.send_gated(
                        from,
                        Msg::AppendReply {
                            term,
                            success: false,
                            index: 0,
                            ctx,
                        },
                    );
                }
                Msg::PreVote { .. } => {
                    let term = self.term;
                    self.send(
                        from,
                        Msg::PreVoteReply {
                            term,
                            granted: false,
                        },
                    );
                }
                _ => {}
            }
            return;
        }
        if self.stale_beat(from, &msg) {
            return;
        }
        // Only a request that passed the filters above wakes a quiet
        // replica: answers, and the order to go quiet, do not.
        match &msg {
            Msg::PreVote { .. } | Msg::Vote { .. } => self.wake(true),
            Msg::Append { .. } | Msg::SnapChunk { .. } | Msg::Ping { .. } => self.wake(false),
            _ => {}
        }
        match msg {
            Msg::PreVote {
                term,
                last_index,
                last_term,
            } => self.on_prevote(from, term, last_index, last_term),
            Msg::PreVoteReply { term, granted } => self.on_prevote_reply(from, term, granted),
            Msg::Vote {
                last_index,
                last_term,
                ..
            } => self.on_vote(from, last_index, last_term),
            Msg::VoteReply { granted, .. } => self.on_vote_reply(from, granted),
            Msg::Append {
                prev_index,
                prev_term,
                entries,
                commit,
                ctx,
                ..
            } => self.on_append(from, prev_index, prev_term, entries, commit, ctx),
            Msg::AppendReply {
                success,
                index,
                ctx,
                ..
            } => self.on_append_reply(from, success, index, ctx),
            Msg::SnapChunk {
                index,
                snap_term,
                offset,
                data,
                done,
                ..
            } => self.on_snap_chunk(from, index, snap_term, offset, data, done),
            Msg::SnapAck {
                index,
                offset,
                done,
                ..
            } => self.on_snap_ack(from, index, offset, done),
            Msg::Quiesce { index, .. } => self.on_quiesce(from, index),
            Msg::Stuck { .. } => self.on_stuck(from),
            // Waking was all it asked.
            Msg::Ping { .. } => {}
        }
    }

    fn on_prevote(&mut self, from: NodeId, term: u64, last_index: u64, last_term: u64) {
        // A replica that has not learned a configuration holds nothing a
        // vote could rest on.
        if self.in_lease() || self.members.voters.is_empty() {
            return;
        }
        let grant = term > self.term && self.up_to_date(last_index, last_term);
        let own = self.term;
        self.send(
            from,
            Msg::PreVoteReply {
                term: if grant { term } else { own },
                granted: grant,
            },
        );
    }

    fn on_prevote_reply(&mut self, from: NodeId, term: u64, granted: bool) {
        if self.role != Role::PreCandidate || (granted && term != inc(self.term)) {
            return;
        }
        self.votes.insert(from, granted);
        if self.granted().saturating_add(1) >= self.quorum() {
            self.campaign();
        }
    }

    fn on_vote(&mut self, from: NodeId, last_index: u64, last_term: u64) {
        let free = self.vote.is_none() || self.vote == Some(from);
        let grant =
            free && !self.members.voters.is_empty() && self.up_to_date(last_index, last_term);
        if grant {
            self.vote = Some(from);
            self.persist_hard();
            self.elapsed = 0;
        }
        let term = self.term;
        self.send_gated(
            from,
            Msg::VoteReply {
                term,
                granted: grant,
            },
        );
    }

    fn on_vote_reply(&mut self, from: NodeId, granted: bool) {
        if self.role != Role::Candidate {
            return;
        }
        self.votes.insert(from, granted);
        self.maybe_win();
        let refused = self
            .votes
            .iter()
            .filter(|(from, g)| !**g && self.members.voters.contains(from))
            .count();
        if self.role == Role::Candidate && refused >= self.quorum() {
            self.become_follower(self.term, None);
        }
    }
}
