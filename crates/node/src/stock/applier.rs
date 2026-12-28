//! The cluster-state model the Zen2 follower hands published bytes to:
//! each state or diff is decoded with `oss-stock-cluster-state`, applied to
//! the last one seen, and kept until the follower accepts or drops it.

use std::sync::Arc;

use oss_stock_cluster_state::{
    ClusterState, ClusterStateDiff, CustomRegistry, StateError, WireCtx,
};
use oss_stock_coordination::wire::{Publication, Rejection};
use oss_stock_coordination::{Applier, StateSummary};
use oss_transport::version::WireVersion;

/// The states a stock member holds: the last accepted, the pending one and
/// the last committed, which the node applies.
pub(crate) struct StateApplier {
    customs: CustomRegistry,
    accepted: Option<Arc<ClusterState>>,
    pending: Option<ClusterState>,
    committed: Option<Arc<ClusterState>>,
    placement: super::placement::Placement,
    /// Why the last committed state could place a stock shard here, if it could.
    placement_problem: Option<String>,
    /// The durable term and state of a cluster-manager-eligible member.
    voter: Option<super::manager::Voter>,
    /// The voter is lent to the standing machine: nothing may be stored.
    lent: bool,
}

impl StateApplier {
    /// An applier that has seen no state, decoding customs with `customs`.
    pub(crate) fn new(customs: CustomRegistry) -> Self {
        Self {
            customs,
            accepted: None,
            pending: None,
            committed: None,
            placement: super::placement::Placement::default(),
            placement_problem: None,
            voter: None,
            lent: false,
        }
    }

    /// Makes each term and accepted state durable in `voter` before the
    /// follower answers (`super::manager`).
    pub(crate) fn with_voter(mut self, voter: super::manager::Voter) -> Self {
        self.voter = Some(voter);
        self
    }

    /// Whether this node votes: an eligible member's.
    pub(crate) fn votes(&self) -> bool {
        self.voter.is_some()
    }

    /// Lends the voter's state to the standing machine; until it comes
    /// back nothing is stored here, so the follower must move no term.
    pub(crate) fn take_voter(&mut self) -> Option<super::manager::Voter> {
        let voter = self.voter.take();
        self.lent = voter.is_some();
        voter
    }

    /// The voter's state, back from the standing machine.
    pub(crate) fn give_voter(&mut self, voter: super::manager::Voter) {
        self.voter = Some(voter);
        self.lent = false;
    }

    /// A write while the voter is lent: the follower moved a term it does
    /// not hold, which is refused rather than reported durable.
    fn lent(&self) -> Result<(), Rejection> {
        if self.lent {
            return Err(Rejection {
                kind: oss_stock_coordination::wire::RejectionKind::IllegalState,
                // ALLOC: one message, a refused write.
                message: "the term is held by this node's election; the follower stores nothing"
                    .to_owned(),
            });
        }
        Ok(())
    }

    /// The state this node published and committed as the manager: the
    /// last accepted and the last committed, which the next diff applies
    /// to.
    pub(crate) fn install(&mut self, state: Arc<ClusterState>) {
        self.accepted = Some(Arc::clone(&state));
        self.committed = Some(state);
        self.recheck_placement();
    }

    /// Logs when the committed state starts or stops allowing a stock
    /// shard here: after the join the operator may change the awareness
    /// list or an index's auto-expand.
    fn recheck_placement(&mut self) {
        let Some(state) = self.committed.as_deref() else {
            return;
        };
        let problem = self.placement.check_join(state).err();
        if problem != self.placement_problem {
            match &problem {
                Some(why) => oss_obs::warn!("stock placement unguarded", why = why.as_str()),
                None => oss_obs::info!("stock placement guarded again"),
            }
            self.placement_problem = problem;
        }
    }

    /// Refuses join validation where a stock shard could be placed on this
    /// node (`super::placement`).
    pub(crate) fn with_placement(mut self, placement: super::placement::Placement) -> Self {
        self.placement = placement;
        self
    }

    /// The last committed state.
    #[cfg(test)]
    pub(crate) fn committed(&self) -> Option<&ClusterState> {
        self.committed.as_deref()
    }

    /// The last committed state, shared.
    pub(crate) fn committed_shared(&self) -> Option<Arc<ClusterState>> {
        self.committed.clone()
    }

    fn ctx(&self) -> Result<WireCtx<'_>, Rejection> {
        WireCtx::new(WireVersion::SHELL, &self.customs).map_err(refused)
    }

    fn decode(&self, publication: &Publication) -> Result<ClusterState, Rejection> {
        let ctx = self.ctx()?;
        if publication.is_full() {
            return ClusterState::from_bytes(publication.state(), &ctx).map_err(refused);
        }
        let Some(before) = self.accepted.as_deref().or(self.committed.as_deref()) else {
            return Err(Rejection::incompatible(
                "no state to apply the diff to".to_owned(),
            ));
        };
        let diff = ClusterStateDiff::from_bytes(publication.state(), &ctx).map_err(refused)?;
        diff.apply(before, &ctx).map_err(|e| match e {
            StateError::DiffMismatch { .. } => Rejection::incompatible(e.to_string()),
            other => refused(other),
        })
    }
}

