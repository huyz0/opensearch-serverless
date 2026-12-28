//! The follower: `Coordinator` for a node that is never elected cluster
//! manager, as a sans-IO state machine.
//!
//! The host feeds it what happens (a request, a call's answer, a
//! connection made or lost, a committed state applied, the time) and
//! drains the [`Effect`]s it asks for (connect, send, reply, apply). Time
//! is milliseconds the host supplies; the follower never reads a clock, so
//! a simulation replays exactly.

mod calls;
pub(crate) mod inbound;
mod leader;
mod outbox;
mod peers;
mod standing;

use std::collections::BTreeMap;

use oss_transport::node::{DiscoveryNode, TransportAddress};

use crate::applier::Applier;
use crate::settings::{CoordinationSettings, Millis};
use crate::state::{Accepted, CoordinationState};
use crate::wire::{Join, JoinRequest, Rejection};
use leader::LeaderChecker;
use outbox::Outbox;
use peers::{Ctx, PeerFinder};

/// A request the host received, named so its reply can be matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RequestId(pub u64);

/// A call the follower made, named so its answer can be matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CallId(pub u64);

/// The follower's mode. It never leads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Looking for a cluster manager.
    Candidate,
    /// Following one.
    Follower,
}

/// Why a call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallFailure {
    /// The connection to the node is gone, or could not be made
    /// (`ConnectTransportException`, `NodeDisconnectedException`).
    Disconnected,
    /// No answer before the call's deadline. The follower raises this
    /// itself from [`Follower::tick`].
    TimedOut,
    /// The node refused this one as unhealthy
    /// (`NodeHealthCheckFailureException`).
    Unhealthy,
    /// Any other failure the node answered.
    Remote(Rejection),
}

/// What the follower asks of its host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Connect to the address and handshake; report
    /// [`Follower::connected`] or [`Follower::connect_failed`].
    Connect {
        /// Where.
        address: TransportAddress,
    },
    /// Release the connection to the address: discovery no longer needs
    /// it. The host closes it unless something else uses it (the
    /// connection to the manager followed, which the leader check uses).
    Release {
        /// Where.
        address: TransportAddress,
    },
    /// Send a request; report its answer to [`Follower::answered`]. The
    /// host answers every call: a join has no deadline of its own, so a
    /// call left unanswered holds its join until its connection drops and
    /// [`Follower::disconnected`] fails it.
    Send {
        /// The call.
        call: CallId,
        /// To whom.
        to: DiscoveryNode,
        /// The action name.
        action: &'static str,
        /// The request's bytes.
        body: Vec<u8>,
    },
    /// Answer a request: the response's bytes (empty for
    /// `TransportResponse.Empty`) or the failure. The host sends a
    /// failure as the Java's `OutboundHandler.sendErrorResponse` does:
    /// the [`Rejection`]'s bytes wrapped in a `RemoteTransportException`
    /// naming this node and the action.
    Reply {
        /// The request answered.
        request: RequestId,
        /// The answer.
        result: Result<Vec<u8>, Rejection>,
    },
    /// Apply the state committed at `term` and `version`, which
    /// [`Applier::commit`] was told to keep; report [`Follower::applied`]
    /// when done, and the commit is answered then. A publication accepted
    /// meanwhile does not replace it.
    Apply {
        /// The commit request.
        request: RequestId,
        /// The committed term.
        term: i64,
        /// The committed version.
        version: i64,
        /// Whether a manager is known: when not (a candidate), the state is
        /// applied with the no-cluster-manager block.
        manager_known: bool,
    },
    /// The mode or the manager followed changed. On becoming a candidate
    /// the host applies its applied state again with the
    /// no-cluster-manager block (`Coordinator.becomeCandidate`).
    Mode {
        /// The new mode.
        mode: Mode,
        /// The manager followed.
        leader: Option<DiscoveryNode>,
    },
    /// A term or a state could not be made durable
    /// ([`Applier::store_term`] and the like): the follower answers no
    /// request after it, sends nothing more, ignores every later event and
    /// has no next wake, so the managers drop this node; a follower first
    /// reports [`Effect::Mode`] as a candidate. The term or state the
    /// write was for may stand in memory, never answered. The host reports
    /// `reason`; only a restart, which reads the durable state again,
    /// brings the node back.
    Halted {
        /// The failed write.
        reason: String,
    },
}

/// The most joins in flight at once (`pendingOutgoingJoins`).
const MAX_PENDING_JOINS: usize = 64;

/// The follower.
#[derive(Debug)]
pub struct Follower<A: Applier> {
    local: DiscoveryNode,
    settings: CoordinationSettings,
    applier: A,
    state: CoordinationState,
    mode: Option<Mode>,
    last_known_leader: Option<DiscoveryNode>,
    last_join: Option<Join>,
    accepted_managers: Vec<DiscoveryNode>,
    peers: PeerFinder,
    checker: LeaderChecker,
    out: Outbox,
    pending_joins: BTreeMap<u64, (String, JoinRequest)>,
    next_join: u64,
    now: Millis,
    max_state_bytes: usize,
    halted: Option<String>,
    suspended: bool,
}

