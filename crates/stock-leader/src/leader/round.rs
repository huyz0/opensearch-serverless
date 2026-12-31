//! The leader's publications: a batch's state published, this node's own
//! acceptance and commit handled in place, the state applied, then the
//! role handed on or the configuration moved
//! (`Coordinator.publish` and `CoordinatorPublication`).

use std::collections::VecDeque;
use std::sync::Arc;

use oss_stock_cluster_state::ClusterState;
use oss_stock_coordination::is_cluster_manager_eligible;
use oss_stock_coordination::wire::{Join, PublishWithJoinResponse, StartJoinRequest, node_text};
use oss_stock_manager::abdication::abdication_candidates;
use oss_stock_manager::{CoordinationError, CoordinationState, ElectionStrategy, PersistedState};
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::TaskId;

use super::{Effect, Leader, LeaderTask, Life, TaskKey};
use crate::publication::{self, Finished, Publication, SendFailure};
use crate::reconfigure::improve_configuration;
use crate::tasks::Priority;

/// A publication and the states it carries.
pub(super) struct Round {
    pub(super) publication: Publication,
    pub(super) state: Arc<ClusterState>,
    pub(super) previous: Arc<ClusterState>,
    pub(super) deadline_ms: u64,
    /// Finished committed: waiting for the host's apply.
    finished: bool,
}

impl Round {
    pub(super) fn version(&self) -> i64 {
        self.state.version
    }

    pub(super) fn is_finished(&self) -> bool {
        self.finished
    }
}

impl<P: PersistedState, S: ElectionStrategy, C> Leader<P, S, C> {
    /// A node accepted the state at `version`, with its vote if it has one
    /// for this manager.
    pub fn publish_response(
        &mut self,
        from: &DiscoveryNode,
        version: i64,
        response: PublishWithJoinResponse,
        now_ms: u64,
    ) {
        self.on_round(version, now_ms, |publication, coordination| {
            publication.publish_response(from, response, coordination, now_ms)
        });
        self.drive(now_ms);
    }

    /// Sending the state at `version` to a node failed.
    pub fn publish_failed(
        &mut self,
        from: &DiscoveryNode,
        version: i64,
        failure: SendFailure,
        now_ms: u64,
    ) {
        self.on_round(version, now_ms, |publication, coordination| {
            publication.publish_failed(from, failure, coordination)
        });
        self.drive(now_ms);
    }

    /// A node's answer to the commit of `version`: applied, or why not.
    pub fn commit_response(
        &mut self,
        from: &DiscoveryNode,
        version: i64,
        result: Result<(), String>,
        now_ms: u64,
    ) {
        self.on_round(version, now_ms, |publication, _| {
            publication.commit_response(from, result)
        });
        self.drive(now_ms);
    }

    /// The host applied the state at `version`. The batch it carried
    /// succeeds, the highest term seen reaches the current term, and the
    /// role goes to a Java node that completed the publication and could
    /// win the next election; with none, the configuration moves if it
    /// should.
    pub fn applied(&mut self, version: i64, now_ms: u64) {
        if self.life != Life::Leading {
            return;
        }
        let Some(round) = self.round.take_if(|r| r.version() == version && r.finished) else {
            return;
        };
        let previous = std::mem::replace(&mut self.applied, Arc::clone(&round.state));
        self.budget.release(previous.version);
        let completed = round.publication.completed_nodes();
        self.trailing = (!round.publication.incomplete().is_empty()).then_some(round);
        if let Some(published) = self.service.published(version, Ok(())) {
            self.answer(published.outcomes);
        }
        self.max_term_seen = self.max_term_seen.max(self.coordination.current_term());
        self.check_term_bump();
        if self.life == Life::Leading {
            match self.abdication_target(&completed) {
                Some(target) => self.abdicate(&target),
                None => self.schedule_reconfiguration(now_ms),
            }
        }
        self.drive(now_ms);
    }

