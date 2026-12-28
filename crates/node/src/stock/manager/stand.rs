//! An eligible member standing for election: the caretaker
//! (`oss_stock_manager::caretaker`) holds the durable term while it
//! stands, leads its one publication and hands the role to a Java node;
//! the follower holds it the rest of the time.
//!
//! One holder at a time. When the election timer fires on a candidate,
//! the voter's persisted state moves out of the applier into the
//! caretaker's coordination state and the follower is suspended: it only
//! discovers. The caretaker answers pre-votes, joins and, while it leads,
//! leader checks. It gives the state back once it abdicated or follows a
//! manager, when its timer round started nothing, and before any
//! start-join, publication, commit or follower check from another node,
//! which the follower then answers from the state on disk. A failed write
//! halts the follower, as its own would.
//!
//! The election timer is the Java's (`ElectionSchedulerFactory`), at the
//! Java's default `cluster.election.*` times, as the follower's checks
//! keep the Java's defaults; `cluster.publish.timeout` is its 30 s.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use oss_stock_cluster_state::{ClusterState, CustomRegistry};
use oss_stock_coordination::actions::{
    COMMIT_STATE, FOLLOWER_CHECK, JOIN, LEADER_CHECK, PUBLISH_STATE, REQUEST_PRE_VOTE, START_JOIN,
};
use oss_stock_coordination::wire::{
    ApplyCommitRequest, FollowerCheckRequest, JoinRequest, MAX_MESSAGE_BYTES, PreVoteRequest,
    PreVoteResponse, PublishWithJoinResponse, Rejection, RejectionKind, StartJoinRequest, decode,
    encode,
};
use oss_stock_coordination::{CallFailure, CallId, Follower, Millis, Mode, RequestId};
use oss_stock_manager::caretaker::{Caretaker, Mode as Standing};
use oss_stock_manager::election::{ElectionScheduler, ElectionTimes};
use oss_stock_manager::{
    CoordinationError, CoordinationState, DefaultElectionStrategy, DiskPersistedState,
    PersistedState,
};
use oss_transport::node::DiscoveryNode;

use super::files::DirFiles;
use super::{Voter, accepted_of};
use crate::profile::stock::applier::StateApplier;

type Keeper = Caretaker<DiskPersistedState<DirFiles>, DefaultElectionStrategy>;

/// The call ids the standing machine sends under: the follower's never
/// reach this bit.
pub(crate) const CALLS: u64 = 1 << 63;

/// `cluster.publish.timeout`'s default.
const PUBLISH_TIMEOUT: Millis = 30_000;

/// What the standing machine asks of the driver.
#[derive(Debug)]
pub(crate) enum Out {
    /// Send a request; its answer comes back to [`Stand::answered`].
    Send {
        call: CallId,
        to: Box<DiscoveryNode>,
        action: &'static str,
        body: Arc<[u8]>,
    },
    /// Answer a request the driver routed here.
    Reply {
        request: RequestId,
        result: Result<Vec<u8>, Rejection>,
    },
    /// The state this node committed as the manager: apply it.
    Apply(Arc<ClusterState>),
}

enum Purpose {
    PreVote(DiscoveryNode),
    Publish(DiscoveryNode),
}

/// The standing machine of an eligible member.
pub(crate) struct Stand {
    local: DiscoveryNode,
    times: ElectionTimes,
    scheduler: ElectionScheduler,
    next_election: Option<Millis>,
    publish_deadline: Option<Millis>,
    keeper: Option<Keeper>,
    calls: HashMap<u64, Purpose>,
    next_call: u64,
    out: VecDeque<Out>,
    customs: CustomRegistry,
    random: Box<dyn FnMut() -> u64 + Send>,
    /// The term it last led in, until this node applied a later term's
    /// state that names another manager.
    led: Option<i64>,
}

