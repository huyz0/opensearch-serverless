//! Requests the leader answers: joins (`JoinHelper`'s leader accumulator
//! and `Coordinator.handleJoin`), pre-votes and leader checks.

use oss_stock_coordination::wire::{Join, JoinRequest, Rejection, node_text};
use oss_stock_manager::state::{term_of, version_or_metadata_version};
use oss_stock_manager::{
    CoordinationState, ElectionStrategy, PersistedState, PreVoteAnswerer, PreVoteRequest,
    PreVoteResponse,
};
use oss_transport::node::DiscoveryNode;

use super::{Effect, Leader, LeaderTask, Life, TaskKey};
use crate::joins::{JoinStep, Role, Votes};
use crate::service::TaskFailure;
use crate::tasks::Priority;

/// The source of a join task.
const NODE_JOIN: &str = "node-join";

impl<P: PersistedState, S: ElectionStrategy, C> Leader<P, S, C> {
    /// A join request. While it leads, the request is checked and goes to
    /// the joining node to validate ([`Effect::Validate`]). A request of a
    /// later term steps the leader down; it comes back, with any request
    /// once it no longer leads, for the host to give the follower.
    ///
    /// # Errors
    ///
    /// The request and its call, when this node no longer leads.
    pub fn join_request(
        &mut self,
        request: JoinRequest,
        call: C,
        now_ms: u64,
    ) -> Result<(), (Box<JoinRequest>, C)> {
        let request = Box::new(request);
        if !self.takes(&request) {
            return Err((request, call));
        }
        let mut votes = LeaderVotes {
            coordination: &mut self.coordination,
        };
        let steps = self
            .intake
            .receive(*request, call, &self.applied, &self.local.id, &mut votes);
        self.join_steps(steps, now_ms);
        self.drive(now_ms);
        Ok(())
    }

    /// The joining node's answer to the validation: validated, its vote
    /// is counted and it becomes a join task, answered once a state with
    /// it is applied.
    ///
    /// # Errors
    ///
    /// The request and its call, when this node no longer leads or the
    /// request is of a later term (which steps it down).
    pub fn join_validated(
        &mut self,
        request: Box<JoinRequest>,
        call: C,
        answer: Result<(), String>,
        now_ms: u64,
    ) -> Result<(), (Box<JoinRequest>, C)> {
        if !self.takes(&request) {
            return Err((request, call));
        }
        let mut votes = LeaderVotes {
            coordination: &mut self.coordination,
        };
        let steps = self.intake.validated(request, call, answer, &mut votes);
        self.join_steps(steps, now_ms);
        self.drive(now_ms);
        Ok(())
    }

    /// `handlePreVoteRequest`: the asker's term is noted (a later one
    /// makes the leader stand again), then the answer: a leader refuses
    /// every asker but itself.
    ///
    /// # Errors
    ///
    /// The Java's refusal while this node leads.
    pub fn pre_vote_request(
        &mut self,
        request: &PreVoteRequest,
    ) -> Result<PreVoteResponse, Rejection> {
        if self.life == Life::Leading {
            self.max_term_seen = self.max_term_seen.max(request.current_term);
            self.check_term_bump();
        }
        let accepted = self.coordination.last_accepted();
        let response = PreVoteResponse {
            current_term: self.coordination.current_term(),
            last_accepted_term: term_of(accepted),
            last_accepted_version: version_or_metadata_version(accepted),
        };
        let leader = (self.life == Life::Leading).then(|| self.local.clone());
        PreVoteAnswerer::new(response, leader).answer(request)
    }

    /// `LeaderChecker.handleLeaderCheck`: answered while it leads and the
    /// sender is a node of the state being published, or else applied.
    ///
    /// # Errors
    ///
    /// The Java's refusals: no longer the manager, or the sender removed.
    pub fn leader_check(&self, sender: &DiscoveryNode) -> Result<(), Rejection> {
        if self.life != Life::Leading {
            return Err(Rejection::coordination(format!(
                "rejecting leader check from [{}] sent to a node that is no longer the cluster-manager",
                node_text(sender)
            )));
        }
        let nodes = &self
            .round
            .as_ref()
            .map_or(&self.applied, |round| &round.state)
            .nodes;
        let known = nodes
            .nodes
            .get(&sender.id)
            .is_some_and(|node| node.ephemeral_id == sender.ephemeral_id);
        if !known {
            return Err(Rejection::coordination(format!(
                "rejecting leader check since [{}] has been removed from the cluster",
                node_text(sender)
            )));
        }
        Ok(())
    }

    /// Whether it takes `request`: it leads, and the request is not of a
    /// later term, which steps it down.
    fn takes(&mut self, request: &JoinRequest) -> bool {
        if self.life != Life::Leading {
            return false;
        }
        if request.term() > self.coordination.current_term() {
            self.become_candidate("join request of a later term");
            return false;
        }
        true
    }

    fn join_steps(&mut self, steps: Vec<JoinStep<C>>, now_ms: u64) {
        for step in steps {
            match step {
                JoinStep::Validate { call, request } => {
                    self.effects.push_back(Effect::Validate { call, request });
                }
                JoinStep::Submit { call, task } if !self.service.has_room(1) => {
                    let message = format!(
                        "the cluster-manager task queue holds at most [{}] tasks, refusing the join of {}",
                        self.limits.queued_tasks,
                        node_text(&task.node)
                    );
                    self.effects.push_back(Effect::JoinAnswer {
                        call,
                        result: Err(TaskFailure::Refused(message)),
                    });
                }
                JoinStep::Submit { call, task } => {
                    // Room was checked: a single task is never refused.
                    let _ = self.service.submit(
                        TaskKey::Join,
                        Priority::Urgent,
                        NODE_JOIN,
                        vec![LeaderTask::Join { call, task }],
                        now_ms,
                        None,
                    );
                }
                JoinStep::Refuse { call, refusal } => {
                    self.effects.push_back(Effect::JoinAnswer {
                        call,
                        result: Err(refusal.into()),
                    });
                }
                // A leader holds no request and has won already.
                JoinStep::Held | JoinStep::Won => {}
            }
        }
    }
}

/// The leader's coordination as the join intake counts votes in it.
///
/// Every join request becomes a task whose publication ends with the
/// reconfiguration check, so a new vote schedules nothing here
/// (`handleJoin`'s check is for votes that come with no task).
struct LeaderVotes<'a, P, S> {
    coordination: &'a mut CoordinationState<P, S>,
}

impl<P: PersistedState, S: ElectionStrategy> Votes for LeaderVotes<'_, P, S> {
    /// A request of a later term never reaches here, so no term it names
    /// is above the current one.
    fn term_seen(&mut self, _term: i64) {}

    /// The election is won, so a refused vote is ignored
    /// (`handleJoinIgnoringExceptions`).
    fn vote(&mut self, join: &Join) -> Result<(), crate::joins::JoinRefusal> {
        let _ = self.coordination.handle_join(join);
        Ok(())
    }

    fn role(&self) -> Role {
        Role::Leader
    }

    /// A leader has won its election; the intake asks only to tell a
    /// candidate's win.
    fn election_won(&self) -> bool {
        true
    }
}
