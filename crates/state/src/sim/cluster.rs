//! The simulated cluster: nodes, network and disks on one virtual clock.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::lin::HistOp;
use super::rng::Rng;
use crate::command::{NodeId, Op, Query, Reply};
use crate::raft::{Action, Config, Entry, HardState, Input, Msg, Persist, Raft, Role};

/// The shape of one simulated cluster.
#[derive(Clone, Debug)]
pub struct SimConfig {
    /// Replicas in the group.
    pub nodes: usize,
    /// The seed of the run.
    pub seed: u64,
    /// Chance in a thousand that a message is lost.
    pub drop: u64,
    /// Chance in a thousand that a message is sent twice.
    pub dup: u64,
    /// Message delay, in ticks, from and to.
    pub delay: (u64, u64),
    /// Fsync time, in ticks, from and to.
    pub fsync: (u64, u64),
    /// Chance in a thousand that each unsynced write survives a crash
    /// (a prefix of them does).
    pub torn: u64,
    /// The replicas' settings (seed and bug as given).
    pub raft: Config,
    /// Ticks a client waits for an answer.
    pub client_timeout: u64,
}

impl SimConfig {
    /// A calm 3-replica cluster.
    pub fn new(seed: u64) -> Self {
        Self {
            nodes: 3,
            seed,
            drop: 0,
            dup: 0,
            delay: (1, 3),
            fsync: (1, 3),
            torn: 500,
            raft: Config {
                seed,
                ..Config::default()
            },
            client_timeout: 120,
        }
    }
}

/// What a client sends.
#[derive(Clone, Debug)]
pub enum Req {
    /// A change.
    Op(Op),
    /// A question.
    Query(Query),
}

pub(super) enum Event {
    Tick { node: NodeId, epoch: u64 },
    Deliver { to: NodeId, from: NodeId, msg: Msg },
    SyncDone { node: NodeId, epoch: u64, seq: u64 },
    Restart { node: NodeId },
    Request { node: NodeId, req: u64, body: Req },
    Reply { req: u64, reply: Reply },
}

#[derive(Default)]
pub(super) struct Disk {
    pub(super) hard: HardState,
    pub(super) log: Vec<Entry>,
    pub(super) pending: VecDeque<Persist>,
}

impl Disk {
    fn write(&mut self, p: Persist) {
        if let Some(h) = p.hard {
            self.hard = h;
        }
        if let Some(from) = p.truncate_from {
            self.log
                .truncate(usize::try_from(from.saturating_sub(1)).unwrap_or(0));
        }
        self.log.extend(p.append);
    }
}

pub(super) struct Node {
    pub(super) raft: Option<Raft>,
    pub(super) disk: Disk,
    pub(super) epoch: u64,
    pub(super) period: u64,
}

/// A cluster under simulation.
pub struct Sim {
    pub(super) cfg: SimConfig,
    pub(super) rng: Rng,
    /// The virtual time, in ticks.
    pub now: u64,
    seq: u64,
    queue: BTreeMap<(u64, u64), Event>,
    pub(super) nodes: Vec<Node>,
    pub(super) blocked: BTreeSet<(NodeId, NodeId)>,
    leaders: BTreeMap<u64, NodeId>,
    applied: BTreeMap<u64, u64>,
    pub(super) violations: Vec<String>,
    pub(super) history: BTreeMap<String, Vec<HistOp>>,
    pub(super) answers: BTreeMap<u64, Reply>,
    pub(super) pending: BTreeMap<u64, super::workload::Pending>,
    pub(super) clients: Vec<super::workload::Client>,
    pub(super) next_req: u64,
    events: u64,
}

impl Sim {
    /// A cluster of `cfg.nodes` replicas, all up, nothing sent.
    pub fn new(cfg: SimConfig) -> Self {
        let mut sim = Self {
            rng: Rng::new(cfg.seed),
            now: 0,
            seq: 0,
            queue: BTreeMap::new(),
            nodes: Vec::new(),
            blocked: BTreeSet::new(),
            leaders: BTreeMap::new(),
            applied: BTreeMap::new(),
            violations: Vec::new(),
            history: BTreeMap::new(),
            answers: BTreeMap::new(),
            pending: BTreeMap::new(),
            clients: Vec::new(),
            next_req: 1,
            events: 0,
            cfg,
        };
        for _ in 0..sim.cfg.nodes {
            sim.nodes.push(Node {
                raft: None,
                disk: Disk::default(),
                epoch: 0,
                period: 1,
            });
        }
        for id in 0..sim.cfg.nodes {
            sim.start(id as NodeId);
        }
        sim
    }

