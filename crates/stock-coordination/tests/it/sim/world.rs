//! The simulated cluster: the Rust follower `r1`, two scripted managers
//! `m1` and `m2`, and a network with seeded delays, crashes and cuts. Every
//! step is ordered by (time, sequence), so a seed replays exactly.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap};

use oss_stock_coordination::wire::{PublishResponse, PublishWithJoinResponse, Rejection, encode};
use oss_stock_coordination::{
    CallFailure, CallId, CoordinationSettings, Effect, Follower, Millis, RequestId,
};
use oss_transport::node::{DiscoveryNode, TransportAddress};

use super::manager::{Manager, Outgoing};
use super::nodes::{R1, Rng, node};
use super::toy::{ToyApplier, ToyState};

/// How a cut between two nodes looks to them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cut {
    /// Connections drop and new ones are refused.
    Disconnect,
    /// Packets vanish: calls time out.
    Blackhole,
    /// Every new call fails as disconnected, but no drop of the open
    /// connection is reported.
    Refuse,
}

#[derive(Debug)]
enum Event {
    /// A manager's request reaches the follower.
    ToFollower {
        from: usize,
        call: u64,
        action: &'static str,
        body: Vec<u8>,
    },
    /// An answer to one of the follower's calls.
    FollowerAnswer {
        call: CallId,
        result: Result<Vec<u8>, CallFailure>,
    },
    /// The follower's request reaches a manager.
    ToManager {
        to: usize,
        request: u64,
        action: &'static str,
        body: Vec<u8>,
    },
    /// An answer to one of a manager's calls.
    ManagerAnswer {
        to: usize,
        call: u64,
        result: Result<Vec<u8>, CallFailure>,
    },
    /// A connection attempt's outcome.
    Connected {
        address: TransportAddress,
        node: Option<Box<DiscoveryNode>>,
    },
    /// A committed state finished applying.
    Applied { request: RequestId },
}

pub struct World {
    pub now: Millis,
    pub rng: Rng,
    queue: BinaryHeap<Reverse<(Millis, u64, usize)>>,
    events: BTreeMap<usize, Event>,
    seq: u64,
    pub follower: Follower<ToyApplier>,
    pub managers: Vec<Manager>,
    cuts: BTreeMap<String, Cut>,
    next_request: u64,
    /// The follower's open requests from managers: request id to (manager, call).
    open: BTreeMap<u64, (usize, u64)>,
    pub log: Vec<String>,
    pub max_delay: Millis,
    /// When the follower's mode last changed, and to what.
    pub modes: Vec<(Millis, String)>,
    /// Answers to requests a test made directly.
    direct: BTreeMap<u64, Result<Vec<u8>, Rejection>>,
}

impl World {
    pub fn new(seed: u64, settings: CoordinationSettings) -> Self {
        let m1 = node("m1", 1, true);
        let m2 = node("m2", 2, true);
        let r1 = node("r1", 7, false);
        let state = ToyState {
            term: 1,
            version: 1,
            uuid: "m1-1-1".into(),
            cluster_uuid: "cluster-1".into(),
            cluster_uuid_committed: true,
            manager: Some(m1.id.clone()),
            nodes: vec![m1.clone(), m2.clone()],
            unknown_custom: None,
        };
        let mut first = Manager::new(m1.clone(), state.clone(), settings.follower_check);
        first.leading = true;
        let second = Manager::new(m2.clone(), state, settings.follower_check);
        let seeds = vec![m1.address.clone(), m2.address.clone()];
        let follower = Follower::new(r1, settings, seeds, ToyApplier::default());
        Self {
            now: 0,
            rng: Rng(seed),
            queue: BinaryHeap::new(),
            events: BTreeMap::new(),
            seq: 0,
            follower,
            managers: vec![first, second],
            cuts: BTreeMap::new(),
            next_request: 1,
            open: BTreeMap::new(),
            log: Vec::new(),
            max_delay: 20,
            modes: Vec::new(),
            direct: BTreeMap::new(),
        }
    }

    fn at(&mut self, delay: Millis, event: Event) {
        self.seq += 1;
        let key = usize::try_from(self.seq).unwrap();
        self.events.insert(key, event);
        self.queue.push(Reverse((self.now + delay, self.seq, key)));
    }

    fn delay(&mut self) -> Millis {
        1 + self.rng.below(self.max_delay)
    }

    fn reachable(&self, manager: usize) -> Option<Cut> {
        if !self.managers[manager].alive {
            return Some(Cut::Disconnect);
        }
        self.cuts
            .get(&self.managers[manager].node.ephemeral_id)
            .copied()
    }