/// A state this node cannot read: the manager names the reason, and a
/// custom no codec decodes is named by the error.
fn refused(error: StateError) -> Rejection {
    Rejection {
        kind: oss_stock_coordination::wire::RejectionKind::IllegalArgument,
        message: error.to_string(),
    }
}

/// The node attributes naming a remote cluster-state repository and a
/// remote routing-table repository (`RemoteStoreNodeAttribute`).
const REMOTE_STATE_KEYS: [&str; 2] = [
    "remote_store.state.repository",
    "remote_publication.state.repository",
];
const REMOTE_ROUTING_KEYS: [&str; 2] = [
    "remote_store.routing_table.repository",
    "remote_publication.routing_table.repository",
];

/// Refuses to join a cluster whose every node names both repositories: its
/// manager may publish through the repository
/// (`PublicationTransportHandler.newPublicationContext`, which stops
/// checking once every node had them), and a member reads only states
/// published over the transport.
fn refuse_remote_publication(state: &ClusterState) -> Result<(), Rejection> {
    let has = |node: &oss_transport::node::DiscoveryNode, keys: &[&str]| {
        node.attributes
            .iter()
            .any(|(key, _)| keys.contains(&key.as_str()))
    };
    let remote = !state.nodes.nodes.is_empty()
        && state
            .nodes
            .nodes
            .iter()
            .all(|(_, node)| has(node, &REMOTE_STATE_KEYS) && has(node, &REMOTE_ROUTING_KEYS));
    if remote {
        return Err(Rejection {
            kind: oss_stock_coordination::wire::RejectionKind::IllegalArgument,
            message: "remote cluster-state publication is on (every node names a remote state and routing table repository): a stock member reads only states published over the transport".to_owned(),
        });
    }
    Ok(())
}

/// The fields of `state` the follower's rules read.
fn summary(state: &ClusterState) -> StateSummary {
    let nodes = &state.nodes;
    let manager = nodes
        .cluster_manager
        .as_ref()
        .and_then(|id| nodes.nodes.get(id))
        .cloned();
    let managers = nodes
        .nodes
        .iter()
        .map(|(_, node)| node)
        .filter(|node| oss_stock_coordination::is_cluster_manager_eligible(node))
        .cloned()
        .collect(); // ALLOC: the manager-eligible nodes, a handful, once a state.
    StateSummary {
        term: state.metadata.coordination.term,
        version: state.version,
        state_uuid: state.state_uuid.clone(),
        cluster_uuid: state.metadata.cluster_uuid.clone(),
        cluster_uuid_committed: state.metadata.cluster_uuid_committed,
        cluster_manager: manager,
        cluster_manager_nodes: managers,
    }
}

impl Applier for StateApplier {
    fn read(&mut self, publication: &Publication) -> Result<StateSummary, Rejection> {
        let state = self.decode(publication)?;
        let summary = summary(&state);
        self.pending = Some(state);
        Ok(summary)
    }

    fn validate_pending(&mut self) -> Result<(), Rejection> {
        Ok(())
    }

    fn accept(&mut self) {
        if let Some(state) = self.pending.take() {
            self.accepted = Some(Arc::new(state));
        }
    }

    fn discard(&mut self) {
        self.pending = None;
    }

    fn commit(&mut self, term: i64, version: i64) {
        if let Some(state) = &self.accepted
            && state.version == version
            && state.metadata.coordination.term == term
        {
            self.committed = Some(Arc::clone(state));
            self.recheck_placement();
        }
    }

    fn validate(&mut self, state: &[u8]) -> Result<StateSummary, Rejection> {
        let ctx = self.ctx()?;
        let state = ClusterState::from_bytes(state, &ctx).map_err(refused)?;
        refuse_remote_publication(&state)?;
        self.placement.check_join(&state).map_err(|message| {
            oss_obs::warn!("stock join refused", why = message.as_str());
            Rejection {
                kind: oss_stock_coordination::wire::RejectionKind::IllegalArgument,
                message,
            }
        })?;
        Ok(summary(&state))
    }

    fn store_term(&mut self, term: i64) -> Result<(), Rejection> {
        self.lent()?;
        self.voter.as_mut().map_or(Ok(()), |v| v.store_term(term))
    }

    fn store_pending(&mut self) -> Result<(), Rejection> {
        self.lent()?;
        match (self.voter.as_mut(), self.pending.as_ref()) {
            (Some(voter), Some(state)) => voter.store_state(state),
            _ => Ok(()),
        }
    }

    fn store_commit(&mut self, _term: i64, _version: i64) -> Result<(), Rejection> {
        self.lent()?;
        self.voter
            .as_mut()
            .map_or(Ok(()), super::manager::Voter::store_commit)
    }
}

#[cfg(test)]
#[path = "applier_tests.rs"]
mod tests;