    pub(super) fn schedule(&mut self, delay: u64, event: Event) {
        self.seq = self.seq.saturating_add(1);
        self.queue
            .insert((self.now.saturating_add(delay), self.seq), event);
    }

    fn voters(&self) -> Vec<NodeId> {
        (0..self.cfg.nodes as NodeId).collect()
    }

    fn start(&mut self, id: NodeId) {
        let voters = self.voters();
        let mut cfg = self.cfg.raft.clone();
        cfg.seed = self.cfg.seed ^ self.rng.draw();
        let period = self.rng.range(1, 3);
        let Some(node) = self.nodes.get_mut(id as usize) else {
            return;
        };
        node.period = period;
        node.raft = Some(Raft::new(
            id,
            voters,
            cfg,
            node.disk.hard,
            node.disk.log.clone(),
        ));
        let epoch = node.epoch;
        self.schedule(period, Event::Tick { node: id, epoch });
    }

    /// Stops replica `id`: what it had not synced is lost, except a random
    /// prefix of its pending writes.
    pub fn crash(&mut self, id: NodeId) {
        let torn = self.cfg.torn;
        let idx = id as usize;
        let Some(node) = self.nodes.get_mut(idx) else {
            return;
        };
        if node.raft.is_none() {
            return;
        }
        let writes: Vec<Persist> = node.disk.pending.drain(..).collect();
        let mut survive = true;
        let mut keep = Vec::new();
        for w in writes {
            survive = survive && self.rng.chance(torn);
            if survive {
                keep.push(w);
            }
        }
        if let Some(node) = self.nodes.get_mut(idx) {
            for w in keep {
                node.disk.write(w);
            }
            node.raft = None;
            node.epoch = node.epoch.saturating_add(1);
        }
    }

    /// Restarts replica `id` from its disk, if it is down.
    pub fn restart(&mut self, id: NodeId) {
        if self
            .nodes
            .get(id as usize)
            .is_some_and(|n| n.raft.is_none())
        {
            self.start(id);
        }
    }

    /// Whether replica `id` is up.
    pub fn is_up(&self, id: NodeId) -> bool {
        self.nodes
            .get(id as usize)
            .is_some_and(|n| n.raft.is_some())
    }

    /// The replica `id`, while it is up.
    pub fn raft(&self, id: NodeId) -> Option<&Raft> {
        self.nodes.get(id as usize).and_then(|n| n.raft.as_ref())
    }

    /// A replica that believes it leads, in the highest term.
    pub fn leader(&self) -> Option<NodeId> {
        self.nodes
            .iter()
            .filter_map(|n| n.raft.as_ref())
            .filter(|r| r.role() == Role::Leader)
            .max_by_key(|r| r.term())
            .map(Raft::id)
    }

    /// Everything the invariant checks found wrong so far.
    pub fn violations(&self) -> &[String] {
        &self.violations
    }

    pub(super) fn net_send(&mut self, from: NodeId, to: NodeId, msg: Msg) {
        if self.blocked.contains(&(from, to)) || self.rng.chance(self.cfg.drop) {
            return;
        }
        let copies = if self.rng.chance(self.cfg.dup) { 2 } else { 1 };
        for _ in 0..copies {
            let (lo, hi) = self.cfg.delay;
            let d = self.rng.range(lo, hi);
            self.schedule(
                d,
                Event::Deliver {
                    to,
                    from,
                    msg: msg.clone(),
                },
            );
        }
    }

    pub(super) fn client_delay(&mut self) -> u64 {
        let (lo, hi) = self.cfg.delay;
        self.rng.range(lo, hi)
    }

    fn step(&mut self, id: NodeId, input: Input) {
        let Some(raft) = self
            .nodes
            .get_mut(id as usize)
            .and_then(|n| n.raft.as_mut())
        else {
            return;
        };
        let actions = raft.step(input);
        self.check(id);
        let epoch = self.nodes.get(id as usize).map_or(0, |n| n.epoch);
        for action in actions {
            match action {
                Action::Send { to, msg } => self.net_send(id, to, msg),
                Action::Persist(p) => {
                    let seq = p.seq;
                    if let Some(n) = self.nodes.get_mut(id as usize) {
                        n.disk.pending.push_back(p);
                    }
                    let (lo, hi) = self.cfg.fsync;
                    let d = self.rng.range(lo, hi);
                    self.schedule(
                        d,
                        Event::SyncDone {
                            node: id,
                            epoch,
                            seq,
                        },
                    );
                }
                Action::Respond { req, reply } => {
                    if self.rng.chance(self.cfg.drop) {
                        continue;
                    }
                    let d = self.client_delay();
                    self.schedule(d, Event::Reply { req, reply });
                }
            }
        }
    }

