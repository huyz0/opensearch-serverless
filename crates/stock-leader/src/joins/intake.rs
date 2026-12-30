//! Join requests as they arrive (`Coordinator.handleJoinRequest`,
//! `processJoinRequest` and `JoinHelper`'s join accumulators).
//!
//! On the elected manager a request meets the fail-fast checks, then the
//! joining node is asked to validate the manager's state; once it has, the
//! request's vote goes to the host's coordination and the node becomes a
//! join task. A candidate keeps the latest request of each node until it
//! wins, when they all become one batch, or follows another, when they
//! are all refused. A follower refuses every request.
//!
//! Sans-IO: the host sends the validation, counts the vote in the
//! coordination state that owns the term, submits the tasks and answers
//! each request by its call. Counting a vote can change the host's role
//! (a higher term makes a leader or a follower stand again), so the
//! request goes to the accumulator of the role the host has after it, as
//! the Java's does. A request whose vote wins the election ends with
//! [`JoinStep::Won`], after it is held, so it is one of the electing
//! batch's tasks.
//!
//! Two departures from the Java: a candidate holds at most a bound of
//! requests, refusing one past it before its vote is counted; a failed
//! validation's refusal carries its cause in the message, the Java's
//! exception carrying it as a cause.

use oss_stock_cluster_state::ClusterState;
use oss_stock_coordination::wire::{Join, JoinRequest, node_text};
use oss_transport::node::DiscoveryNode;

use super::{JoinRefusal, JoinTask, validate};

/// The exception the Java's join accumulators refuse with.
const REJECTED: &str = "CoordinationStateRejectedException";

/// The reason a task carries for a node joining a manager already elected.
pub const JOIN_EXISTING_LEADER: &str = "join existing leader";

/// The reason a task carries for a node whose join elected this manager.
pub const ELECT_LEADER: &str = "elect leader";

/// What the host does next for a request.
#[derive(Debug, PartialEq)]
pub enum JoinStep<C> {
    /// Ask the joining node to validate the manager's state (a
    /// `join/validate_compressed` with [`crate::ValidationBody`]), then
    /// call [`JoinIntake::validated`].
    Validate {
        /// The request's call.
        call: C,
        /// The request, handed back to [`JoinIntake::validated`].
        request: Box<JoinRequest>,
    },
    /// Submit the join task at `URGENT` (source `node-join`) and answer
    /// the call with its outcome.
    Submit {
        /// The request's call.
        call: C,
        /// The task.
        task: Box<JoinTask>,
    },
    /// Answer the call with the refusal.
    Refuse {
        /// The request's call.
        call: C,
        /// The refusal.
        refusal: JoinRefusal,
    },
    /// Held until this node wins or follows.
    Held,
    /// The request's vote won this node its election: the host becomes
    /// leader and submits [`JoinIntake::became_leader`]'s tasks as one
    /// `URGENT` batch with its own become-manager and finish-election
    /// tasks, source `elected-as-cluster-manager ([n] nodes joined)`.
    Won,
}

/// The host's role, which picks the accumulator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Standing for election: requests are held.
    Candidate,
    /// The elected manager: requests become join tasks.
    Leader,
    /// Following another manager: requests are refused.
    Follower,
}

/// The host's coordination, which owns the term and the role.
pub trait Votes {
    /// A request named `term` (`updateMaxTermSeen`): a leader seeing a
    /// higher term with no publication in flight stands again.
    fn term_seen(&mut self, term: i64);

    /// Counts a vote (`Coordinator.handleJoin`): first the term is raised
    /// to the vote's (`ensureTermAtLeast`, whose own vote is counted too),
    /// then `CoordinationState.handleJoin`, whose refusal is ignored once
    /// the election is won (`handleJoinIgnoringExceptions`).
    ///
    /// # Errors
    ///
    /// The refusal the joining node gets.
    fn vote(&mut self, join: &Join) -> Result<(), JoinRefusal>;

    /// The host's role now.
    fn role(&self) -> Role;

    /// Whether this node has won the election of its term
    /// (`CoordinationState.electionWon`).
    fn election_won(&self) -> bool;
}

/// The join requests of one node, by its role.
pub struct JoinIntake<C> {
    role: Role,
    limit: usize,
    // ALLOC: one entry per node that asked to join, at most `limit`.
    held: Vec<(DiscoveryNode, C)>,
}

impl<C> JoinIntake<C> {
    /// A candidate holding nothing, that holds at most `limit` requests.
    pub fn new(limit: usize) -> Self {
        Self {
            role: Role::Candidate,
            limit,
            held: Vec::new(),
        }
    }

    /// How many requests a candidate holds.
    pub fn held(&self) -> usize {
        self.held.len()
    }

    /// A join request, with `manager_state` the state the manager service
    /// runs on, and `local_id` this node's id. Elected in that state, the
    /// request meets the built-in join validators and goes to the joining
    /// node to validate; otherwise it is processed at once. The major
    /// version barrier and the decommission check the Java repeats once
    /// the state is recovered refuse nothing the validators accept: the
    /// validators check decommissioning, and with one accepted version
    /// no joining node is a major below the cluster.
    pub fn receive(
        &mut self,
        request: JoinRequest,
        call: C,
        manager_state: &ClusterState,
        local_id: &str,
        votes: &mut dyn Votes,
    ) -> Vec<JoinStep<C>> {
        if manager_state.nodes.cluster_manager.as_deref() != Some(local_id) {
            return self.process(request, call, votes);
        }
        match validate::validate_join(&request.source, manager_state) {
            Ok(()) => vec![JoinStep::Validate {
                call,
                request: Box::new(request),
            }],
            Err(refusal) => vec![JoinStep::Refuse { call, refusal }],
        }
    }

