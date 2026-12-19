//! Clients and chaos: what drives a simulated cluster and what is
//! recorded for the checker.

use std::collections::BTreeMap;

use super::cluster::{Event, Req, Sim};
use super::lin::{Call, HistOp, Res, check_all};
use super::rng::mix;
use crate::command::{NodeId, Op, Query, Reply};
use oss_blob::register::SwapOutcome;

/// How hard the simulation hurts the group.
#[derive(Clone, Debug, Default)]
pub struct Chaos {
    /// Chance in a thousand each tick that a replica crashes.
    pub crash: u64,
    /// Ticks a crashed replica stays down, from and to.
    pub down: (u64, u64),
    /// Chance in a thousand each tick that the leader is asked for the
    /// next member change.
    pub member: u64,
    /// Chance in a thousand each tick that the partitions change.
    pub partition: u64,
}

pub(super) struct Client {
    ready_at: u64,
    seen: BTreeMap<String, u64>,
}

pub(super) struct Pending {
    client: usize,
    key: String,
    call: Call,
    body: Req,
    invoke: u64,
    deadline: u64,
    tries: u32,
}

impl Sim {
    /// Adds `n` clients that will issue operations on `keys` registers.
    pub fn add_clients(&mut self, n: usize) {
        for _ in 0..n {
            self.clients.push(Client {
                ready_at: 0,
                seen: BTreeMap::new(),
            });
        }
    }

    /// Removes every partition.
    pub fn heal(&mut self) {
        self.blocked.clear();
    }

    /// Blocks messages from `from` to `to`, one way.
    pub fn block(&mut self, from: NodeId, to: NodeId) {
        self.blocked.insert((from, to));
    }

    /// Blocks messages between `a` and `b`, both ways.
    pub fn block_both(&mut self, a: NodeId, b: NodeId) {
        self.blocked.insert((a, b));
        self.blocked.insert((b, a));
    }

    fn random_node(&mut self) -> NodeId {
        self.rng.below(self.cfg.nodes as u64)
    }

    fn chaos(&mut self, chaos: &Chaos) {
        if self.rng.chance(chaos.member) {
            self.member_step();
        }
        if self.rng.chance(chaos.crash) {
            let id = self.random_node();
            let id = match self.leader() {
                Some(l) if self.rng.chance(500) => l,
                _ => id,
            };
            if self.is_up(id) {
                self.crash(id);
                let d = self.rng.range(chaos.down.0, chaos.down.1.max(chaos.down.0));
                self.schedule(d, Event::Restart { node: id });
            }
        }
        if self.rng.chance(chaos.partition) {
            self.blocked.clear();
            let n = self.cfg.nodes as u64;
            match self.rng.below(4) {
                0 => {}
                1 => {
                    // Half the time, cut off whoever leads.
                    let a = match self.leader() {
                        Some(l) if self.rng.chance(600) => l,
                        _ => self.random_node(),
                    };
                    for b in (0..n).filter(|b| *b != a) {
                        self.blocked.insert((a, b));
                        self.blocked.insert((b, a));
                    }
                }
                2 => {
                    let cut = self.rng.range(1, n.saturating_sub(1).max(1));
                    let offset = self.random_node();
                    for a in 0..n {
                        for b in 0..n {
                            let in_a = a.saturating_add(offset).checked_rem(n).unwrap_or(0) < cut;
                            let in_b = b.saturating_add(offset).checked_rem(n).unwrap_or(0) < cut;
                            if in_a != in_b {
                                self.blocked.insert((a, b));
                            }
                        }
                    }
                }
                _ => {
                    let (a, b) = (self.random_node(), self.random_node());
                    self.blocked.insert((a, b));
                }
            }
        }
    }

    fn issue(&mut self, client: usize, keys: u64) {
        // A key that already holds as many operations as the checker takes
        // is retired for a fresh one.
        let mut slot = self.rng.below(keys.max(1));
        let key = loop {
            let k = format!("k{slot}");
            let used = self.history.get(&k).map_or(0, Vec::len);
            if used < 90 {
                break k;
            }
            slot = slot.saturating_add(keys.max(1));
        };
        let req = self.next_req;
        self.next_req = self.next_req.saturating_add(1);
        let rand = mix(req);
        let seen = self
            .clients
            .get(client)
            .and_then(|c| c.seen.get(&key).copied())
            .unwrap_or(0);
        let expected = if self.rng.chance(150) {
            seen.wrapping_add(7)
        } else {
            seen
        };
        let value = format!("v{req}").into_bytes();
        let (call, body) = match self.rng.below(100) {
            0..=34 => (Call::Get, Req::Query(Query::Get { key: key.clone() })),
            35..=54 => (
                Call::Create {
                    value: value.clone(),
                    rand,
                },
                Req::Op(Op::Create {
                    key: key.clone(),
                    value,
                    rand,
                }),
            ),
            55..=84 => (
                Call::Swap {
                    expected,
                    value: value.clone(),
                    rand,
                },
                Req::Op(Op::Swap {
                    key: key.clone(),
                    expected,
                    value,
                    rand,
                }),
            ),
            _ => (
                Call::Delete { expected },
                Req::Op(Op::Delete {
                    key: key.clone(),
                    expected,
                }),
            ),
        };
        let node = self.random_node();
        let d = self.client_delay();
        self.schedule(
            d,
            Event::Request {
                node,
                req,
                body: body.clone(),
            },
        );
        let deadline = self.now.saturating_add(self.cfg.client_timeout);
        self.pending.insert(
            req,
            Pending {
                client,
                key,
                call,
                body,
                invoke: self.now,
                deadline,
                tries: 0,
            },
        );
        if let Some(c) = self.clients.get_mut(client) {
            c.ready_at = u64::MAX;
        }
    }

