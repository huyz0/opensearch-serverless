//! A cluster-manager-eligible member: it announces the `cluster_manager`
//! role and votes, so its term and last accepted state live on its own
//! disk and survive a restart, as a Java node's do. Off unless
//! `serverless.node.stock_cluster_manager` is true; the directory is
//! `serverless.node.stock_state_dir`. The node id is kept there too: the
//! voting configuration names nodes by id, so a voter keeps its id.
//!
//! The member votes through the follower (`oss_stock_coordination`): the
//! [`Voter`] makes each term and accepted state durable before the
//! follower answers. When the follower finds no manager, the member
//! stands for election ([`Stand`]): the term moves to the caretaker
//! (`oss_stock_manager::caretaker`) until it handed the role to a Java
//! node.

mod allocation;
mod files;
mod handing_on;
mod health_waits;
mod leader_settings;
mod serve_delete;
mod serve_health;
mod serve_pending;
mod serve_settings;
mod serve_state;
mod serve_term;
mod stand;

pub(crate) use handing_on::{Answering, Unserved, handing_on};
pub(crate) use serve_term::{TermVersion, note as note_term};

pub(crate) use stand::{Out, Stand, owns, random_long};

use std::path::{Path, PathBuf};

use oss_stock_cluster_state::ClusterState;
use oss_stock_coordination::Follower;
use oss_stock_coordination::state::Accepted;
use oss_stock_coordination::wire::{Rejection, RejectionKind};
use oss_stock_manager::{DiskPersistedState, PersistError, PersistedState};
use oss_transport::node::TransportAddress;
use oss_transport::node::{DiscoveryNode, NodeRole};

use super::applier::StateApplier;
use super::config::MemberConfig;
use crate::boot::persisted::node_settings::NodeSettings;
use files::DirFiles;

const SWITCH: &str = "OSS_NODE_STOCK_CLUSTER_MANAGER";
const DIR: &str = "OSS_NODE_STOCK_STATE_DIR";

/// A member that is cluster-manager-eligible, and where it keeps its state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Eligible {
    dir: PathBuf,
}