    /// Applying the state at `version` failed: its batch fails and the
    /// leader stands again.
    pub fn apply_failed(&mut self, version: i64, error: &str, now_ms: u64) {
        if self.life != Life::Leading {
            return;
        }
        let Some(round) = self.round.take_if(|r| r.version() == version && r.finished) else {
            return;
        };
        self.budget.release(round.version());
        if let Some(published) = self.service.published(version, Err(error.to_owned())) {
            self.answer(published.outcomes);
        }
        self.become_candidate("clusterApplier#onNewClusterState");
        self.drive(now_ms);
    }

    /// `publish`: room reserved, the value handed to the coordination
    /// state, the round started with no faulty node.
    pub(super) fn start_round(&mut self, state: ClusterState, now_ms: u64) {
        let version = state.version;
        if let Err(error) = self.budget.reserve(&state) {
            self.fail_batch(
                version,
                format!("no room to publish cluster state version [{version}]: {error}"),
            );
            return;
        }
        if let Err(error) = self.coordination.handle_client_value(&state) {
            self.budget.release(version);
            self.fail_batch(version, format!("publishing failed: {error}"));
            return;
        }
        let state = Arc::new(state);
        let publication = match Publication::new(&state, &self.applied, &self.local, now_ms) {
            Ok(publication) => publication,
            Err(error) => {
                self.budget.release(version);
                self.fail_batch(version, format!("publishing failed: {error}"));
                // The coordination state took the value: none other may
                // follow in this term.
                self.become_candidate("publication could not start");
                return;
            }
        };
        self.round = Some(Round {
            publication,
            state,
            previous: Arc::clone(&self.applied),
            deadline_ms: now_ms.saturating_add(self.settings.publish_timeout_ms),
            finished: false,
        });
        self.on_round(version, now_ms, |publication, coordination| {
            publication.start(&[], coordination)
        });
    }

    /// Runs `step` on the publication at `version`, the current one or the
    /// last finished one, and handles what it produced.
    pub(super) fn on_round(
        &mut self,
        version: i64,
        now_ms: u64,
        step: impl FnOnce(&mut Publication, &mut CoordinationState<P, S>) -> Vec<publication::Effect>,
    ) {
        if self.life == Life::Halted {
            return;
        }
        let current = self.round.as_ref().is_some_and(|r| r.version() == version);
        let slot = if current {
            &mut self.round
        } else {
            &mut self.trailing
        };
        let Some(round) = slot.as_mut().filter(|r| r.version() == version) else {
            return;
        };
        let produced = step(&mut round.publication, &mut self.coordination);
        let mut pump = Pump {
            coordination: &mut self.coordination,
            local: &self.local,
            max_term_seen: &mut self.max_term_seen,
            effects: &mut self.effects,
            now_ms,
        };
        let result = pump.run(round, produced);
        if !current && round.publication.incomplete().is_empty() {
            self.trailing = None;
        }
        match result {
            Err(error) => self.halt(error),
            Ok(Some(finished)) => {
                debug_assert!(current, "a finished round does not finish again");
                self.round_finished(finished);
            }
            Ok(None) => {}
        }
        // A late answer to a finished round can raise the term seen or
        // bring a vote (`updateMaxTermSeen`, `handleJoin`), acted on at
        // once with no publication in flight.
        if self.round.is_none() {
            self.check_term_bump();
            if self.life == Life::Leading {
                self.schedule_reconfiguration(now_ms);
            }
        }
    }

    /// The current round finished: committed and accepted here, the state
    /// goes to the host to apply; otherwise its batch fails and the leader
    /// stands again.
    fn round_finished(&mut self, finished: Finished) {
        let Finished { result, joins } = finished;
        match result {
            Ok(()) => {
                for join in &joins {
                    associated_join(&mut self.coordination, join);
                }
                let Some(round) = self.round.as_mut() else {
                    return;
                };
                round.finished = true;
                self.effects.push_back(Effect::Apply {
                    version: round.version(),
                    state: Arc::clone(&round.state),
                });
            }
            Err(error) => {
                let Some(round) = self.round.take() else {
                    return;
                };
                self.budget.release(round.version());
                self.fail_batch(round.version(), format!("publication failed: {error}"));
                self.become_candidate("Publication.onCompletion(false)");
            }
        }
    }

