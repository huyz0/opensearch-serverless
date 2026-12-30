//! A Java node taken in after the caretaker found no one to hand to.
//!
//! When no Java cluster-manager-eligible node accepted its first
//! publication, the caretaker stays the manager of it. A Java node that
//! comes back then cannot win an election by itself: the caretaker's
//! accepted state is fresher than its own, so it gets no pre-vote. Its
//! join is the way back: the caretaker publishes the state with the
//! joiner in it, as the Java's `JoinTaskExecutor` does with no reroute,
//! and once the joiner accepted it and a quorum committed it, hands the
//! joiner the role as after its first publication.
//!
//! Only a Java node is taken in: a caretaker never hands the role to
//! another Rust manager, which would hand it on in turn. Any other joiner is
//! refused as before. A joiner that conflicts with a known node (a
//! restarted node: the same id with a new ephemeral id, or the same
//! address) replaces it, as `becomeClusterManagerAndTrimConflictingNodes`
//! removes the old entry. Its shards stay assigned in the routing table:
//! the joiner fails a started copy it does not hold once it applies the
//! state, and its manager allocates it again.

use oss_stock_cluster_state::ClusterState;
use oss_stock_coordination::is_cluster_manager_eligible;
use oss_stock_coordination::wire::ApplyCommitRequest;
use oss_transport::node::DiscoveryNode;

use super::{Caretaker, Effect, Mode};
use crate::abdication::{abdication_candidates, is_rust_manager, may_win_election};
use crate::persisted::PersistedState;
use crate::state::CoordinationError;
use crate::strategy::ElectionStrategy;

impl<P: PersistedState, S: ElectionStrategy> Caretaker<P, S> {
    /// Whether it stays the manager of a committed state, having found no
    /// one to hand to, and would take `joiner` in: a Java
    /// cluster-manager-eligible node that may win an election, as only
    /// such a node can be handed the role once it accepted.
    pub fn admits(&self, joiner: &DiscoveryNode) -> bool {
        self.mode == Mode::Leader
            && self.published.is_none()
            && joiner.id != self.local.id
            && is_cluster_manager_eligible(joiner)
            && !is_rust_manager(joiner)
            && may_win_election(self.coordination.last_accepted(), joiner)
    }

    /// Publishes the committed state with `joiner` in it, if it
    /// [`Self::admits`] it; on the commit the role goes to the joiner.
    /// Returns whether it did. The host validates the join first, as the
    /// Java's `JoinHelper` does, and answers the join once this returns.
    ///
    /// # Errors
    ///
    /// The coordination state's refusal, or a failed write.
    pub fn admit(&mut self, joiner: &DiscoveryNode) -> Result<bool, CoordinationError> {
        if !self.admits(joiner) {
            return Ok(false);
        }
        let state = with_joiner(self.coordination.last_accepted(), joiner, (self.new_uuid)());
        self.coordination.handle_client_value(&state)?;
        self.remember_joiner(joiner);
        self.effects.push_back(Effect::Publish {
            to: self.others(&state),
            state: Box::new(state.clone()),
        });
        // ALLOC: the published state, kept to address the commit.
        self.published = Some(state.clone());
        self.acked.clear();
        // Accepted and persisted here now, counted toward the commit only
        // once the joiner accepted too: the role goes to a node that holds
        // the state, and a lone voter's own acceptance would commit at once.
        let own = self.coordination.handle_publish_request(state)?;
        // ALLOC: one id, the joiner's.
        self.held_ack = Some((joiner.id.clone(), own));
        Ok(true)
    }

    /// The commit a publish answer from `sender` completes, `commit` as
    /// the coordination state found it. While a joiner's publication is
    /// out, nothing commits before the joiner accepted, whatever quorum
    /// the other voters make: the role goes to it, so it must hold the
    /// state. Its acceptance counts this node's own held one too.
    pub(super) fn admission_commit(
        &mut self,
        sender: &DiscoveryNode,
        commit: Option<ApplyCommitRequest>,
    ) -> Result<Option<ApplyCommitRequest>, CoordinationError> {
        let Some((joiner, _)) = self.held_ack.as_ref() else {
            return Ok(commit);
        };
        if *joiner != sender.id {
            return Ok(None);
        }
        let Some((_, own)) = self.held_ack.take() else {
            return Ok(commit);
        };
        let local = self.local.clone();
        let counted = self.coordination.handle_publish_response(&local, own)?;
        Ok(commit.or(counted))
    }

    /// The node `abdicateTo` hands the role to: one of the nodes that
    /// accepted the publication the role may go to
    /// ([`abdication_candidates`]) in the committed state, as the Java reads
    /// the last accepted state after the commit; a voter first, where the
    /// Java picks at random.
    pub(super) fn abdication_target(&self) -> Option<DiscoveryNode> {
        let state = self.coordination.last_accepted();
        // The nodes that completed it: those that accepted, and this one,
        // as the Java's publication targets include the local node.
        // ALLOC: one entry per node that accepted, and this one.
        let mut completed = self.acked.clone();
        if !completed.iter().any(|n| n.id == self.local.id) {
            completed.push(self.local.clone());
        }
        let candidates =
            abdication_candidates(state, &completed, &self.local, self.coordination.strategy());
        // Abdication follows a commit, which made the accepted
        // configuration the committed one.
        let voters = self.coordination.last_committed_configuration();
        candidates
            .iter()
            .find(|node| voters.contains(&node.id))
            .or_else(|| candidates.first())
            .map(|node| (*node).clone())
    }
}

/// `accepted` with `joiner` added in place of any node it conflicts with,
/// one version on, under a fresh `state_uuid`.
fn with_joiner(
    accepted: &ClusterState,
    joiner: &DiscoveryNode,
    state_uuid: String,
) -> ClusterState {
    // ALLOC: one copy of the accepted state, as the Java builds one.
    let mut state = accepted.clone();
    let nodes = &mut state.nodes.nodes;
    // ALLOC: the ids of the entries it replaces, at most two: its own
    // (the same process again, or a restarted one) and one at its address.
    let stale: Vec<String> = nodes
        .iter()
        .filter(|(id, known)| id == &joiner.id || known.address == joiner.address)
        .map(|(id, _)| id.clone())
        .collect();
    for id in &stale {
        nodes.remove(id);
    }
    nodes.insert(joiner.id.clone(), joiner.clone());
    state.version = state.version.saturating_add(1);
    state.state_uuid = state_uuid;
    state
}