impl Eligible {
    /// Reads the switch and the directory; `None` when the member is not
    /// eligible, the default.
    ///
    /// # Errors
    ///
    /// The switch is not `true` or `false`, or it is on with no directory.
    pub(crate) fn read(settings: &NodeSettings) -> Result<Option<Self>, String> {
        let get = |name: &str| {
            settings
                .get(name)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        match get(SWITCH).as_deref() {
            None | Some("false") => return Ok(None),
            Some("true") => {}
            Some(other) => {
                return Err(format!(
                    "[serverless.node.stock_cluster_manager] is [{other}]: it is true or false"
                ));
            }
        }
        let dir = get(DIR).ok_or(
            "a cluster-manager-eligible member ([serverless.node.stock_cluster_manager]) keeps \
             its term and last accepted state in [serverless.node.stock_state_dir]: name one",
        )?;
        Ok(Some(Self {
            dir: PathBuf::from(dir),
        }))
    }

    /// The directory the state lives in.
    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    /// Opens the state kept in the directory, or starts one with an id
    /// from `new_id`, written at once.
    ///
    /// # Errors
    ///
    /// The directory or a file of it cannot be read, written or decoded:
    /// a voter must not start on a state it cannot trust.
    pub(crate) fn open(
        &self,
        cluster: &str,
        new_id: impl FnOnce() -> String,
    ) -> Result<Voter, String> {
        let files = DirFiles::open(&self.dir)?;
        let state = DiskPersistedState::open(
            files,
            oss_stock_cluster_state::customs::registry(),
            super::STATE_LIMIT,
            cluster,
            new_id,
        )
        .map_err(|e| format!("the cluster-manager state in {}: {e}", self.dir.display()))?;
        let kept = state.last_accepted();
        oss_obs::debug!(
            "stock cluster-manager state read",
            cluster_uuid = kept.metadata.cluster_uuid.as_str(),
            committed = kept.metadata.cluster_uuid_committed
        );
        Ok(Voter { state })
    }
}

/// The member's follower as `local`, probing `seeds`: an eligible one
/// votes through it, from the term and state it kept.
///
/// # Errors
///
/// The eligible member's state cannot be opened.
pub(crate) fn follower(
    config: &MemberConfig,
    local: DiscoveryNode,
    seeds: Vec<TransportAddress>,
) -> Result<Follower<StateApplier>, String> {
    let mut applier = StateApplier::new(oss_stock_cluster_state::customs::registry())
        .with_placement(config.placement.clone());
    let mut kept = None;
    if let Some(eligible) = &config.manager {
        let voter = eligible.open(&config.cluster, || config.id.clone())?;
        if voter.node_id() != config.id {
            return Err(format!(
                "the cluster-manager state in {} names node [{}], not [{}]",
                eligible.dir().display(),
                voter.node_id(),
                config.id
            ));
        }
        oss_obs::info!(
            "stock cluster-manager state opened",
            term = voter.term(),
            version = voter.accepted().version
        );
        kept = Some((voter.term(), voter.accepted()));
        applier = applier.with_voter(voter);
    }
    let mut follower = Follower::new(local, config.coordination, seeds, applier);
    if let Some((term, accepted)) = kept {
        follower.restore(term, accepted);
    }
    follower.set_state_limit(super::STATE_LIMIT);
    Ok(follower)
}

/// `DiscoveryNodeRole.CLUSTER_MANAGER_ROLE`.
pub(crate) fn role() -> NodeRole {
    NodeRole::new("cluster_manager", "m", false)
}

/// Announces the role on `node`, and that it is a caretaker.
pub(crate) fn announce(node: &mut DiscoveryNode) {
    node.roles.push(role());
    // Another caretaker never hands this one the role.
    let (key, value) = oss_stock_manager::abdication::CARETAKER_ATTRIBUTE;
    // ALLOC: one attribute, once.
    node.attributes.push((key.to_owned(), value.to_owned()));
}

/// A voter's durable term and last accepted state.
pub(crate) struct Voter {
    state: DiskPersistedState<DirFiles>,
}

/// The rule fields of `state`, as a follower restores them.
fn accepted_of(state: &ClusterState) -> Accepted {
    Accepted {
        term: state.metadata.coordination.term,
        version: state.version,
        // ALLOC: one UUID, at start or a hand-back.
        cluster_uuid: state.metadata.cluster_uuid.clone(),
        cluster_uuid_committed: state.metadata.cluster_uuid_committed,
        committed: false,
    }
}

fn refused(error: PersistError) -> Rejection {
    Rejection {
        kind: RejectionKind::IllegalState,
        message: error.message,
    }
}

impl Voter {
    /// The node id kept across restarts.
    pub(crate) fn node_id(&self) -> &str {
        self.state.node_id()
    }

    /// The durable current term.
    pub(crate) fn term(&self) -> i64 {
        self.state.current_term()
    }

    /// Hands the persisted state to the standing machine.
    pub(crate) fn into_state(self) -> DiskPersistedState<DirFiles> {
        self.state
    }

    /// Takes the persisted state back from the standing machine.
    pub(crate) fn from_state(state: DiskPersistedState<DirFiles>) -> Self {
        Self { state }
    }

    /// The last accepted state's rule fields, as the follower restores
    /// them. Whether it was committed is not kept: no rule of the
    /// follower's reads it, only the cluster UUID's commit. The version is
    /// the state's, which the Java's `getVersionOrMetadataVersion` also
    /// gives at every term but the Zen1 one, which a 3.10.0 cluster never
    /// publishes in.
    pub(crate) fn accepted(&self) -> Accepted {
        accepted_of(self.state.last_accepted())
    }

    /// `setCurrentTerm`.
    ///
    /// # Errors
    ///
    /// The write did not become durable.
    pub(crate) fn store_term(&mut self, term: i64) -> Result<(), Rejection> {
        self.state.set_current_term(term).map_err(refused)
    }

    /// `setLastAcceptedState`.
    ///
    /// # Errors
    ///
    /// As [`Voter::store_term`].
    pub(crate) fn store_state(&mut self, state: &ClusterState) -> Result<(), Rejection> {
        // ALLOC: one cluster state per accepted publication, bounded by the
        // state limit; the persisted state keeps it as the last accepted.
        self.state.set_last_accepted(state.clone()).map_err(refused)
    }

    /// `markLastAcceptedStateAsCommitted`.
    ///
    /// # Errors
    ///
    /// As [`Voter::store_term`].
    pub(crate) fn store_commit(&mut self) -> Result<(), Rejection> {
        self.state.mark_last_accepted_committed().map_err(refused)
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "pending_bound_tests.rs"]
mod pending_bound_tests;
