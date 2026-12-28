//! The term and version rules of `CoordinationState`, for a node that is
//! never elected: the current term, the last accepted state's term and
//! version, and whether it is committed.
//!
//! The vote counting, publication quorums and voting configurations a
//! cluster manager needs are not here.

use oss_transport::node::DiscoveryNode;

use crate::applier::StateSummary;
use crate::wire::{Join, Rejection};

/// The last accepted state, as far as the rules read it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Accepted {
    /// Its term.
    pub term: i64,
    /// Its version.
    pub version: i64,
    /// Its cluster UUID, empty before the first state.
    pub cluster_uuid: String,
    /// Whether that UUID is committed.
    pub cluster_uuid_committed: bool,
    /// Whether this state was committed.
    pub committed: bool,
}

/// The follower's coordination state.
#[derive(Debug, Clone, Default)]
pub struct CoordinationState {
    current_term: i64,
    accepted: Accepted,
}

impl CoordinationState {
    /// The state a voter kept across a restart.
    pub fn restored(current_term: i64, accepted: Accepted) -> Self {
        Self {
            current_term,
            accepted,
        }
    }

    /// The current term.
    pub fn current_term(&self) -> i64 {
        self.current_term
    }

    /// The last accepted state's rule fields.
    pub fn accepted(&self) -> &Accepted {
        &self.accepted
    }

    /// `handleStartJoin`: moves to a higher term and votes for `source`.
    ///
    /// # Errors
    ///
    /// A coordination rejection when `term` is not above the current term.
    pub fn handle_start_join(
        &mut self,
        local: &DiscoveryNode,
        source: &DiscoveryNode,
        term: i64,
    ) -> Result<Join, Rejection> {
        if term <= self.current_term {
            return Err(Rejection::coordination(format!(
                "incoming term {term} not greater than current term {}",
                self.current_term
            )));
        }
        self.current_term = term;
        Ok(Join {
            source: local.clone(),
            target: source.clone(),
            term,
            last_accepted_term: self.accepted.term,
            last_accepted_version: self.accepted.version,
        })
    }

    /// The `Coordinator.handlePublishRequest` cluster-UUID check, before
    /// any term moves: a node that committed a cluster UUID refuses a
    /// state of another cluster.
    ///
    /// # Errors
    ///
    /// A coordination rejection naming both UUIDs.
    pub fn check_cluster(&self, source: &str, incoming: &StateSummary) -> Result<(), Rejection> {
        if self.accepted.cluster_uuid_committed
            && self.accepted.cluster_uuid != incoming.cluster_uuid
        {
            return Err(Rejection::coordination(format!(
                "received cluster state from {source} with a different cluster uuid {} than local cluster uuid {}, rejecting",
                incoming.cluster_uuid, self.accepted.cluster_uuid
            )));
        }
        Ok(())
    }

    /// `handlePublishRequest`: accepts a state of the current term newer
    /// than the last accepted one.
    ///
    /// # Errors
    ///
    /// A coordination rejection for another term, or for a version not
    /// above the last accepted in the same term.
    pub fn handle_publish(&mut self, incoming: &StateSummary) -> Result<(), Rejection> {
        if incoming.term != self.current_term {
            return Err(Rejection::coordination(format!(
                "incoming term {} does not match current term {}",
                incoming.term, self.current_term
            )));
        }
        if incoming.term == self.accepted.term && incoming.version <= self.accepted.version {
            return Err(Rejection::coordination(format!(
                "incoming version {} lower or equal to current version {}",
                incoming.version, self.accepted.version
            )));
        }
        self.accepted = Accepted {
            term: incoming.term,
            version: incoming.version,
            // ALLOC: one UUID per accepted state.
            cluster_uuid: incoming.cluster_uuid.clone(),
            cluster_uuid_committed: incoming.cluster_uuid_committed,
            committed: false,
        };
        Ok(())
    }

