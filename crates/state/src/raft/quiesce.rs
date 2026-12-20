//! Quiet groups ([ADR 0909] P5): a leader with nothing to do stops its
//! heartbeats, its followers stop their timers, and anything that needs
//! the group wakes it. Only timers and sends change: election, commit and
//! ReadIndex are untouched, so safety never rests on a group being awake.
//!
//! [ADR 0909]: ../../../../docs/adr/0909-state-groups-sit-on-subsets-and-idle-groups-go-quiet.md

use super::{Raft, Role, inc};
use crate::command::NodeId;
use crate::raft::types::{Bug, Msg};

/// The probe round a leader sends before it goes quiet.
#[derive(Clone, Copy, Debug)]
pub(super) struct Probe {
    /// The `ctx` its heartbeats carry.
    ctx: u64,
    /// Ticks since it was sent.
    age: u32,
}

impl Raft {
    /// Whether this replica is quiet: no heartbeats sent or awaited.
    pub fn quiet(&self) -> bool {
        self.quiet
    }

    /// Nothing in flight on the leader: every entry is of its term,
    /// committed, applied and synced, and nothing waits on it.
    fn idle_now(&self) -> bool {
        let last = self.last_index();
        self.role == Role::Leader
            && self.commit == last
            && self.applied == last
            && self.term_at(last) == Some(self.term)
            && self.stable >= last
            && self.synced >= self.issued
            && self.gated.is_empty()
            && self.waiting.is_empty()
            && self.reads.is_empty()
            && self.parked.is_empty()
            && self.uncommitted == 0
            && self.farewell.is_empty()
            && self.snap_out.is_empty()
            && self.kv.range().pending.is_none()
    }

    /// One leader tick toward going quiet; true once it went quiet.
    pub(super) fn tick_quiesce(&mut self) -> bool {
        if self.cfg.quiesce_ticks == 0 {
            return false;
        }
        if !self.idle_now() {
            self.idle = 0;
            self.probe = None;
            return false;
        }
        self.idle = self.idle.saturating_add(1);
        if self.idle < self.cfg.quiesce_ticks {
            return false;
        }
        if self.cfg.bug(Bug::QuiesceUnchecked) {
            let peers = self.peers();
            self.go_quiet(&peers);
            return true;
        }
        let Some(probe) = self.probe else {
            // A fresh `ctx` on one round of heartbeats: an answer carrying
            // it was sent after this round arrived.
            self.ctx = inc(self.ctx);
            self.probe = Some(Probe {
                ctx: self.ctx,
                age: 0,
            });
            self.broadcast_append();
            return false;
        };
        let age = probe.age.saturating_add(1);
        self.probe = Some(Probe { age, ..probe });
        let last = self.last_index();
        let peers = self.peers();
        let answered: Vec<NodeId> = peers
            .iter()
            .copied()
            .filter(|p| self.acked.get(p).is_some_and(|c| *c >= probe.ctx))
            .collect();
        if answered
            .iter()
            .any(|p| self.matched.get(p).copied().unwrap_or(0) < last)
        {
            return false;
        }
        // Every peer gets an election timeout to answer; one that did not
        // is left out and wakes the group itself when its timer runs out.
        if answered.len() < peers.len() && age < self.cfg.election_ticks {
            return false;
        }
        let holding = self
            .counted()
            .iter()
            .filter(|v| **v == self.id || answered.contains(v))
            .count();
        if holding < self.quorum() {
            return false;
        }
        self.go_quiet(&answered);
        true
    }

    fn go_quiet(&mut self, to: &[NodeId]) {
        let (term, index) = (self.term, self.last_index());
        for peer in to {
            self.send(*peer, Msg::Quiesce { term, index });
        }
        self.quiet = true;
        self.probe = None;
    }

    /// Whether `msg` is a heartbeat a quiet follower heard the like of
    /// before its leader's order to go quiet, overtaken by that order on
    /// the way: nothing new (no entries, no newer commit, no newer `ctx`),
    /// so it is dropped rather than wake the follower of a leader that
    /// sends nothing more. A leader that wakes sends a newer `ctx`.
    pub(super) fn stale_beat(&self, from: NodeId, msg: &Msg) -> bool {
        let Msg::Append {
            term,
            entries,
            commit,
            ctx,
            ..
        } = msg
        else {
            return false;
        };
        self.quiet
            && self.role == Role::Follower
            && self.leader == Some(from)
            && *term == self.term
            && entries.is_empty()
            && *commit <= self.commit
            && self.heard.0 == self.term
            && *ctx <= self.heard.1
    }

    /// A quiet follower told by its leader's node that the leader is stuck
    /// wakes as for a leader whose node left ([`Self::leader_gone`]); an
    /// awake one's own timer already runs.
    pub(super) fn on_stuck(&mut self, from: NodeId) {
        if self.role == Role::Follower && self.leader == Some(from) {
            self.leader_gone();
        }
    }

    /// A follower told to go quiet does so only if it holds, has committed
    /// and has applied what the leader has, and has nothing unsynced.
    pub(super) fn on_quiesce(&mut self, from: NodeId, index: u64) {
        if self.role != Role::Follower || self.leader != Some(from) {
            return;
        }
        let caught_up = self.last_index() == index
            && self.commit == index
            && self.applied == index
            && self.synced >= self.issued
            && self.gated.is_empty();
        if caught_up || self.cfg.bug(Bug::QuiesceUnchecked) {
            self.quiet = true;
        }
    }