    /// The safety checks that need no history: one leader a term, and every
    /// replica applying the same entries.
    fn check(&mut self, id: NodeId) {
        let Some(raft) = self.nodes.get(id as usize).and_then(|n| n.raft.as_ref()) else {
            return;
        };
        let mut found = Vec::new();
        if raft.role() == Role::Leader {
            let prior = *self.leaders.entry(raft.term()).or_insert(id);
            if prior != id {
                found.push(format!(
                    "two leaders in term {}: {prior} and {id}",
                    raft.term()
                ));
            }
        }
        let (idx, digest) = (raft.applied_index(), raft.digest());
        if idx > 0 {
            let seen = *self.applied.entry(idx).or_insert(digest);
            if seen != digest {
                found.push(format!("replicas applied different entries at index {idx}"));
            }
        }
        self.violations.extend(found);
    }

    /// Sends a request straight to replica `node` and runs the simulation
    /// until it is answered, or `ticks` pass.
    pub fn ask(&mut self, node: NodeId, body: Req, ticks: u64) -> Option<Reply> {
        let req = self.next_req;
        self.next_req = self.next_req.saturating_add(0x1_0000_0000);
        self.schedule(1, Event::Request { node, req, body });
        for _ in 0..ticks {
            self.advance();
            if let Some(r) = self.answers.remove(&req) {
                return Some(r);
            }
        }
        None
    }

    /// Checks log matching across the live replicas.
    pub fn check_logs(&mut self) {
        let logs: Vec<(NodeId, Vec<(u64, u64)>)> = self
            .nodes
            .iter()
            .filter_map(|n| n.raft.as_ref())
            .map(|r| {
                let v = (1..=r.last_index())
                    .filter_map(|i| r.entry(i).map(|e| (e.term, e.op.fingerprint())))
                    .collect();
                (r.id(), v)
            })
            .collect();
        for (i, (a, la)) in logs.iter().enumerate() {
            for (b, lb) in logs.iter().skip(i.saturating_add(1)) {
                // The last index where terms agree must agree on the whole prefix.
                let agree = la.iter().zip(lb).rposition(|(x, y)| x.0 == y.0);
                if let Some(at) = agree
                    && la
                        .iter()
                        .zip(lb)
                        .take(at.saturating_add(1))
                        .any(|(x, y)| x != y)
                {
                    self.violations
                        .push(format!("logs of {a} and {b} diverge below index {at}"));
                }
            }
        }
    }

    /// Runs one tick of virtual time: every event due now, then the clock.
    pub fn advance(&mut self) {
        while let Some((&(t, _), _)) = self.queue.first_key_value() {
            if t > self.now {
                break;
            }
            let Some((_, event)) = self.queue.pop_first() else {
                break;
            };
            self.events = self.events.saturating_add(1);
            self.handle(event);
        }
        self.now = self.now.saturating_add(1);
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::Tick { node, epoch } => {
                let Some(n) = self.nodes.get(node as usize) else {
                    return;
                };
                if n.epoch != epoch || n.raft.is_none() {
                    return;
                }
                let period = n.period;
                self.step(node, Input::Tick);
                self.schedule(period, Event::Tick { node, epoch });
            }
            Event::Deliver { to, from, msg } => self.step(to, Input::Recv { from, msg }),
            Event::SyncDone { node, epoch, seq } => {
                let Some(n) = self.nodes.get_mut(node as usize) else {
                    return;
                };
                if n.epoch != epoch || n.raft.is_none() {
                    return;
                }
                while n.disk.pending.front().is_some_and(|p| p.seq <= seq) {
                    if let Some(p) = n.disk.pending.pop_front() {
                        n.disk.write(p);
                    }
                }
                self.step(node, Input::Synced { seq });
            }
            Event::Restart { node } => self.restart(node),
            Event::Request { node, req, body } => match body {
                Req::Op(op) => self.step(node, Input::Propose { req, op }),
                Req::Query(query) => self.step(node, Input::Read { req, query }),
            },
            Event::Reply { req, reply } => self.on_reply(req, reply),
        }
        if self.events.is_multiple_of(64) {
            self.check_logs();
        }
    }
}