    /// Cuts the follower from a manager.
    pub fn cut(&mut self, manager: usize, cut: Cut) {
        let eph = self.managers[manager].node.ephemeral_id.clone();
        self.cuts.insert(eph, cut);
        self.log.push(format!("{} cut {manager} {cut:?}", self.now));
        if cut == Cut::Disconnect {
            let node = self.managers[manager].node.clone();
            self.follower.disconnected(self.now, &node);
            self.managers[manager].disconnected(self.now, R1);
        }
    }

    pub fn heal(&mut self, manager: usize) {
        let eph = self.managers[manager].node.ephemeral_id.clone();
        self.cuts.remove(&eph);
        self.log.push(format!("{} heal {manager}", self.now));
    }

    /// Crashes a manager: its connections drop.
    pub fn crash(&mut self, manager: usize) {
        self.managers[manager].crash();
        let node = self.managers[manager].node.clone();
        self.follower.disconnected(self.now, &node);
        self.log.push(format!("{} crash {manager}", self.now));
    }

    fn next_time(&self) -> Option<Millis> {
        let queued = self.queue.peek().map(|Reverse((at, _, _))| *at);
        let mut times = vec![queued, self.follower.next_wake()];
        times.extend(self.managers.iter().map(Manager::next_wake));
        times.into_iter().flatten().min()
    }

    /// Runs every step up to and including time `until`.
    pub fn run_until(&mut self, until: Millis) {
        self.drain();
        while let Some(next) = self.next_time() {
            if next > until {
                break;
            }
            self.now = self.now.max(next);
            while let Some(Reverse((at, _, key))) = self.queue.peek().copied() {
                if at > self.now {
                    break;
                }
                self.queue.pop();
                let event = self.events.remove(&key).expect("queued event");
                self.deliver(event);
                self.drain();
            }
            self.follower.tick(self.now);
            for manager in &mut self.managers {
                manager.tick(self.now);
            }
            self.drain();
        }
        self.now = self.now.max(until);
    }

    fn deliver(&mut self, event: Event) {
        let now = self.now;
        match event {
            Event::ToFollower {
                from,
                call,
                action,
                body,
            } => {
                let request = self.next_request;
                self.next_request += 1;
                self.open.insert(request, (from, call));
                self.log.push(format!("{now} m{} -> r1 {action}", from + 1));
                self.follower
                    .request(now, RequestId(request), action, &body);
            }
            Event::FollowerAnswer { call, result } => {
                let result = result.as_deref().map_err(Clone::clone);
                self.follower.answered(now, call, result);
            }
            Event::ToManager {
                to,
                request,
                action,
                body,
            } => {
                self.log.push(format!("{now} r1 -> m{} {action}", to + 1));
                self.managers[to].request(now, request, action, &body);
            }
            Event::ManagerAnswer { to, call, result } => {
                self.managers[to].answered(now, call, result)
            }
            Event::Connected { address, node } => match node {
                Some(node) => self.follower.connected(now, &address, *node),
                None => self.follower.connect_failed(now, &address),
            },
            Event::Applied { request } => self.follower.applied(now, request, Ok(())),
        }
    }

    fn manager_at(&self, address: &TransportAddress) -> Option<usize> {
        self.managers
            .iter()
            .position(|m| m.node.address == *address)
    }

    /// Carries out what the follower and the managers asked for.
    fn drain(&mut self) {
        loop {
            let mut moved = false;
            while let Some(effect) = self.follower.poll() {
                moved = true;
                self.follower_effect(effect);
            }
            for index in 0..self.managers.len() {
                let replies: Vec<_> = std::mem::take(&mut self.managers[index].replies);
                let outgoing: Vec<_> = std::mem::take(&mut self.managers[index].outgoing);
                for (request, result) in replies {
                    moved = true;
                    let failure = self.reachable(index);
                    let delay = self.delay();
                    match failure {
                        None => self.at(
                            delay,
                            Event::FollowerAnswer {
                                call: CallId(request),
                                result: result.map_err(CallFailure::Remote),
                            },
                        ),
                        Some(Cut::Disconnect | Cut::Refuse) => self.at(
                            1,
                            Event::FollowerAnswer {
                                call: CallId(request),
                                result: Err(CallFailure::Disconnected),
                            },
                        ),
                        Some(Cut::Blackhole) => {}
                    }
                }
                for out in outgoing {
                    moved = true;
                    self.manager_send(index, out);
                }
            }
            if !moved {
                return;
            }
        }
    }