    /// The batch whose state is `version` fails `FailedToCommit`.
    fn fail_batch(&mut self, version: i64, reason: String) {
        if let Some(published) = self.service.published(version, Err(reason)) {
            self.answer(published.outcomes);
        }
    }

    /// A Java node the role may go to, a voter first.
    fn abdication_target(&self, completed: &[DiscoveryNode]) -> Option<DiscoveryNode> {
        let candidates = abdication_candidates(
            self.coordination.last_accepted(),
            completed,
            &self.local,
            self.coordination.strategy(),
        );
        let voters = self.coordination.last_committed_configuration();
        candidates
            .iter()
            .find(|node| voters.contains(&node.id))
            .or_else(|| candidates.first())
            .map(|node| (*node).clone())
    }

    /// `abdicateTo`: this node's vote for `target` in the next term, made
    /// durable first, then a start-join to every other node of the state,
    /// managers first, then it stands down.
    fn abdicate(&mut self, target: &DiscoveryNode) {
        let term = self
            .coordination
            .current_term()
            .max(self.max_term_seen)
            .saturating_add(1);
        self.max_term_seen = term;
        match self.coordination.handle_start_join(target, term) {
            Ok(join) => {
                self.last_join = Some(join.clone());
                self.effects.push_back(Effect::Join {
                    to: target.clone(),
                    join: Box::new(join),
                });
            }
            Err(CoordinationError::Persist(error)) => {
                self.halt(format!("failed to persist: {error}"));
                return;
            }
            // A later term is always taken.
            Err(CoordinationError::Rejected(_)) => {}
        }
        let request = StartJoinRequest {
            parent: TaskId::EMPTY,
            source: target.clone(),
            term,
        };
        let applied = Arc::clone(&self.applied);
        let others = || {
            applied
                .nodes
                .nodes
                .iter()
                .map(|(_, node)| node)
                .filter(|node| node.id != self.local.id)
        };
        let managers_first = others()
            .filter(|node| is_cluster_manager_eligible(node))
            .chain(others().filter(|node| !is_cluster_manager_eligible(node)));
        // ALLOC: one request per node of the state.
        let start_joins: Vec<_> = managers_first
            .map(|node| Effect::StartJoin {
                to: node.clone(),
                request: Box::new(request.clone()),
            })
            .collect();
        self.effects.extend(start_joins);
        self.effects.push_back(Effect::Abdicated {
            to: Box::new(target.clone()),
            term,
        });
        self.become_candidate(&format!("after abdicating to {}", node_text(target)));
    }

    /// `scheduleReconfigurationIfNeeded`: one `reconfigure` task at
    /// `URGENT` when the configuration should move and none is queued.
    pub(super) fn schedule_reconfiguration(&mut self, now_ms: u64) {
        // Called only while leading with no publication in flight.
        if self.reconfiguring {
            return;
        }
        let coordination = &self.coordination;
        let better = improve_configuration(
            coordination.last_accepted(),
            &self.local,
            |node| coordination.contains_join_vote_for(node),
            self.settings.auto_shrink,
        );
        // A full queue leaves it to the next publication's end.
        if better.is_none() || !self.service.has_room(1) {
            return;
        }
        let submitted = self.service.submit(
            TaskKey::Reconfigure,
            Priority::Urgent,
            "reconfigure",
            vec![LeaderTask::Reconfigure],
            now_ms,
            None,
        );
        self.reconfiguring = submitted.is_ok();
    }
}

/// `handleAssociatedJoin`: a vote of the current term from a node whose
/// vote is missing is counted. `handleJoin` refuses a vote of another
/// term itself, and a vote kept already is counted once, so the vote goes
/// to it as it is; a refusal changes nothing.
fn associated_join<P: PersistedState, S: ElectionStrategy>(
    coordination: &mut CoordinationState<P, S>,
    join: &Join,
) {
    let _ = coordination.handle_join(join);
}