    fn finish_op(&mut self, p: Pending, ret: Option<u64>, res: Option<Res>) {
        if let Some(c) = self.clients.get_mut(p.client) {
            c.ready_at = self.now.saturating_add(self.rng.range(1, 5));
            match &res {
                Some(Res::Swap(SwapOutcome::Applied(g) | SwapOutcome::Conflict(Some(g)))) => {
                    c.seen.insert(p.key.clone(), *g);
                }
                Some(Res::Value(Some((g, _)))) => {
                    c.seen.insert(p.key.clone(), *g);
                }
                Some(Res::Value(None) | Res::Deleted(true)) => {
                    c.seen.insert(p.key.clone(), 0);
                }
                _ => {}
            }
        }
        self.history.entry(p.key).or_default().push(HistOp {
            invoke: p.invoke,
            ret,
            call: p.call,
            res,
        });
    }

    fn drop_op(&mut self, p: &Pending) {
        if let Some(c) = self.clients.get_mut(p.client) {
            c.ready_at = self.now.saturating_add(self.rng.range(1, 5));
        }
    }

    pub(super) fn on_reply(&mut self, req: u64, reply: Reply) {
        let Some(p) = self.pending.get_mut(&req) else {
            self.answers.insert(req, reply);
            return;
        };
        match reply {
            Reply::NotLeader(hint) => {
                p.tries = p.tries.saturating_add(1);
                if p.tries > 60 {
                    if let Some(p) = self.pending.remove(&req) {
                        self.drop_op(&p);
                    }
                    return;
                }
                let body = p.body.clone();
                p.deadline = self.now.saturating_add(self.cfg.client_timeout);
                let node = hint.unwrap_or_else(|| self.random_node());
                let d = self.client_delay().saturating_add(2);
                self.schedule(d, Event::Request { node, req, body });
            }
            Reply::Busy
            | Reply::Refused(_)
            | Reply::Done
            | Reply::Page { .. }
            | Reply::Values { .. }
            | Reply::Changes { .. }
            | Reply::Watched { .. }
            | Reply::WrongRange { .. }
            | Reply::Moving { .. }
            | Reply::Range(_)
            | Reply::SplitPoint { .. }
            | Reply::Members(_)
            | Reply::Progress { .. }
            | Reply::TooOld => {
                if let Some(p) = self.pending.remove(&req) {
                    self.drop_op(&p);
                }
            }
            Reply::Ambiguous => {
                if let Some(p) = self.pending.remove(&req) {
                    self.finish_op(p, None, None);
                }
            }
            Reply::Swap(o) => self.answered(req, Res::Swap(o)),
            Reply::Deleted(b) => self.answered(req, Res::Deleted(b)),
            Reply::Value(v) => self.answered(req, Res::Value(v)),
        }
    }

    fn answered(&mut self, req: u64, res: Res) {
        if let Some(p) = self.pending.remove(&req) {
            let now = self.now;
            self.finish_op(p, Some(now), Some(res));
        }
    }

    fn time_out(&mut self) {
        let due: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, p)| p.deadline <= self.now)
            .map(|(r, _)| *r)
            .collect();
        for req in due {
            let Some(p) = self.pending.remove(&req) else {
                continue;
            };
            if matches!(p.call, Call::Get) {
                self.drop_op(&p);
            } else {
                self.finish_op(p, None, None);
            }
        }
    }

    /// Runs `ticks` of virtual time with the clients issuing operations
    /// on `keys` registers and `chaos` hurting the group.
    pub fn run(&mut self, ticks: u64, keys: u64, chaos: &Chaos) {
        for _ in 0..ticks {
            self.chaos(chaos);
            self.drive(keys, true);
            self.advance();
        }
    }

    fn drive(&mut self, keys: u64, issue: bool) {
        self.time_out();
        if !issue {
            return;
        }
        for c in 0..self.clients.len() {
            if self.clients.get(c).is_some_and(|c| c.ready_at <= self.now) {
                self.issue(c, keys);
            }
        }
    }

    /// Heals everything, restarts every replica and runs until every
    /// request has an answer or a timeout, or `ticks` pass.
    pub fn settle(&mut self, ticks: u64) {
        self.heal();
        self.cfg.drop = 0;
        self.cfg.dup = 0;
        for id in 0..self.cfg.nodes as NodeId {
            self.restart(id);
        }
        for _ in 0..ticks {
            self.drive(0, false);
            self.advance();
            if self.pending.is_empty() {
                break;
            }
        }
    }

    /// The first thing wrong: an invariant, or a history no order explains.
    ///
    /// # Errors
    ///
    /// A description of it.
    pub fn verdict(&self) -> Result<(), String> {
        if let Some(v) = self.violations.first() {
            return Err(v.clone());
        }
        check_all(&self.history)
            .map_err(|e| format!("key {} is not linearizable: {:?}", e.key, e.ops))
    }

    /// The operations recorded so far.
    pub fn recorded(&self) -> usize {
        self.history.values().map(Vec::len).sum()
    }

    /// How many recorded operations were answered.
    pub fn answered_ops(&self) -> usize {
        self.history
            .values()
            .flatten()
            .filter(|o| o.ret.is_some())
            .count()
    }
}