    // The host says the leader's node left: a quiet follower wakes and
    // campaigns once two heartbeats pass unheard.
    pub(super) fn leader_gone(&mut self) {
        if self.quiet && self.role != Role::Leader {
            self.idle = 0;
            self.probe = None;
            self.quiet = false;
            // Its own election timeout, less two heartbeats.
            self.elapsed = self
                .timeout
                .saturating_sub(self.cfg.heartbeat_ticks.saturating_mul(2));
        }
    }

    /// Wakes for a proposal or read. A quiet follower wakes as for a vote,
    /// with two heartbeats of its lease left: a call reaching it may mean
    /// its leader died with its lease still live. It refuses campaigns for
    /// those two heartbeats, so a live leader, woken by the same client's
    /// next call or by the pre-vote, is heard and keeps the lead.
    pub(super) fn wake_for_call(&mut self) {
        let follower = self.quiet && self.role != Role::Leader;
        self.wake(follower);
    }

    /// Wakes a quiet replica. `vote` is set when a pre-vote or vote woke it:
    /// its sender heard no leader, so the lease is left only two heartbeats
    /// to run. A live leader, woken by the same campaign, heartbeats within
    /// them and the campaign fails; a dead one is replaced after about one
    /// election timeout.
    pub(super) fn wake(&mut self, vote: bool) {
        self.idle = 0;
        self.probe = None;
        if !self.quiet {
            return;
        }
        if vote && self.cfg.bug(Bug::NoWakeOnVote) {
            return;
        }
        self.quiet = false;
        if self.role == Role::Leader {
            self.elapsed = 0;
            self.active = std::collections::BTreeSet::from([self.id]);
            // Its heartbeats from now on are newer than any a quiet
            // follower heard before going quiet.
            self.ctx = inc(self.ctx);
            // Heartbeats from the next tick; a call that woke it sends its
            // own round now.
            self.heartbeat = self.cfg.heartbeat_ticks;
        } else if vote {
            let hb = self.cfg.heartbeat_ticks;
            self.elapsed = self.cfg.election_ticks.saturating_sub(hb.saturating_mul(2));
            // It campaigns once a whole election timeout passes from its
            // ask to the leader unheard, as an awake follower waits for a
            // silent leader (give or take a heartbeat), and asks again soon
            // if that first round goes unanswered; once the leader is heard
            // its own timeout rules again. Followers woken together (a
            // client asks each in turn) go in voter order, a heartbeat and a
            // tick apart, so their campaigns do not split the vote.
            let e = self.cfg.election_ticks;
            let stagger = self.stagger();
            self.soon = Some(self.elapsed.saturating_add(e).saturating_add(stagger));
            self.retry = true;
            if let Some(leader) = self.leader.filter(|l| *l != self.id) {
                self.send(leader, Msg::Ping { term: self.term });
            }
        } else {
            self.elapsed = 0;
        }
    }

    // How long after the others a woken follower campaigns: its place among
    // the voters other than its leader, a heartbeat and a tick each, plus up
    // to a heartbeat of jitter.
    fn stagger(&mut self) -> u32 {
        let hb = self.cfg.heartbeat_ticks;
        let rank = self
            .members
            .voters
            .iter()
            .filter(|v| Some(**v) != self.leader)
            .position(|v| *v == self.id)
            .and_then(|r| u32::try_from(r).ok())
            .unwrap_or(0);
        let jitter = self.jitter(hb);
        rank.saturating_mul(hb.saturating_add(1))
            .saturating_add(jitter)
    }

    /// A caller could not reach `unreached`, and this replica is the
    /// `place`-th member it told so (counting from 0): a follower woken from
    /// quiet (or woken now) whose leader is among them, not heard since,
    /// moves its campaign to now, in the caller's order. Only its own timer
    /// changes: the campaign is a pre-vote, a live leader woken by it is
    /// heard within the peers' leases, and an awake group is untouched.
    pub(super) fn leader_unreached(&mut self, unreached: &[NodeId], place: u32) {
        if self.role != Role::Follower || !self.leader.is_some_and(|l| unreached.contains(&l)) {
            return;
        }
        if self.quiet {
            self.wake(true);
        }
        let Some(soon) = self.soon else {
            return;
        };
        // A place is four heartbeats and three ticks: the first member told
        // campaigns within a tick and a heartbeat; the others refuse that
        // round while their wake leases run, and it asks again two
        // heartbeats, a tick and up to a heartbeat later; the next one told,
        // its clock up to a tick apart, starts no round of its own before
        // that one is decided, so the two do not split the vote.
        let hb = self.cfg.heartbeat_ticks;
        let step = hb.saturating_mul(4).saturating_add(3);
        let jitter = self.jitter(hb);
        let wait = place.saturating_mul(step).saturating_add(jitter);
        self.soon = Some(soon.min(self.elapsed.saturating_add(wait)));
    }

    // A random count of ticks from 0 to `most`.
    pub(super) fn jitter(&mut self, most: u32) -> u32 {
        let r = self
            .rand()
            .checked_rem(u64::from(most).saturating_add(1))
            .unwrap_or(0);
        u32::try_from(r).unwrap_or(0)
    }

    /// Leaves quiet with no wake-up work, for a change of role.
    pub(super) fn settle_awake(&mut self) {
        self.quiet = false;
        self.idle = 0;
        self.probe = None;
    }
}