/// Handles what a publication produced, this node's own target in place.
struct Pump<'a, P, S, C> {
    coordination: &'a mut CoordinationState<P, S>,
    local: &'a DiscoveryNode,
    max_term_seen: &'a mut i64,
    effects: &'a mut VecDeque<Effect<C>>,
    now_ms: u64,
}

impl<P: PersistedState, S: ElectionStrategy, C> Pump<'_, P, S, C> {
    /// Runs until nothing is left; the round's end if it came.
    ///
    /// # Errors
    ///
    /// A failed write of this node's acceptance or commit.
    fn run(
        &mut self,
        round: &mut Round,
        produced: Vec<publication::Effect>,
    ) -> Result<Option<Finished>, String> {
        let version = round.version();
        let mut work = VecDeque::from(produced);
        let mut finished = None;
        while let Some(effect) = work.pop_front() {
            match effect {
                publication::Effect::Publish { to, .. } if self.is_local(&to) => {
                    work.extend(self.accept_locally(round)?);
                }
                publication::Effect::Publish { to, form } => {
                    self.effects
                        .push_back(Effect::Publish { to, version, form });
                }
                publication::Effect::Commit { to, commit } if self.is_local(&to) => {
                    let result = match self.coordination.handle_commit(commit.term, commit.version)
                    {
                        Ok(()) => Ok(()),
                        Err(CoordinationError::Rejected(rejection)) => Err(rejection.message),
                        Err(CoordinationError::Persist(error)) => {
                            return Err(format!("failed to persist: {error}"));
                        }
                    };
                    work.extend(round.publication.commit_response(self.local, result));
                }
                publication::Effect::Commit { to, commit } => {
                    self.effects.push_back(Effect::Commit {
                        to,
                        version,
                        commit,
                    });
                }
                publication::Effect::Committed { elapsed_ms } => {
                    self.effects.push_back(Effect::Committed {
                        version,
                        elapsed_ms,
                    });
                }
                publication::Effect::NodeAck { node, error } => {
                    self.effects.push_back(Effect::NodeAck {
                        node,
                        version,
                        error,
                    });
                }
                // `onMissingJoin`: no vote kept from a manager-eligible
                // node (`missingJoinVoteFrom`), so the next election goes
                // past this term.
                publication::Effect::MissingJoin(node) => {
                    if is_cluster_manager_eligible(&node)
                        && !self.coordination.contains_join_vote_for(&node)
                    {
                        let term = round.publication.term().saturating_add(1);
                        *self.max_term_seen = (*self.max_term_seen).max(term);
                    }
                }
                publication::Effect::Join(join) => associated_join(self.coordination, &join),
                publication::Effect::Finished(end) => finished = Some(end),
            }
        }
        Ok(finished)
    }

    /// The Java's `DiscoveryNode.equals`: the same process.
    fn is_local(&self, node: &DiscoveryNode) -> bool {
        node.ephemeral_id == self.local.ephemeral_id
    }

    /// This node accepts its own state (`handlePublishRequest`). Its own
    /// vote, which the Java sends along, was counted when it won.
    fn accept_locally(&mut self, round: &mut Round) -> Result<Vec<publication::Effect>, String> {
        // ALLOC: the persisted copy of the published state, which the
        // budget reserved.
        let state = ClusterState::clone(&round.state);
        let effects = match self.coordination.handle_publish_request(state) {
            Ok(publish) => round.publication.publish_response(
                self.local,
                PublishWithJoinResponse {
                    publish,
                    join: None,
                },
                self.coordination,
                self.now_ms,
            ),
            Err(CoordinationError::Rejected(rejection)) => round.publication.publish_failed(
                self.local,
                SendFailure::Other(rejection.message),
                self.coordination,
            ),
            Err(CoordinationError::Persist(error)) => {
                return Err(format!("failed to persist: {error}"));
            }
        };
        Ok(effects)
    }
}
