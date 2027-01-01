//! The leader's publications: a batch's state published, this node's own
//! acceptance and commit handled in place, the state applied, then the
//! role handed on or the configuration moved
//! (`Coordinator.publish` and `CoordinatorPublication`).

use std::sync::Arc;

use oss_stock_cluster_state::ClusterState;
use oss_stock_coordination::is_cluster_manager_eligible;
use oss_stock_coordination::wire::{PublishWithJoinResponse, StartJoinRequest, node_text};
use oss_stock_manager::abdication::abdication_candidates;
use oss_stock_manager::{CoordinationError, CoordinationState, ElectionStrategy, PersistedState};
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::TaskId;

use super::pump::{Pump, associated_join};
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
        // `localNodeAckEvent`: this node applied the state.
        self.acks.node_ack(version, false, &mut self.effects);
        let previous = std::mem::replace(&mut self.applied, Arc::clone(&round.state));
        self.budget.release(previous.version);
        let completed = round.publication.completed_nodes();
        self.trailing = (!round.publication.incomplete().is_empty()).then_some(round);
        let published = self.service.published(version, Ok(())).map(|published| {
            self.answer(published.outcomes);
            published.key
        });
        self.max_term_seen = self.max_term_seen.max(self.coordination.current_term());
        self.check_term_bump();
        if self.life == Life::Leading {
            match self.abdication_target(&completed) {
                Some(target) => self.abdicate(&target),
                None => self.schedule_reconfiguration(now_ms),
            }
        }
        if let Some(key) = published.filter(|_| self.life == Life::Leading) {
            self.after_published(key, now_ms);
        }
        // `startLagDetector`: after abdicating or standing again nothing
        // is tracked, so this starts no check.
        self.lag.start(version, now_ms);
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
        self.acks.node_ack(version, true, &mut self.effects);
        if let Some(published) = self.service.published(version, Err(error.to_owned())) {
            self.answer(published.outcomes);
        }
        self.become_candidate("clusterApplier#onNewClusterState");
        self.drive(now_ms);
    }

    /// `publish`: room reserved, the value handed to the coordination
    /// state, the checkers and lag detector set to the state's nodes, the
    /// round started without the nodes failed so far.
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
        let published = Arc::clone(&state);
        self.round = Some(Round {
            publication,
            state,
            previous: Arc::clone(&self.applied),
            deadline_ms: now_ms.saturating_add(self.settings.publish_timeout_ms),
            finished: false,
        });
        let faulty = self.publishing_to(&published.nodes, now_ms);
        self.on_round(version, now_ms, |publication, coordination| {
            publication.start(&faulty, coordination)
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
            lag: &mut self.lag,
            acks: &mut self.acks,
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