impl Stand {
    /// The standing machine of `local`, drawing election delays and new
    /// state UUIDs from `random`.
    pub(crate) fn new(local: DiscoveryNode, random: Box<dyn FnMut() -> u64 + Send>) -> Self {
        let times = ElectionTimes::default();
        Self {
            local,
            times,
            scheduler: ElectionScheduler::new(times),
            next_election: None,
            publish_deadline: None,
            keeper: None,
            calls: HashMap::new(),
            next_call: 0,
            out: VecDeque::new(),
            customs: oss_stock_cluster_state::customs::registry(),
            random,
            led: None,
        }
    }

    /// Whether the caretaker holds the term.
    pub(crate) fn holds(&self) -> bool {
        self.keeper.is_some()
    }

    /// Whether a request of an action no handler serves gets the answer
    /// a Java sender retries after the next state (`handing_on`): from
    /// winning until this node applied a state of a later term that names
    /// another manager. A Java node applies that state at about the same
    /// time, so one that still holds the state this node published
    /// retries rather than fails. A halted follower answers nothing.
    pub(crate) fn handing_on(&mut self, follower: &Follower<StateApplier>) -> bool {
        if follower.halted().is_some() {
            self.led = None;
        } else if matches!(
            self.keeper.as_ref().map(Keeper::mode),
            Some(Standing::Leader)
        ) {
            self.led = Some(self.term());
        } else if let Some(led) = self.led {
            let moved_on = follower.applier().committed_shared().is_some_and(|state| {
                state.metadata.coordination.term > led
                    && state
                        .nodes
                        .cluster_manager
                        .as_ref()
                        .is_some_and(|manager| *manager != self.local.id)
            });
            if moved_on {
                self.led = None;
            }
        }
        self.led.is_some()
    }

    /// When [`Stand::tick`] next has work.
    pub(crate) fn next_wake(&self) -> Option<Millis> {
        [self.next_election, self.publish_deadline]
            .into_iter()
            .flatten()
            .min()
    }

    /// The next thing to do, oldest first.
    pub(crate) fn poll(&mut self) -> Option<Out> {
        self.out.pop_front()
    }

    /// The time moved to `now`: arm, run or disarm the election timer and
    /// fail a publication past its timeout.
    pub(crate) fn tick(&mut self, follower: &mut Follower<StateApplier>, now: Millis) {
        if follower.halted().is_some() {
            self.keeper = None;
            self.next_election = None;
            return;
        }
        if self.publish_deadline.is_some_and(|at| at <= now) {
            self.publish_deadline = None;
            if let Some(keeper) = self.keeper.as_mut() {
                keeper.publication_failed();
            }
            self.drain(follower, now);
        }
        if matches!(
            self.keeper.as_ref().map(Keeper::mode),
            Some(Standing::Leader)
        ) {
            // A leader stands no more: the timer stops, as the Java's does.
            self.next_election = None;
            return;
        }
        let candidate = follower.mode() == Some(Mode::Candidate);
        if !candidate && !self.holds() {
            self.next_election = None;
            self.scheduler = ElectionScheduler::new(self.times);
            return;
        }
        let Some(due) = self.next_election else {
            let delay = self.scheduler.next_delay((self.random)(), Duration::ZERO);
            self.next_election = Some(now.saturating_add(millis(delay)));
            return;
        };
        if due > now {
            return;
        }
        let grace = self.scheduler.after_attempt();
        let delay = self.scheduler.next_delay((self.random)(), grace);
        self.next_election = Some(now.saturating_add(millis(delay)));
        if self.holds() {
            // The last round did not win: the follower gets the term back
            // until the next firing, so that it can find and join a
            // manager elected without this node, which it cannot while it
            // only discovers.
            self.hand_back(follower);
            return;
        }
        self.election(follower, now);
    }

    fn election(&mut self, follower: &mut Follower<StateApplier>, now: Millis) {
        if !self.take(follower) {
            return;
        }
        let Some(keeper) = self.keeper.as_mut() else {
            return;
        };
        keeper.discovered(follower.found_peers());
        let result = keeper.election_due();
        let quiet = self.out.len();
        if self.checked(follower, result) {
            self.drain(follower, now);
            let stood = self.out.len() > quiet || !self.calls.is_empty();
            if stood {
                oss_obs::info!("stock cluster-manager standing", term = self.term());
            } else if matches!(
                self.keeper.as_ref().map(Keeper::mode),
                Some(Standing::Candidate)
            ) {
                // Not in the voting configuration, or no peer found.
                self.hand_back(follower);
            }
        }
    }

