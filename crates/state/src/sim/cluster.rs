//! The simulated cluster: nodes, network and disks on one virtual clock.

use std::collections::{BTreeMap, BTreeSet};

use super::disk::SimDisk;
use super::lin::HistOp;
use super::rng::Rng;
use crate::command::{NodeId, Op, Query, Reply};
use crate::raft::{Action, Config, Input, Msg, Raft, Role};
use crate::wal::{Wal, WalError};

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
    /// Bytes a log segment grows to before the next one starts.
    pub segment_bytes: u64,
    /// Chance in a thousand that a log sync fails.
    pub sync_fail: u64,
    /// A fault to plant in every replica's log.
    pub wal_bug: crate::wal::WalBug,
    /// A snapshot is taken when this many entries were applied since the
    /// last (0 for never).
    pub snapshot_every: u64,
    /// Bytes of a snapshot file sent in one message.
    pub snapshot_chunk: usize,
    /// A fault to plant in the host's snapshot handling.
    pub snap_bug: SnapBug,
}

/// A deliberately planted fault in how the host handles snapshots.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SnapBug {
    /// The real behaviour.
    #[default]
    None,
    /// The log is cut before the snapshot is durable.
    CompactBeforeDurable,
    /// A snapshot file with no trailer is loaded.
    TrustTornSnapshot,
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
            segment_bytes: 64 << 20,
            sync_fail: 0,
            wal_bug: crate::wal::WalBug::None,
            snapshot_every: 0,
            snapshot_chunk: 1 << 20,
            snap_bug: SnapBug::None,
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
    Tick {
        node: NodeId,
        epoch: u64,
    },
    Deliver {
        to: NodeId,
        from: NodeId,
        msg: Msg,
    },
    SyncDone {
        node: NodeId,
        epoch: u64,
        seq: u64,
    },
    SnapDone {
        node: NodeId,
        epoch: u64,
        index: u64,
    },
    Restart {
        node: NodeId,
    },
    Request {
        node: NodeId,
        req: u64,
        body: Req,
    },
    Reply {
        req: u64,
        reply: Reply,
    },
}

pub(super) struct Node {
    pub(super) raft: Option<Raft>,
    pub(super) disk: std::sync::Arc<SimDisk>,
    pub(super) wal: Option<Wal>,
    pub(super) epoch: u64,
    pub(super) period: u64,
    /// The index of a snapshot written and not yet durable.
    pub(super) snapping: Option<u64>,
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
    pub(super) leaders: BTreeMap<u64, NodeId>,
    pub(super) applied: BTreeMap<u64, u64>,
    pub(super) state_at: BTreeMap<u64, u64>,
    pub(super) taken: u64,
    pub(super) installed: u64,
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
            state_at: BTreeMap::new(),
            taken: 0,
            installed: 0,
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
                disk: SimDisk::new(sim.cfg.seed ^ 0xd15c ^ sim.nodes.len() as u64),
                wal: None,
                epoch: 0,
                period: 1,
                snapping: None,
            });
        }
        let sync_fail = sim.cfg.sync_fail;
        for n in &sim.nodes {
            n.disk.set_sync_failure(sync_fail);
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
        let (wal, recovered) = match Wal::open_with(node.disk.clone(), self.cfg.segment_bytes) {
            Ok(opened) => opened,
            Err(WalError::Corrupt(why)) => {
                self.violations
                    .push(format!("replica {id} found its log corrupt: {why}"));
                return;
            }
            Err(WalError::Io(_)) => {
                let d = self.rng.range(5, 40);
                self.schedule(d, Event::Restart { node: id });
                return;
            }
        };
        let mut wal = wal;
        wal.plant(self.cfg.wal_bug);
        node.wal = Some(wal);
        node.snapping = None;
        let begin = super::snaps::Start {
            id,
            voters,
            cfg,
            bug: self.cfg.snap_bug,
            state_at: &self.state_at,
        };
        let raft = match super::snaps::restore(node, begin, recovered, &mut self.violations) {
            Ok(r) => r,
            Err(true) => {
                let d = self.rng.range(5, 40);
                self.schedule(d, Event::Restart { node: id });
                return;
            }
            Err(false) => return,
        };
        node.raft = Some(raft);
        let epoch = node.epoch;
        self.schedule(period, Event::Tick { node: id, epoch });
    }

    /// Stops replica `id`: what it had not synced is lost, except a random
    /// prefix of the bytes it had written.
    pub fn crash(&mut self, id: NodeId) {
        let torn = self.cfg.torn;
        let Some(node) = self.nodes.get_mut(id as usize) else {
            return;
        };
        if node.raft.is_none() {
            return;
        }
        node.disk.crash(torn);
        node.raft = None;
        node.wal = None;
        node.epoch = node.epoch.saturating_add(1);
    }

    /// A replica whose disk failed stops, and starts again later.
    pub(super) fn fail_stop(&mut self, id: NodeId) {
        self.crash(id);
        let d = self.rng.range(5, 40);
        self.schedule(d, Event::Restart { node: id });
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

    /// Snapshots made durable so far, and snapshots installed from a
    /// leader.
    pub fn snapshots(&self) -> (u64, u64) {
        (self.taken, self.installed)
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
        let Some(msg) = self.over_the_wire(from, msg) else {
            return;
        };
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

    pub(super) fn step(&mut self, id: NodeId, input: Input) {
        let Some(raft) = self
            .nodes
            .get_mut(id as usize)
            .and_then(|n| n.raft.as_mut())
        else {
            return;
        };
        let actions = raft.step(input);
        self.check(id);
        self.maybe_snapshot(id);
        let epoch = self.nodes.get(id as usize).map_or(0, |n| n.epoch);
        for action in actions {
            match action {
                Action::Send { to, msg } => self.net_send(id, to, msg),
                Action::ReadSnapshot {
                    to,
                    term,
                    index,
                    snap_term,
                    offset,
                } => {
                    self.send_snapshot_chunk(id, to, (term, index, snap_term), offset);
                }
                Action::Persist(p) => {
                    let seq = p.seq;
                    let snap = p.snapshot.clone();
                    if let Some(w) = &snap
                        && !self.write_snapshot_piece(id, w)
                    {
                        return;
                    }
                    let wrote = self
                        .nodes
                        .get_mut(id as usize)
                        .and_then(|n| n.wal.as_mut())
                        .map(|w| w.write(&p));
                    if !matches!(wrote, Some(Ok(()))) {
                        self.fail_stop(id);
                        return;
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
                    if let Some(w) = snap
                        && w.done
                    {
                        self.finish_snapshot_install(id, w.index);
                    }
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
                if !n.wal.as_mut().is_some_and(|w| w.sync().is_ok()) {
                    self.fail_stop(node);
                    return;
                }
                self.step(node, Input::Synced { seq });
            }
            Event::SnapDone { node, epoch, index } => self.snapshot_durable(node, epoch, index),
            Event::Restart { node } => self.restart(node),
            Event::Request { node, req, body } => match body {
                Req::Op(op) => self.step(node, Input::Propose { req, op }),
                Req::Query(query) => self.step(node, Input::Read { req, query }),
            },
            Event::Reply { req, reply } => self.on_reply(req, reply),
        }
        if self.events.is_multiple_of(64) {
            self.check_logs();
            self.check_feeds();
        }
    }
}
