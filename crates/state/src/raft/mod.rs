//! One Raft group as a sans-IO state machine ([ADR 0902]).
//!
//! [`Raft::step`] takes one [`Input`] and returns the [`Action`]s the host
//! must perform. The machine reads no clock, draws no random number the
//! host did not seed, touches no disk and no socket: time is [`Input::Tick`],
//! the network is [`Input::Recv`] and [`Action::Send`], and the disk is
//! [`Action::Persist`] answered, in order, by [`Input::Synced`]. That is
//! what lets the simulation own all of them.
//!
//! **Durability rule:** nothing that reveals state a restart could forget
//! leaves before the persist that records it is synced: a vote, a reply to
//! an append, a vote request. A leader counts its own log toward a commit
//! only up to what is synced.
//!
//! [ADR 0902]: ../../../../docs/adr/0902-the-state-role-is-a-raft-group-of-registers.md

mod append;
mod election;
mod feed;
mod membership;
mod quiesce;
mod reads;
mod snapshot;
mod types;

use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub use types::{Action, Bug, Config, Entry, HardState, Input, Msg, Persist, Role, SnapWrite};

use crate::command::{NodeId, Op, Query, Reply};
use crate::kv::Kv;
use crate::members::Members;

/// A read waiting for the leader to prove it still leads.
#[derive(Debug)]
struct Read {
    ctx: u64,
    index: u64,
    req: u64,
    query: Query,
}

/// One replica of a Raft group.
#[derive(Debug)]
pub struct Raft {
    id: NodeId,
    // The configuration in effect, the one at `snap_index` it is built on,
    // the indices of the member entries held, and removed replicas still
    // being told: (removal index, ticks left).
    members: Members,
    base: Members,
    cfg_at: Vec<u64>,
    breaches: u32,
    farewell: BTreeMap<NodeId, (u64, u32)>,
    retired: bool,
    cfg: Config,
    term: u64,
    vote: Option<NodeId>,
    role: Role,
    leader: Option<NodeId>,
    // The entries after `snap_index`, which the host holds as a snapshot.
    log: Vec<Entry>,
    snap_index: u64,
    snap_term: u64,
    // A snapshot being received: its index and the offset wanted next.
    incoming: Option<(u64, u64)>,
    installing: Option<u64>,
    snap_wait: BTreeMap<NodeId, u32>,
    // Per follower, the offset of the snapshot piece asked for next and
    // the election windows since it last acknowledged a piece.
    snap_out: BTreeMap<NodeId, (u64, u32)>,
    commit: u64,
    applied: u64,
    // Bytes of the entries applied since the log was last cut.
    applied_bytes: u64,
    kv: Kv,
    feed: feed::Feed,
    digest: u64,
    // Durability: `stable` is the last index known synced; persists are
    // numbered, `issued` is the latest and `synced` the latest answered.
    stable: u64,
    issued: u64,
    synced: u64,
    marks: VecDeque<(u64, u64)>,
    gated: VecDeque<(u64, NodeId, Msg)>,
    // Timers, in ticks.
    elapsed: u32,
    heartbeat: u32,
    timeout: u32,
    // A woken quiet follower's campaign tick, in place of its randomised
    // timeout, until its leader is heard again (ADR 0909 P8).
    soon: Option<u32>,
    // Whether its first campaign after such a wake, if unanswered, is
    // retried soon (just after a peer's vote-wake lease) rather than after
    // a whole timeout.
    retry: bool,
    // The term and newest `ctx` of the leader's appends heard as a
    // follower: a quiet follower drops an older heartbeat that arrives
    // after the order to go quiet.
    heard: (u64, u64),
    rng: u64,
    // Quiet (ADR 0909 P5): asleep, idle leader ticks, and the probe round.
    quiet: bool,
    idle: u32,
    probe: Option<quiesce::Probe>,
    // Campaign.
    votes: BTreeMap<NodeId, bool>,
    vote_seq: u64,
    // Leader state.
    next: BTreeMap<NodeId, u64>,
    matched: BTreeMap<NodeId, u64>,
    acked: BTreeMap<NodeId, u64>,
    active: BTreeSet<NodeId>,
    ctx: u64,
    start: u64,
    reads: Vec<Read>,
    parked: Vec<(u64, Query)>,
    waiting: BTreeMap<u64, (u64, usize)>,
    uncommitted: usize,
    out: Vec<Action>,
}

fn inc(x: u64) -> u64 {
    x.saturating_add(1)
}