    fn manager_send(&mut self, from: usize, out: Outgoing) {
        if out.to == R1 {
            match self.reachable(from) {
                None => {
                    let delay = self.delay();
                    self.at(
                        delay,
                        Event::ToFollower {
                            from,
                            call: out.call,
                            action: out.action,
                            body: out.body,
                        },
                    );
                }
                Some(Cut::Disconnect | Cut::Refuse) => self.at(
                    1,
                    Event::ManagerAnswer {
                        to: from,
                        call: out.call,
                        result: Err(CallFailure::Disconnected),
                    },
                ),
                Some(Cut::Blackhole) => {}
            }
            return;
        }
        // The other manager, a healthy follower of this one when alive.
        let other = self
            .managers
            .iter()
            .position(|m| m.node.ephemeral_id == out.to);
        let result = match other {
            Some(i) if self.managers[i].alive => match out.action {
                oss_stock_coordination::actions::PUBLISH_STATE => {
                    let version = self.managers[from].state.version;
                    let term = self.managers[from].state.term;
                    let response = PublishWithJoinResponse {
                        publish: PublishResponse { term, version },
                        join: None,
                    };
                    Ok(encode(1 << 20, |o| response.write(o)).unwrap())
                }
                _ => Ok(Vec::new()),
            },
            _ => Err(CallFailure::Disconnected),
        };
        let delay = self.delay();
        self.at(
            delay,
            Event::ManagerAnswer {
                to: from,
                call: out.call,
                result,
            },
        );
    }

    fn follower_effect(&mut self, effect: Effect) {
        match effect {
            Effect::Connect { address } => {
                let node = self
                    .manager_at(&address)
                    .and_then(|i| match self.reachable(i) {
                        None => Some(Box::new(self.managers[i].node.clone())),
                        Some(_) => None,
                    });
                let delay = self.delay();
                self.at(delay, Event::Connected { address, node });
            }
            // Connections are not modelled beyond a connect; a release is
            // only traced.
            Effect::Release { address } => {
                self.log
                    .push(format!("{} release {}", self.now, address.host));
            }
            Effect::Send {
                call,
                to,
                action,
                body,
            } => {
                let index = self
                    .managers
                    .iter()
                    .position(|m| m.node.ephemeral_id == to.ephemeral_id)
                    .expect("a manager");
                match self.reachable(index) {
                    None => {
                        let delay = self.delay();
                        self.at(
                            delay,
                            Event::ToManager {
                                to: index,
                                request: call.0,
                                action,
                                body,
                            },
                        );
                    }
                    Some(Cut::Disconnect | Cut::Refuse) => self.at(
                        1,
                        Event::FollowerAnswer {
                            call,
                            result: Err(CallFailure::Disconnected),
                        },
                    ),
                    Some(Cut::Blackhole) => {}
                }
            }
            Effect::Reply { request, result } => {
                let Some((to, call)) = self.open.remove(&request.0) else {
                    self.direct.insert(request.0, result);
                    return;
                };
                match self.reachable(to) {
                    None => {
                        let delay = self.delay();
                        self.at(
                            delay,
                            Event::ManagerAnswer {
                                to,
                                call,
                                result: result.map_err(CallFailure::Remote),
                            },
                        );
                    }
                    Some(Cut::Disconnect | Cut::Refuse) => self.at(
                        1,
                        Event::ManagerAnswer {
                            to,
                            call,
                            result: Err(CallFailure::Disconnected),
                        },
                    ),
                    Some(Cut::Blackhole) => {}
                }
            }
            Effect::Apply {
                request,
                term,
                version,
                ..
            } => {
                self.follower.applier_mut().apply_committed(term, version);
                self.log
                    .push(format!("{} r1 applied {term}/{version}", self.now));
                let delay = self.rng.below(4);
                self.at(delay, Event::Applied { request });
            }
            Effect::Mode { mode, leader } => {
                let name = leader.map_or_else(|| "-".to_owned(), |l| l.name);
                self.log.push(format!("{} r1 {mode:?} {name}", self.now));
                self.modes.push((self.now, format!("{mode:?} {name}")));
            }
            Effect::Halted { reason } => {
                self.log.push(format!("{} r1 halted: {reason}", self.now));
            }
        }
    }

    /// Sends the follower a request as a manager would, outside the
    /// network, and returns its answer; every other effect runs as usual.
    pub fn direct(&mut self, action: &str, body: &[u8]) -> Result<Vec<u8>, Rejection> {
        let request = 1_000_000 + self.next_request;
        self.next_request += 1;
        self.follower
            .request(self.now, RequestId(request), action, body);
        self.drain();
        self.direct.remove(&request).expect("an answer")
    }

    /// The state the follower last applied.
    pub fn applied(&self) -> Option<&ToyState> {
        self.follower.applier().applied.last()
    }

    /// Whether the follower follows manager `index` and has applied its
    /// current state, which names the follower.
    pub fn settled_on(&self, index: usize) -> bool {
        let manager = &self.managers[index];
        self.follower
            .leader()
            .is_some_and(|l| l.ephemeral_id == manager.node.ephemeral_id)
            && manager.has(R1)
            && self
                .applied()
                .is_some_and(|s| s.version == manager.state.version && s.term == manager.state.term)
    }
}
