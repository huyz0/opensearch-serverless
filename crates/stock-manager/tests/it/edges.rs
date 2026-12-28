//! What the Java's tests do not reach: a write that fails, the Zen1-term
//! publication from a new manager, and a node's text with every part.

use std::net::{IpAddr, Ipv6Addr};

use oss_stock_cluster_state::ClusterState;
use oss_stock_manager::prevote::node_text;
use oss_stock_manager::{
    CoordinationError, CoordinationState, DefaultElectionStrategy, InMemoryPersistedState,
    PersistError, PersistedState, PreVoteAnswerer, PreVoteResponse,
};
use oss_transport::node::TransportAddress;

use crate::support::{config, node, state};

/// A persisted state whose writes fail once `failing` is set.
struct Flaky {
    inner: InMemoryPersistedState,
    failing: bool,
}

impl PersistedState for Flaky {
    fn current_term(&self) -> i64 {
        self.inner.current_term()
    }

    fn last_accepted(&self) -> &ClusterState {
        self.inner.last_accepted()
    }

    fn set_current_term(&mut self, term: i64) -> Result<(), PersistError> {
        if self.failing {
            return Err(PersistError {
                message: "disk full".into(),
            });
        }
        self.inner.set_current_term(term)
    }

    fn set_last_accepted(&mut self, state: ClusterState) -> Result<(), PersistError> {
        if self.failing {
            return Err(PersistError {
                message: "disk full".into(),
            });
        }
        self.inner.set_last_accepted(state)
    }
}

#[test]
fn a_failed_write_answers_nothing_and_moves_nothing() {
    let n1 = node("node1", true);
    let c = config(&["node1"]);
    let persisted = Flaky {
        inner: InMemoryPersistedState::new(0, state(0, 0, &n1, &c, &c, 1)),
        failing: false,
    };
    let mut cs = CoordinationState::new(n1.clone(), persisted, DefaultElectionStrategy);
    cs.handle_start_join(&n1, 2).unwrap();
    cs.handle_publish_request(state(2, 3, &n1, &c, &c, 1))
        .unwrap();
    let mut persisted = cs.into_persisted();
    persisted.failing = true;
    let mut cs = CoordinationState::new(n1.clone(), persisted, DefaultElectionStrategy);
    let start = cs.handle_start_join(&n1, 3).unwrap_err();
    assert!(matches!(start, CoordinationError::Persist(_)));
    assert_eq!(start.to_string(), "failed to persist: disk full");
    assert_eq!(cs.current_term(), 2);
    assert!(cs.join_votes().nodes().is_empty());
    let publish = cs
        .handle_publish_request(state(2, 4, &n1, &c, &c, 2))
        .unwrap_err();
    assert!(matches!(publish, CoordinationError::Persist(_)));
    assert_eq!(cs.last_accepted_version(), 3);
    let commit = cs.handle_commit(2, 3).unwrap_err();
    assert!(matches!(commit, CoordinationError::Persist(_)));
    assert!(
        !cs.persisted()
            .last_accepted()
            .metadata
            .cluster_uuid_committed
    );
    let refused = cs.handle_start_join(&n1, 1).unwrap_err();
    assert_eq!(
        refused.to_string(),
        "incoming term 1 not greater than current term 2"
    );
}

#[test]
fn at_the_zen1_term_a_new_manager_may_republish_a_version() {
    let (n1, n2) = (node("node1", true), node("node2", true));
    let c = config(&["node1"]);
    let mut accepted = state(0, 5, &n1, &c, &c, 1);
    accepted.nodes.cluster_manager = Some("node1".into());
    let mut cs = CoordinationState::new(
        n1.clone(),
        InMemoryPersistedState::new(0, accepted),
        DefaultElectionStrategy,
    );
    let mut same_manager = state(0, 5, &n1, &c, &c, 2);
    same_manager.nodes.cluster_manager = Some("node1".into());
    assert!(cs.handle_publish_request(same_manager).is_err());
    let mut new_manager = state(0, 5, &n2, &c, &c, 3);
    new_manager.nodes.cluster_manager = Some("node2".into());
    cs.handle_publish_request(new_manager).unwrap();
    assert_eq!(crate::support::value(cs.last_accepted()), 3);
}

#[test]
fn a_nodes_text_has_every_part() {
    let mut n = node("n", true);
    n.name = "name".into();
    n.address = TransportAddress {
        ip: IpAddr::V6(Ipv6Addr::LOCALHOST),
        host: "::1".into(),
        port: 9300,
    };
    n.stream_address = Some(n.address.clone());
    n.attributes = vec![
        ("a".into(), "1".into()),
        ("remote_store.state.repository".into(), "r".into()),
        ("b".into(), "2".into()),
        ("remote_publication.x".into(), "y".into()),
    ];
    assert_eq!(
        node_text(&n),
        "{name}{n}{n-eph}{10.0.0.1}{[::1]:9300}{[::1]:9300}{dm}{a=1, b=2}"
    );
    n.roles.clear();
    n.attributes.clear();
    assert_eq!(
        node_text(&n),
        "{name}{n}{n-eph}{10.0.0.1}{[::1]:9300}{[::1]:9300}"
    );
}

#[test]
fn the_answerer_gives_what_it_was_told() {
    let mut answerer = PreVoteAnswerer::new(PreVoteResponse::default(), None);
    let response = PreVoteResponse {
        current_term: 4,
        last_accepted_term: 3,
        last_accepted_version: 2,
    };
    answerer.update(response, None);
    assert_eq!(answerer.response(), response);
    let error = PersistError {
        message: "x".into(),
    };
    assert_eq!(error.to_string(), "x");
    let rejected: CoordinationError = CoordinationError::Rejected(
        oss_stock_coordination::wire::Rejection::coordination("no".into()),
    );
    assert_eq!(rejected.to_string(), "no");
}

#[test]
fn a_bootstrap_state_must_be_a_bootstrap_state() {
    let n1 = node("node1", true);
    let (empty, c) = (oss_stock_cluster_state::Set::default(), config(&["node1"]));
    let mut cs = CoordinationState::new(
        n1.clone(),
        InMemoryPersistedState::new(0, state(0, 0, &n1, &empty, &empty, 1)),
        DefaultElectionStrategy,
    );
    for bad in [
        state(1, 0, &n1, &c, &c, 1),
        state(0, 4, &n1, &c, &c, 1),
        state(0, 0, &n1, &empty, &c, 1),
        state(0, 0, &n1, &c, &empty, 1),
    ] {
        let refused = cs.set_initial_state(bad).unwrap_err();
        assert!(
            refused
                .to_string()
                .starts_with("initial state must have term 0, version 0")
        );
    }
    cs.set_initial_state(state(0, 0, &n1, &c, &c, 1)).unwrap();
}

#[test]
fn a_repeat_vote_keeps_the_newest_node() {
    let mut votes = oss_stock_manager::VoteCollection::new();
    let first = node("node1", true);
    let restarted = crate::support::node_with_ephemeral("node1", "again", true);
    assert!(votes.add_vote(&first));
    assert!(!votes.add_vote(&restarted));
    assert_eq!(votes.nodes().len(), 1);
    assert_eq!(votes.nodes()[0].ephemeral_id, "again");
}