impl<A: Applier> Follower<A> {
    /// A follower for `local`, probing `seeds` (`discovery.seed_hosts`,
    /// resolved by the host). Call [`Follower::start`] to begin.
    pub fn new(
        local: DiscoveryNode,
        settings: CoordinationSettings,
        seeds: Vec<TransportAddress>,
        applier: A,
    ) -> Self {
        let peers = PeerFinder::new(local.address.clone(), seeds);
        Self {
            local,
            settings,
            applier,
            state: CoordinationState::default(),
            mode: None,
            last_known_leader: None,
            last_join: None,
            accepted_managers: Vec::new(),
            peers,
            checker: LeaderChecker::default(),
            out: Outbox::default(),
            pending_joins: BTreeMap::new(),
            next_join: 0,
            now: 0,
            max_state_bytes: inbound::MAX_STATE_BYTES,
            halted: None,
            suspended: false,
        }
    }

    /// Takes up the durable `term` and last `accepted` state a voter kept
    /// across its restart, before [`Follower::start`]: a term it voted in
    /// is never voted in again.
    pub fn restore(&mut self, term: i64, accepted: Accepted) {
        self.state = CoordinationState::restored(term, accepted);
    }

    /// Why the follower halted ([`Effect::Halted`]), if it did.
    pub fn halted(&self) -> Option<&str> {
        self.halted.as_deref()
    }

    /// Sets the largest cluster state accepted, once inflated: the host
    /// passes what its memory budget holds for one state (a publication or
    /// a join validation inflates one at a time).
    pub fn set_state_limit(&mut self, bytes: usize) {
        self.max_state_bytes = bytes;
    }

    /// `startInitialJoin`: become a candidate and look for the manager.
    pub fn start(&mut self, now: Millis) {
        self.now = now;
        self.become_candidate();
    }

    /// Replaces the seed addresses, as a re-resolved `discovery.seed_hosts`.
    pub fn set_seeds(&mut self, seeds: Vec<TransportAddress>) {
        self.peers.set_seeds(seeds);
    }

    /// The next effect to perform, oldest first.
    pub fn poll(&mut self) -> Option<Effect> {
        self.out.pop()
    }