    /// `handleCommit`: the last accepted state is committed.
    ///
    /// # Errors
    ///
    /// A coordination rejection when the term is not the current or the
    /// last accepted one, or the version is not the last accepted.
    pub fn handle_commit(&mut self, term: i64, version: i64) -> Result<(), Rejection> {
        if term != self.current_term {
            return Err(Rejection::coordination(format!(
                "incoming term {term} does not match current term {}",
                self.current_term
            )));
        }
        if term != self.accepted.term {
            return Err(Rejection::coordination(format!(
                "incoming term {term} does not match last accepted term {}",
                self.accepted.term
            )));
        }
        if version != self.accepted.version {
            return Err(Rejection::coordination(format!(
                "incoming version {version} does not match current version {}",
                self.accepted.version
            )));
        }
        // `markLastAcceptedStateAsCommitted` also commits the cluster UUID.
        self.accepted.committed = true;
        self.accepted.cluster_uuid_committed = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_transport::node::TransportAddress;
    use oss_transport::version::WireVersion;
    use std::net::{IpAddr, Ipv4Addr};

    fn node(id: &str) -> DiscoveryNode {
        DiscoveryNode {
            name: id.into(),
            id: id.into(),
            ephemeral_id: id.into(),
            host_name: id.into(),
            host_address: "10.0.0.1".into(),
            address: TransportAddress {
                ip: IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
                host: "10.0.0.1".into(),
                port: 9300,
            },
            stream_address: None,
            attributes: Vec::new(),
            roles: Vec::new(),
            version: WireVersion::SHELL,
        }
    }

    fn summary(term: i64, version: i64, uuid: &str, committed: bool) -> StateSummary {
        StateSummary {
            term,
            version,
            state_uuid: format!("s{version}"),
            cluster_uuid: uuid.into(),
            cluster_uuid_committed: committed,
            cluster_manager: None,
            cluster_manager_nodes: Vec::new(),
        }
    }

    #[test]
    fn a_start_join_moves_the_term_up_only() {
        let mut state = CoordinationState::default();
        let join = state
            .handle_start_join(&node("r1"), &node("m1"), 3)
            .unwrap();
        assert_eq!(
            (
                join.term,
                join.last_accepted_term,
                join.last_accepted_version
            ),
            (3, 0, 0)
        );
        assert!(join.targets(&node("m1")));
        assert!(!join.targets(&node("m2")));
        assert_eq!(state.current_term(), 3);
        let refused = state
            .handle_start_join(&node("r1"), &node("m2"), 3)
            .unwrap_err();
        assert_eq!(
            refused.message,
            "incoming term 3 not greater than current term 3"
        );
    }

    #[test]
    fn publish_needs_the_current_term_and_a_newer_version() {
        let mut state = CoordinationState::default();
        state
            .handle_start_join(&node("r1"), &node("m1"), 2)
            .unwrap();
        let stale = state.handle_publish(&summary(1, 9, "c", true)).unwrap_err();
        assert_eq!(
            stale.message,
            "incoming term 1 does not match current term 2"
        );
        state.handle_publish(&summary(2, 5, "c", false)).unwrap();
        let old = state
            .handle_publish(&summary(2, 5, "c", false))
            .unwrap_err();
        assert_eq!(
            old.message,
            "incoming version 5 lower or equal to current version 5"
        );
        state.handle_publish(&summary(2, 6, "c", false)).unwrap();
        assert_eq!(state.accepted().version, 6);
        assert!(!state.accepted().committed);
    }

    #[test]
    fn commit_needs_the_accepted_term_and_version_and_commits_the_uuid() {
        let mut state = CoordinationState::default();
        state
            .handle_start_join(&node("r1"), &node("m1"), 2)
            .unwrap();
        assert!(
            state
                .handle_commit(2, 0)
                .unwrap_err()
                .message
                .contains("last accepted term 0")
        );
        state.handle_publish(&summary(2, 5, "c", false)).unwrap();
        assert!(
            state
                .handle_commit(1, 5)
                .unwrap_err()
                .message
                .contains("current term 2")
        );
        assert!(
            state
                .handle_commit(2, 4)
                .unwrap_err()
                .message
                .contains("current version 5")
        );
        state.handle_commit(2, 5).unwrap();
        assert!(state.accepted().committed && state.accepted().cluster_uuid_committed);
        let foreign = state
            .check_cluster("m9", &summary(2, 6, "other", true))
            .unwrap_err();
        assert!(
            foreign
                .message
                .contains("different cluster uuid other than local cluster uuid c")
        );
        state
            .check_cluster("m1", &summary(2, 6, "c", true))
            .unwrap();
    }
}