    /// Takes the term from the follower's applier.
    fn take(&mut self, follower: &mut Follower<StateApplier>) -> bool {
        if follower.mode() != Some(Mode::Candidate) {
            return false;
        }
        let Some(voter) = follower.applier_mut().take_voter() else {
            return false;
        };
        follower.suspend();
        let coordination = CoordinationState::new(
            self.local.clone(),
            voter.into_state(),
            DefaultElectionStrategy,
        );
        self.keeper = Some(Caretaker::new(
            coordination,
            self.local.clone(),
            Box::new(new_uuid_source()),
        ));
        true
    }

    fn term(&self) -> i64 {
        self.keeper
            .as_ref()
            .map_or(0, |keeper| keeper.coordination().current_term())
    }

    /// Gives the term back to the follower, as the disk holds it.
    fn hand_back(&mut self, follower: &mut Follower<StateApplier>) {
        let Some(keeper) = self.keeper.take() else {
            return;
        };
        let last_join = keeper.last_join().cloned();
        let persisted = keeper.into_coordination().into_persisted();
        let term = persisted.current_term();
        let accepted = accepted_of(persisted.last_accepted());
        follower
            .applier_mut()
            .give_voter(Voter::from_state(persisted));
        follower.resume(term, accepted, last_join);
        self.calls.clear();
        self.publish_deadline = None;
        oss_obs::debug!("stock cluster-manager term handed back", term = term);
    }

    /// A request the driver heard. Returns `false` when the follower
    /// answers it: anything while the follower holds the term, and the
    /// requests that move the term, after the caretaker gave it back.
    pub(crate) fn request(
        &mut self,
        follower: &mut Follower<StateApplier>,
        now: Millis,
        (request, action): (RequestId, &str),
        body: &[u8],
    ) -> bool {
        let Some(keeper) = self.keeper.as_mut() else {
            return false;
        };
        let answer = match action {
            REQUEST_PRE_VOTE => match decode(body, "a pre-vote request", PreVoteRequest::read) {
                Ok(asked) => keeper.pre_vote_request(&asked).and_then(|response| {
                    // ALLOC: a pre-vote answer, three longs.
                    encode(MAX_MESSAGE_BYTES, |o| response.write(o)).map_err(|e| unreadable(&e))
                }),
                Err(e) => Err(unreadable(&e)),
            },
            JOIN if *keeper.mode() == Standing::Leader => Err(Rejection::coordination(
                // ALLOC: one message per refused join.
                "this node publishes only the state it was elected with and takes no later joiner"
                    .to_owned(),
            )),
            JOIN => match decode(body, "a join request", JoinRequest::read) {
                Ok(JoinRequest {
                    join: Some(join), ..
                }) => {
                    let result = keeper.join(&join);
                    match result {
                        Ok(()) => Ok(Vec::new()),
                        Err(CoordinationError::Rejected(rejection)) => Err(rejection),
                        Err(persist) => {
                            self.out.push_back(Out::Reply {
                                request,
                                result: Err(Rejection {
                                    kind: RejectionKind::IllegalState,
                                    // ALLOC: one message, once.
                                    message: persist.to_string(),
                                }),
                            });
                            self.failed(follower, &persist);
                            return true;
                        }
                    }
                }
                Ok(_) => Err(Rejection::coordination(
                    "this node stands for election and takes no joiner without a vote".to_owned(),
                )),
                Err(e) => Err(unreadable(&e)),
            },
            LEADER_CHECK if *keeper.mode() == Standing::Leader => Ok(Vec::new()),
            START_JOIN | PUBLISH_STATE | COMMIT_STATE | FOLLOWER_CHECK => {
                match stale(action, body, keeper.coordination().current_term()) {
                    // Older than the term held: refused as the Java's
                    // rules would, and the stand goes on.
                    Some(refused) => Err(refused),
                    None => {
                        self.hand_back(follower);
                        return false;
                    }
                }
            }
            _ => return false,
        };
        self.out.push_back(Out::Reply {
            request,
            result: answer,
        });
        self.drain(follower, now);
        true
    }