    /// When [`Follower::tick`] next has work: a peer-finder round, a leader
    /// check, or a call's deadline.
    pub fn next_wake(&self) -> Option<Millis> {
        if self.halted.is_some() {
            return None;
        }
        [
            self.peers.next_wake(),
            self.checker.next_wake(),
            self.out.next_deadline(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// The time moved to `now`: fail calls past their deadline, run what is
    /// due.
    pub fn tick(&mut self, now: Millis) {
        self.now = self.now.max(now);
        if self.halted.is_some() {
            return;
        }
        for purpose in self.out.expired(self.now) {
            self.call_failed(purpose, CallFailure::TimedOut);
        }
        if self.peers.next_wake().is_some_and(|at| at <= self.now) {
            let mut ctx = Ctx {
                now: self.now,
                local: &self.local,
                settings: &self.settings,
                out: &mut self.out,
            };
            self.peers.wake_up(&mut ctx);
        }
        if self.checker.next_wake().is_some_and(|at| at <= self.now) {
            let verdict = self.checker.wake(
                &self.local,
                &self.settings.leader_check,
                self.now,
                &mut self.out,
            );
            self.on_verdict(verdict);
        }
    }

    /// The host connected to `address` and the handshake named `node`.
    pub fn connected(&mut self, now: Millis, address: &TransportAddress, node: DiscoveryNode) {
        self.now = self.now.max(now);
        if self.halted.is_some() {
            return;
        }
        let mut ctx = Ctx {
            now: self.now,
            local: &self.local,
            settings: &self.settings,
            out: &mut self.out,
        };
        self.peers.connected(address, node, &mut ctx);
    }

    /// The host could not connect to `address`.
    pub fn connect_failed(&mut self, now: Millis, address: &TransportAddress) {
        self.now = self.now.max(now);
        if self.halted.is_some() {
            return;
        }
        self.peers.connect_failed(address);
    }

    /// The connection to `node` dropped (`onNodeDisconnected`). Every call
    /// in flight to it fails as [`CallFailure::Disconnected`], as the
    /// Java's `TransportService` fails their handlers.
    pub fn disconnected(&mut self, now: Millis, node: &DiscoveryNode) {
        self.now = self.now.max(now);
        if self.halted.is_some() {
            return;
        }
        for call in self.out.calls_to(&node.ephemeral_id) {
            self.answered(now, call, Err(CallFailure::Disconnected));
        }
        self.peers.disconnected(node);
        let verdict = self.checker.disconnected(node);
        self.on_verdict(verdict);
    }

    /// The mode, or `None` before [`Follower::start`].
    pub fn mode(&self) -> Option<Mode> {
        self.mode
    }

    /// The current term.
    pub fn current_term(&self) -> i64 {
        self.state.current_term()
    }

    /// The manager followed, while a follower.
    pub fn leader(&self) -> Option<&DiscoveryNode> {
        match self.mode {
            Some(Mode::Follower) => self.last_known_leader.as_ref(),
            _ => None,
        }
    }

    /// The last accepted state's rule fields.
    pub fn accepted(&self) -> &Accepted {
        self.state.accepted()
    }

    /// Whether a join is in flight (`isJoinPending`).
    pub fn join_pending(&self) -> bool {
        !self.pending_joins.is_empty()
    }

    /// The applier.
    pub fn applier(&self) -> &A {
        &self.applier
    }

    /// The applier, to apply a committed state on [`Effect::Apply`].
    pub fn applier_mut(&mut self) -> &mut A {
        &mut self.applier
    }

    /// The local node.
    pub fn local(&self) -> &DiscoveryNode {
        &self.local
    }

    fn become_candidate(&mut self) {
        if self.mode == Some(Mode::Candidate) {
            return;
        }
        self.mode = Some(Mode::Candidate);
        // No leader: nothing is checked, so nothing can fail.
        let _ = self.checker.update(
            None,
            &self.local,
            &self.settings.leader_check,
            self.now,
            &mut self.out,
        );
        let managers = self.accepted_managers.clone();
        let mut ctx = Ctx {
            now: self.now,
            local: &self.local,
            settings: &self.settings,
            out: &mut self.out,
        };
        self.peers.activate(managers, &mut ctx);
        self.out.push(Effect::Mode {
            mode: Mode::Candidate,
            leader: None,
        });
    }

    fn become_follower(&mut self, leader: &DiscoveryNode) {
        let same = self.mode == Some(Mode::Follower)
            && self
                .last_known_leader
                .as_ref()
                .is_some_and(|known| same_node(known, leader));
        self.mode = Some(Mode::Follower);
        self.last_known_leader = Some(leader.clone());
        self.peers.deactivate(leader.clone(), &mut self.out);
        if !same {
            self.out.push(Effect::Mode {
                mode: Mode::Follower,
                leader: Some(leader.clone()),
            });
            let verdict = self.checker.update(
                Some(leader.clone()),
                &self.local,
                &self.settings.leader_check,
                self.now,
                &mut self.out,
            );
            self.on_verdict(verdict);
        }
    }

    fn on_verdict(&mut self, verdict: leader::Verdict) {
        if let leader::Verdict::Failed(_) = verdict {
            self.become_candidate();
        }
    }

    /// `ensureTermAtLeast`: a higher term seen makes this node join it.
    ///
    /// # Errors
    ///
    /// The new term could not be made durable; the follower has halted.
    fn ensure_term_at_least(&mut self, source: &DiscoveryNode, term: i64) -> Result<(), Rejection> {
        if self.state.current_term() < term {
            self.join_leader_in_term(source, term)?;
        }
        Ok(())
    }

    /// `joinLeaderInTerm`.
    fn join_leader_in_term(
        &mut self,
        source: &DiscoveryNode,
        term: i64,
    ) -> Result<Join, Rejection> {
        let join = self.state.handle_start_join(&self.local, source, term)?;
        if let Err(failure) = self.applier.store_term(term) {
            return Err(self.halt(failure));
        }
        self.last_join = Some(join.clone());
        if self.mode != Some(Mode::Candidate) {
            self.become_candidate();
        }
        Ok(join)
    }

    /// A durable write failed: answer nothing more and follow no manager,
    /// so the host applies its state with the no-cluster-manager block.
    /// Returns the failure to refuse the request that asked for the write.
    fn halt(&mut self, failure: Rejection) -> Rejection {
        if self.halted.is_none() {
            // ALLOC: one message, once.
            self.halted = Some(failure.message.clone());
            if self.mode == Some(Mode::Follower) {
                self.out.push(Effect::Mode {
                    mode: Mode::Candidate,
                    leader: None,
                });
            }
            self.mode = Some(Mode::Candidate);
            self.out.push(Effect::Halted {
                reason: failure.message.clone(),
            });
        }
        failure
    }

    /// `joinWithDestination`.
    fn join_for(&self, leader: &DiscoveryNode, term: i64) -> Option<Join> {
        self.last_join
            .as_ref()
            .filter(|join| join.targets(leader) && join.term == term)
            .cloned()
    }
}

/// `DiscoveryNode.equals`: by ephemeral id.
pub(crate) fn same_node(a: &DiscoveryNode, b: &DiscoveryNode) -> bool {
    a.ephemeral_id == b.ephemeral_id
}

/// `isClusterManagerNode`: the `cluster_manager` role or its old name.
pub fn is_cluster_manager_eligible(node: &DiscoveryNode) -> bool {
    node.roles
        .iter()
        .any(|role| role.name == "cluster_manager" || role.name == "master")
}