    /// The joining node's answer to the validation: `Err` holds what
    /// failed. Validated, the request is processed in this node's role now.
    pub fn validated(
        &mut self,
        request: Box<JoinRequest>,
        call: C,
        answer: Result<(), String>,
        votes: &mut dyn Votes,
    ) -> Vec<JoinStep<C>> {
        match answer {
            Ok(()) => self.process(*request, call, votes),
            Err(cause) => vec![JoinStep::Refuse {
                call,
                refusal: JoinRefusal::state(format!(
                    "failure when sending a validation request to node: {cause}"
                )),
            }],
        }
    }

    /// `processJoinRequest`: the term seen, the vote, then the request
    /// to the accumulator of the host's role after them. A vote refused
    /// refuses the request.
    fn process(
        &mut self,
        request: JoinRequest,
        call: C,
        votes: &mut dyn Votes,
    ) -> Vec<JoinStep<C>> {
        let node = request.source.clone();
        if self.role == Role::Candidate && self.held.len() >= self.limit && !self.holds(&node) {
            let message = format!(
                "a candidate holds at most [{}] join requests, refusing the one from {}",
                self.limit,
                node_text(&node)
            );
            return vec![JoinStep::Refuse {
                call,
                refusal: rejected(message),
            }];
        }
        let won_before = votes.election_won();
        votes.term_seen(request.term());
        if let Some(join) = &request.join
            && let Err(refusal) = votes.vote(join)
        {
            self.follow_role(votes.role());
            return vec![JoinStep::Refuse { call, refusal }];
        }
        self.follow_role(votes.role());
        let mut steps = match self.role {
            Role::Leader => vec![JoinStep::Submit {
                call,
                task: Box::new(JoinTask {
                    node,
                    reason: JOIN_EXISTING_LEADER.to_owned(),
                }),
            }],
            Role::Follower => vec![JoinStep::Refuse {
                call,
                refusal: rejected("join target is a follower".to_owned()),
            }],
            Role::Candidate => self.hold(node, call),
        };
        if !won_before && votes.election_won() && self.role == Role::Candidate {
            steps.push(JoinStep::Won);
        }
        steps
    }

    /// Counting a vote can only make the host stand again: a new
    /// candidate's accumulator starts empty, the old one closing with
    /// nothing held.
    fn follow_role(&mut self, role: Role) {
        if role == Role::Candidate && self.role != Role::Candidate {
            self.became_candidate();
        }
    }

    /// Whether a request of `node` is held.
    fn holds(&self, node: &DiscoveryNode) -> bool {
        self.held
            .iter()
            .any(|(n, _)| n.ephemeral_id == node.ephemeral_id)
    }

    /// Keeps the latest request of a node; an earlier one is refused.
    fn hold(&mut self, node: DiscoveryNode, call: C) -> Vec<JoinStep<C>> {
        let earlier = self
            .held
            .iter()
            .position(|(n, _)| n.ephemeral_id == node.ephemeral_id);
        let message = format!("received a newer join from {}", node_text(&node));
        let mut steps = Vec::new();
        if let Some(i) = earlier {
            let (_, call) = self.held.remove(i);
            steps.push(JoinStep::Refuse {
                call,
                refusal: rejected(message),
            });
        }
        self.held.push((node, call));
        if steps.is_empty() {
            steps.push(JoinStep::Held);
        }
        steps
    }

    /// This node won its election: every held request becomes a task of
    /// the batch that elects it, in the order of each node's latest
    /// request. Later requests go to the manager.
    pub fn became_leader(&mut self) -> Vec<(C, JoinTask)> {
        debug_assert!(self.role != Role::Follower, "a follower cannot lead");
        let was = std::mem::replace(&mut self.role, Role::Leader);
        if was != Role::Candidate {
            return Vec::new();
        }
        std::mem::take(&mut self.held)
            .into_iter()
            .map(|(node, call)| {
                let task = JoinTask {
                    node,
                    reason: ELECT_LEADER.to_owned(),
                };
                (call, task)
            })
            .collect()
    }

    /// This node follows another manager: every held request is refused.
    pub fn became_follower(&mut self) -> Vec<JoinStep<C>> {
        debug_assert!(
            self.role != Role::Leader,
            "a leader stands before it follows"
        );
        let was = std::mem::replace(&mut self.role, Role::Follower);
        if was != Role::Candidate {
            return Vec::new();
        }
        std::mem::take(&mut self.held)
            .into_iter()
            .map(|(_, call)| JoinStep::Refuse {
                call,
                refusal: rejected("became follower".to_owned()),
            })
            .collect()
    }

    /// This node stands again: requests are held from now on.
    pub fn became_candidate(&mut self) {
        self.role = Role::Candidate;
    }
}

fn rejected(message: String) -> JoinRefusal {
    JoinRefusal {
        exception: REJECTED,
        message,
    }
}