    /// A call's answer, for a call this machine sent.
    pub(crate) fn answered(
        &mut self,
        follower: &mut Follower<StateApplier>,
        now: Millis,
        call: CallId,
        result: Result<&[u8], CallFailure>,
    ) {
        let Some(purpose) = self.calls.remove(&call.0) else {
            return;
        };
        let (Some(keeper), Ok(body)) = (self.keeper.as_mut(), result) else {
            return;
        };
        let result = match purpose {
            Purpose::PreVote(from) => {
                match decode(body, "a pre-vote answer", PreVoteResponse::read) {
                    Ok(answer) => keeper.pre_vote_answer(&from, answer),
                    Err(_) => Ok(()),
                }
            }
            Purpose::Publish(from) => {
                match decode(body, "a publish answer", PublishWithJoinResponse::read) {
                    Ok(answer) => keeper.publish_response(&from, answer),
                    Err(_) => Ok(()),
                }
            }
        };
        if self.checked(follower, result) {
            self.drain(follower, now);
        }
    }

    /// `false` after a failed write, which halted the follower.
    fn checked(
        &mut self,
        follower: &mut Follower<StateApplier>,
        result: Result<(), CoordinationError>,
    ) -> bool {
        match result {
            Ok(()) | Err(CoordinationError::Rejected(_)) => true,
            Err(persist) => {
                self.failed(follower, &persist);
                false
            }
        }
    }

    fn failed(&mut self, follower: &mut Follower<StateApplier>, error: &CoordinationError) {
        self.keeper = None;
        self.calls.clear();
        self.publish_deadline = None;
        self.next_election = None;
        // ALLOC: one message, once.
        follower.halt_with(error.to_string());
    }
}

fn millis(delay: Duration) -> Millis {
    u64::try_from(delay.as_millis()).unwrap_or(u64::MAX)
}

/// Whether a call's id is one this machine sent: the follower's never
/// carry [`CALLS`].
pub(crate) fn owns(call: CallId) -> bool {
    call.0 & CALLS != 0
}

/// The refusal of a term-moving request older than `current`, in the
/// Java's words, or `None` for one the follower answers. A publication is
/// always the follower's: its term is inside the compressed state.
fn stale(action: &str, body: &[u8], current: i64) -> Option<Rejection> {
    let message = match action {
        START_JOIN => {
            let term = decode(body, "a start-join", StartJoinRequest::read)
                .ok()?
                .term;
            (term <= current)
                .then(|| format!("incoming term {term} not greater than current term {current}"))
        }
        COMMIT_STATE => {
            let term = decode(body, "a commit", ApplyCommitRequest::read)
                .ok()?
                .term;
            (term < current)
                .then(|| format!("incoming term {term} does not match current term {current}"))
        }
        FOLLOWER_CHECK => {
            let term = decode(body, "a follower check", FollowerCheckRequest::read)
                .ok()?
                .term;
            (term < current).then(|| {
                format!(
                    "onFollowerCheckRequest: current term is {current} but follower check request has term {term}"
                )
            })
        }
        _ => None,
    }?;
    Some(Rejection {
        kind: RejectionKind::CoordinationState,
        // ALLOC: one message per refused request.
        message,
    })
}

fn unreadable(error: &oss_transport::WireError) -> Rejection {
    Rejection {
        kind: RejectionKind::IllegalState,
        // ALLOC: one message per unreadable request.
        message: format!("failed to read the request: {error}"),
    }
}

#[path = "stand_effects.rs"]
mod effects;

use effects::new_uuid_source;
pub(crate) use effects::random_long;

#[cfg(test)]
#[path = "stand_tests.rs"]
mod tests;
