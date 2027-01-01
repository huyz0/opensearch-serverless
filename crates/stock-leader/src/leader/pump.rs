//! What a publication produced, handled for the leader: this node's own
//! acceptance and commit in place, the other nodes' sends and acks for
//! the host, missing votes and associated joins (`CoordinatorPublication`).

use std::collections::VecDeque;

use oss_stock_cluster_state::ClusterState;
use oss_stock_coordination::is_cluster_manager_eligible;
use oss_stock_coordination::wire::{Join, PublishWithJoinResponse};
use oss_stock_manager::{CoordinationError, CoordinationState, ElectionStrategy, PersistedState};
use oss_transport::node::DiscoveryNode;

use super::Effect;
use super::round::Round;
use crate::lag::LagDetector;
use crate::publication::{self, Finished, SendFailure};

/// `handleAssociatedJoin`: a vote of the current term from a node whose
/// vote is missing is counted. `handleJoin` refuses a vote of another
/// term itself, and a vote kept already is counted once, so the vote goes
/// to it as it is; a refusal changes nothing.
pub(super) fn associated_join<P: PersistedState, S: ElectionStrategy>(
    coordination: &mut CoordinationState<P, S>,
    join: &Join,
) {
    let _ = coordination.handle_join(join);
}

/// Handles what a publication produced, this node's own target in place.
pub(super) struct Pump<'a, P, S, C> {
    pub(super) coordination: &'a mut CoordinationState<P, S>,
    pub(super) local: &'a DiscoveryNode,
    pub(super) max_term_seen: &'a mut i64,
    pub(super) effects: &'a mut VecDeque<Effect<C>>,
    /// Takes the applied version of each node's successful ack.
    pub(super) lag: &'a mut LagDetector,
    /// Counts the commit and each node's ack for the acknowledged tasks.
    pub(super) acks: &'a mut super::acks::Books<C>,
    pub(super) now_ms: u64,
}

impl<P: PersistedState, S: ElectionStrategy, C> Pump<'_, P, S, C> {
    /// Runs until nothing is left; the round's end if it came.
    ///
    /// # Errors
    ///
    /// A failed write of this node's acceptance or commit.
    pub(super) fn run(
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
                    self.acks
                        .committed(version, elapsed_ms, self.now_ms, self.effects);
                    self.effects.push_back(Effect::Committed {
                        version,
                        elapsed_ms,
                    });
                }
                publication::Effect::NodeAck { node, error } => {
                    if error.is_none() {
                        self.lag.applied(&node, version);
                    }
                    self.acks.node_ack(version, error.is_some(), self.effects);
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