impl Raft {
    /// A replica `id` among `voters` (which includes it), restarted from
    /// what its disk held: `hard` and `log`. A first start passes defaults
    /// and an empty log.
    pub fn new(
        id: NodeId,
        mut voters: Vec<NodeId>,
        cfg: Config,
        hard: HardState,
        log: Vec<Entry>,
    ) -> Self {
        voters.sort_unstable();
        voters.dedup();
        let base = Members::bootstrap(&voters);
        let cfg_at: Vec<u64> = log
            .iter()
            .filter(|e| matches!(e.op, Op::Member(_)))
            .map(|e| e.index)
            .collect();
        let stable = u64::try_from(log.len()).unwrap_or(u64::MAX);
        let mut raft = Self {
            id,
            members: base.clone(),
            base,
            cfg_at,
            breaches: 0,
            farewell: BTreeMap::new(),
            retired: false,
            kv: Kv::new(cfg.max_bytes),
            feed: feed::Feed::default(),
            rng: cfg.seed ^ id.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ 0x2545_f491_4f6c_dd1d,
            cfg,
            term: hard.term,
            vote: hard.vote,
            role: Role::Follower,
            leader: None,
            log,
            snap_index: 0,
            snap_term: 0,
            incoming: None,
            installing: None,
            snap_wait: BTreeMap::new(),
            snap_out: BTreeMap::new(),
            commit: 0,
            applied: 0,
            applied_bytes: 0,
            digest: 0,
            stable,
            issued: 0,
            synced: 0,
            marks: VecDeque::new(),
            gated: VecDeque::new(),
            elapsed: 0,
            heartbeat: 0,
            timeout: 0,
            soon: None,
            retry: false,
            heard: (0, 0),
            quiet: false,
            idle: 0,
            probe: None,
            votes: BTreeMap::new(),
            vote_seq: 0,
            next: BTreeMap::new(),
            matched: BTreeMap::new(),
            acked: BTreeMap::new(),
            active: BTreeSet::new(),
            ctx: 0,
            start: 0,
            reads: Vec::new(),
            parked: Vec::new(),
            waiting: BTreeMap::new(),
            uncommitted: 0,
            out: Vec::new(),
        };
        raft.reset_timer();
        raft.recompute_members();
        raft.out.clear();
        raft
    }

    /// Performs one input and returns what the host must do.
    pub fn step(&mut self, input: Input) -> Vec<Action> {
        if self.retired {
            return Vec::new();
        }
        match input {
            Input::Tick => self.tick(),
            Input::LeaderGone => self.leader_gone(),
            Input::LeaderUnreached { unreached, place } => self.leader_unreached(&unreached, place),
            Input::Recv { from, msg } => self.recv(from, msg),
            Input::Propose { req, op } => {
                self.wake_for_call();
                self.propose(req, op);
            }
            Input::Read { req, query } => {
                self.wake_for_call();
                self.read(req, query);
            }
            Input::Synced { seq } => self.on_synced(seq),
            Input::InstallFailed { index } => {
                if self.installing == Some(index) {
                    self.installing = None;
                    self.incoming = None;
                }
            }
            Input::Installed {
                index,
                term,
                digest,
                kv,
                members,
            } => self.installed(index, term, digest, kv, members),
        }
        std::mem::take(&mut self.out)
    }

    /// This replica's id.
    pub fn id(&self) -> NodeId {
        self.id
    }

    /// The current role.
    pub fn role(&self) -> Role {
        self.role
    }

    /// The current term.
    pub fn term(&self) -> u64 {
        self.term
    }

    /// The leader this replica knows of in its term.
    pub fn leader(&self) -> Option<NodeId> {
        self.leader
    }

    /// The highest log index.
    pub fn last_index(&self) -> u64 {
        self.snap_index
            .saturating_add(u64::try_from(self.log.len()).unwrap_or(u64::MAX))
    }

    /// The last index a snapshot covers; the log holds what follows.
    pub fn snapshot_index(&self) -> u64 {
        self.snap_index
    }

    /// The highest committed index known here.
    pub fn commit_index(&self) -> u64 {
        self.commit
    }

    /// The highest applied index.
    pub fn applied_index(&self) -> u64 {
        self.applied
    }

    /// A hash of every entry applied so far, in order: replicas at the
    /// same applied index must agree on it.
    pub fn digest(&self) -> u64 {
        self.digest
    }

    /// The registers, as applied so far.
    pub fn kv(&self) -> &Kv {
        &self.kv
    }

    /// Bytes of operations the leader has proposed and not yet committed.
    pub fn uncommitted_bytes(&self) -> usize {
        self.uncommitted
    }

    /// The entry at `index`, if held.
    pub fn entry(&self, index: u64) -> Option<&Entry> {
        let at = usize::try_from(index.checked_sub(self.snap_index.saturating_add(1))?).ok()?;
        self.log.get(at)
    }

    fn quorum(&self) -> usize {
        (self.members.voters.len() / 2).saturating_add(1)
    }

    fn term_at(&self, index: u64) -> Option<u64> {
        if index == self.snap_index {
            return Some(self.snap_term);
        }
        self.entry(index).map(|e| e.term)
    }

    fn last_term(&self) -> u64 {
        self.log.last().map_or(self.snap_term, |e| e.term)
    }

    fn rand(&mut self) -> u64 {
        // xorshift64*, seeded per replica: deterministic for the host's seed.
        let mut x = self.rng | 1;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn reset_timer(&mut self) {
        let span = u64::from(self.cfg.election_ticks.max(1));
        let jitter = self.rand().checked_rem(span).unwrap_or(0);
        self.timeout = self
            .cfg
            .election_ticks
            .saturating_add(u32::try_from(jitter).unwrap_or(0));
        self.elapsed = 0;
        self.soon = None;
    }

    fn respond(&mut self, req: u64, reply: Reply) {
        self.out.push(Action::Respond { req, reply });
    }

    fn send(&mut self, to: NodeId, msg: Msg) {
        self.out.push(Action::Send { to, msg });
    }

    /// Sends after everything persisted so far is synced.
    fn send_gated(&mut self, to: NodeId, msg: Msg) {
        if self.synced >= self.issued || self.cfg.bug(Bug::UngatedReplies) {
            self.send(to, msg);
        } else {
            self.gated.push_back((self.issued, to, msg));
        }
    }

    fn persist(&mut self, hard: bool, truncate_from: Option<u64>, append: Vec<Entry>) {
        self.persist_with(hard, truncate_from, append, None, None);
    }

    fn persist_with(
        &mut self,
        hard: bool,
        truncate_from: Option<u64>,
        append: Vec<Entry>,
        rebase: Option<u64>,
        snapshot: Option<SnapWrite>,
    ) {
        if let Some(from) = truncate_from.or(rebase.map(|r| r.saturating_add(1))) {
            let keep = from.saturating_sub(1);
            self.stable = self.stable.min(keep);
            for mark in &mut self.marks {
                mark.1 = mark.1.min(keep);
            }
        }
        self.issued = inc(self.issued);
        self.marks.push_back((self.issued, self.last_index()));
        let hard = hard.then_some(HardState {
            term: self.term,
            vote: self.vote,
        });
        self.out.push(Action::Persist(Persist {
            seq: self.issued,
            hard,
            truncate_from,
            append,
            rebase,
            snapshot,
        }));
    }

    fn persist_hard(&mut self) {
        if self.cfg.bug(Bug::ForgetVote) && self.vote.is_some() {
            return;
        }
        self.persist(true, None, Vec::new());
    }

    fn on_synced(&mut self, seq: u64) {
        self.synced = self.synced.max(seq);
        while let Some(&(s, last)) = self.marks.front() {
            if s > self.synced {
                break;
            }
            self.stable = self.stable.max(last.min(self.last_index()));
            self.marks.pop_front();
        }
        while let Some(&(s, _, _)) = self.gated.front() {
            if s > self.synced {
                break;
            }
            if let Some((_, to, msg)) = self.gated.pop_front() {
                self.send(to, msg);
            }
        }
        match self.role {
            Role::Leader => self.maybe_commit(),
            Role::Candidate => self.maybe_win(),
            _ => {}
        }
    }

    /// Answers every request that waits on this node leading.
    fn fail_waiting(&mut self) {
        let waiting = std::mem::take(&mut self.waiting);
        for (_, (req, _)) in waiting {
            self.respond(req, Reply::Ambiguous);
        }
        self.uncommitted = 0;
        let reads = std::mem::take(&mut self.reads);
        for r in reads {
            self.respond(r.req, Reply::NotLeader(None));
        }
        for (req, _) in std::mem::take(&mut self.parked) {
            self.respond(req, Reply::NotLeader(None));
        }
    }

    fn become_follower(&mut self, term: u64, leader: Option<NodeId>) {
        // A sooner retry belongs to the wake that set it, not a later campaign.
        self.retry = false;
        if term > self.term {
            self.term = term;
            self.vote = None;
            self.persist_hard();
        }
        if self.role == Role::Leader {
            self.fail_waiting();
        }
        self.role = Role::Follower;
        self.settle_awake();
        self.snap_out.clear();
        self.snap_wait.clear();
        self.incoming = None;
        self.installing = None;
        self.leader = leader;
        self.votes.clear();
        self.reset_timer();
    }

    fn append_op(&mut self, op: Op) -> u64 {
        let index = inc(self.last_index());
        let entry = Entry {
            term: self.term,
            index,
            op,
        };
        let member = matches!(entry.op, Op::Member(_));
        self.log.push(entry.clone());
        self.persist(false, None, vec![entry]);
        if member {
            self.note_member_entries([index]);
        }
        index
    }
}

#[cfg(test)]
mod feed_tests;
#[cfg(test)]
mod figure8_tests;
#[cfg(test)]
mod pipeline_tests;
#[cfg(test)]
mod quiesce_tests;
#[cfg(test)]
mod split_member_tests;
#[cfg(test)]
mod stale_beat_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod unreached_tests;
