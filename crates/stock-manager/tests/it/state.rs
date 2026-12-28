//! `CoordinationStateTests` at 3.10.0, case by case, with the Java's
//! random picks fixed to values inside its ranges.

use oss_stock_cluster_state::Set;
use oss_stock_coordination::wire::Join;
use oss_stock_manager::persisted::committed_form;
use oss_stock_manager::{
    CoordinationError, CoordinationState, DefaultElectionStrategy, InMemoryPersistedState,
    VoteCollection,
};
use oss_transport::node::DiscoveryNode;

use crate::support::{config, node, state};

pub(crate) type Cs = CoordinationState<InMemoryPersistedState, DefaultElectionStrategy>;

pub(crate) fn fresh(local: &DiscoveryNode) -> Cs {
    let empty = Set::default();
    let initial = state(0, 0, local, &empty, &empty, 42);
    CoordinationState::new(
        local.clone(),
        InMemoryPersistedState::new(0, initial),
        DefaultElectionStrategy,
    )
}

pub(crate) fn message(error: CoordinationError) -> String {
    match error {
        CoordinationError::Rejected(rejection) => rejection.message,
        CoordinationError::Persist(error) => panic!("unexpected persist failure {error}"),
    }
}

pub(crate) struct Three {
    pub(crate) n1: DiscoveryNode,
    pub(crate) n2: DiscoveryNode,
    pub(crate) cs1: Cs,
    pub(crate) cs2: Cs,
    pub(crate) cs3: Cs,
}

pub(crate) fn three() -> Three {
    let (n1, n2, n3) = (
        node("node1", true),
        node("node2", true),
        node("node3", true),
    );
    Three {
        cs1: fresh(&n1),
        cs2: fresh(&n2),
        cs3: fresh(&n3),
        n1,
        n2,
    }
}

/// `cs1` bootstrapped with `{node1}`.
pub(crate) fn bootstrapped() -> Three {
    let mut t = three();
    let initial = config(&["node1"]);
    t.cs1
        .set_initial_state(state(0, 0, &t.n1, &initial, &initial, 42))
        .unwrap();
    t
}

/// `cs1` bootstrapped, elected by its own join in term 3.
pub(crate) fn elected() -> (Three, Join) {
    let mut t = bootstrapped();
    let n1 = t.n1.clone();
    let join = t.cs1.handle_start_join(&n1, 3).unwrap();
    assert!(t.cs1.handle_join(&join).unwrap());
    assert!(t.cs1.election_won());
    (t, join)
}

#[test]
fn initial_state_is_set_once() {
    let mut t = bootstrapped();
    assert_eq!(super::support::value(t.cs1.last_accepted()), 42);
    let initial = config(&["node1"]);
    let again = t
        .cs1
        .set_initial_state(state(0, 0, &t.n1, &initial, &initial, 42))
        .unwrap_err();
    assert!(message(again).contains("initial state already set"));
}

#[test]
fn start_join_before_and_after_bootstrap() {
    for boot in [false, true] {
        let mut t = if boot { bootstrapped() } else { three() };
        let n2 = t.n2.clone();
        let join = t.cs1.handle_start_join(&n2, 4).unwrap();
        assert_eq!(join.target, t.n2);
        assert_eq!(join.source, t.n1);
        assert_eq!(
            (
                join.term,
                join.last_accepted_term,
                join.last_accepted_version
            ),
            (4, 0, 0)
        );
        assert_eq!(t.cs1.current_term(), 4);
        for term in [0, 3, 4] {
            let refused = t.cs1.handle_start_join(&n2, term).unwrap_err();
            assert!(message(refused).contains("not greater than current term"));
        }
    }
}

#[test]
fn join_before_bootstrap_is_refused() {
    let mut t = three();
    let n1 = t.n1.clone();
    let join = t.cs1.handle_start_join(&n1, 2).unwrap();
    assert!(
        message(t.cs1.handle_join(&join).unwrap_err())
            .contains("this node has not received its initial configuration yet")
    );
}

#[test]
fn join_after_a_restart_needs_a_new_term_first() {
    let mut t = three();
    let n1 = t.n1.clone();
    let join = t.cs1.handle_start_join(&n1, 2).unwrap();
    let restarted = CoordinationState::new(n1, t.cs1.into_persisted(), DefaultElectionStrategy);
    let mut restarted = restarted;
    assert!(
        message(restarted.handle_join(&join).unwrap_err())
            .contains("ignored join as term has not been incremented yet after reboot")
    );
}

#[test]
fn join_to_another_node_is_refused() {
    let mut t = three();
    let n2 = t.n2.clone();
    let join = t.cs1.handle_start_join(&n2, 2).unwrap();
    assert!(message(t.cs1.handle_join(&join).unwrap_err()).contains("wrong node"));
}

#[test]
fn join_of_another_term_is_refused() {
    let mut t = bootstrapped();
    let n2 = t.n2.clone();
    t.cs1.handle_start_join(&n2, 5).unwrap();
    let bad = Join {
        source: t.n2.clone(),
        target: t.n1.clone(),
        term: 4,
        last_accepted_term: 1,
        last_accepted_version: 1,
    };
    assert!(message(t.cs1.handle_join(&bad).unwrap_err()).contains("does not match current term"));
}

/// `cs1` accepted a state of term 2, version 9, then moved to term 6.
fn accepted_then_moved() -> Three {
    let mut t = bootstrapped();
    let (n1, n2) = (t.n1.clone(), t.n2.clone());
    let initial = config(&["node1"]);
    t.cs1.handle_start_join(&n2, 2).unwrap();
    t.cs1
        .handle_publish_request(state(2, 9, &n1, &initial, &initial, 42))
        .unwrap();
    t.cs1.handle_start_join(&n2, 6).unwrap();
    t
}

#[test]
fn a_fresher_joiner_is_refused() {
    let mut t = accepted_then_moved();
    let mut join = Join {
        source: t.n2.clone(),
        target: t.n1.clone(),
        term: 6,
        last_accepted_term: 3,
        last_accepted_version: 0,
    };
    assert!(
        message(t.cs1.handle_join(&join).unwrap_err())
            .contains("higher than current last accepted term")
    );
    join.last_accepted_term = 2;
    join.last_accepted_version = 10;
    assert_eq!(
        message(t.cs1.handle_join(&join).unwrap_err()),
        "incoming last accepted version 10 of join higher than current last accepted version 9 in term 2"
    );
}

#[test]
fn an_older_or_equal_joiner_wins_the_election() {
    for (accepted_term, accepted_version) in [(1, 20), (2, 9), (2, 0)] {
        let mut t = accepted_then_moved();
        let join = Join {
            source: t.n1.clone(),
            target: t.n1.clone(),
            term: 6,
            last_accepted_term: accepted_term,
            last_accepted_version: accepted_version,
        };
        assert!(t.cs1.handle_join(&join).unwrap());
        assert!(t.cs1.election_won());
        assert!(t.cs1.contains_join_vote_for(&t.n1));
        assert!(t.cs1.contains_join(&join));
        assert!(!t.cs1.contains_join_vote_for(&t.n2));
        assert_eq!(
            t.cs1.last_published_version(),
            t.cs1.last_accepted_version()
        );
        assert!(!t.cs1.handle_join(&join).unwrap());
        assert!(t.cs1.invariant_holds());
    }
}

#[test]
fn a_vote_outside_the_configuration_does_not_win() {
    let mut t = accepted_then_moved();
    let join = Join {
        source: t.n2.clone(),
        target: t.n1.clone(),
        term: 6,
        last_accepted_term: 2,
        last_accepted_version: 9,
    };
    assert!(t.cs1.handle_join(&join).unwrap());
    assert!(!t.cs1.election_won());
    assert_eq!(t.cs1.last_published_version(), 0);
    assert!(!t.cs1.handle_join(&join).unwrap());
}

#[test]
fn an_election_needs_both_configurations() {
    for (committed, accepted) in [(["node1"], ["node2"]), (["node2"], ["node1"])] {
        let mut t = three();
        let n1 = t.n1.clone();
        t.cs1
            .set_initial_state(state(
                0,
                0,
                &n1,
                &config(&committed),
                &config(&accepted),
                42,
            ))
            .unwrap();
        let join = t.cs1.handle_start_join(&n1, 2).unwrap();
        assert!(t.cs1.handle_join(&join).unwrap());
        assert!(!t.cs1.election_won());
        assert_eq!(t.cs1.last_published_version(), 0);
    }
}

#[test]
fn a_client_value_after_winning() {
    let mut t = bootstrapped();
    let n1 = t.n1.clone();
    let v1 = t.cs1.handle_start_join(&n1, 3).unwrap();
    let v2 = t.cs2.handle_start_join(&n1, 3).unwrap();
    assert!(t.cs1.handle_join(&v1).unwrap());
    assert!(t.cs1.election_won() && t.cs1.contains_join(&v1) && !t.cs1.contains_join(&v2));
    assert!(t.cs1.handle_join(&v2).unwrap());
    let value_state = state(3, 2, &n1, &config(&["node1"]), &config(&["node2"]), 42);
    t.cs1.handle_client_value(&value_state).unwrap();
    assert_eq!(t.cs1.last_published_version(), 2);
    let v3 = t.cs3.handle_start_join(&n1, 3).unwrap();
    assert!(t.cs1.handle_join(&v3).unwrap());
    assert_eq!(t.cs1.last_published_version(), 2);
}

#[test]
fn client_value_refusals() {
    let initial = config(&["node1"]);
    // Not elected.
    let mut t = bootstrapped();
    let n1 = t.n1.clone();
    let s = state(0, 0, &n1, &initial, &initial, 42);
    assert!(message(t.cs1.handle_client_value(&s).unwrap_err()).contains("election not won"));
    // A value already in flight.
    let (mut t, _) = elected();
    t.cs1
        .handle_client_value(&state(3, 2, &n1, &initial, &initial, 42))
        .unwrap();
    assert!(
        message(
            t.cs1
                .handle_client_value(&state(3, 3, &n1, &initial, &initial, 42))
                .unwrap_err()
        )
        .contains("cannot start publishing next value before accepting previous one")
    );
    // Another term, or a version not newer.
    for (term, version, words) in [
        (4, 2, "does not match current term"),
        (1, 2, "does not match current term"),
        (3, 0, "lower or equal to last published version"),
    ] {
        let (mut t, _) = elected();
        let refused = t
            .cs1
            .handle_client_value(&state(term, version, &n1, &initial, &initial, 42))
            .unwrap_err();
        assert!(message(refused).contains(words), "{term} {version}");
    }
    // A new configuration the votes have no quorum of.
    let (mut t, _) = elected();
    let refused = t
        .cs1
        .handle_client_value(&state(3, 2, &n1, &initial, &config(&["node2"]), 42))
        .unwrap_err();
    assert!(
        message(refused)
            .contains("only allow reconfiguration if joinVotes have quorum for new config")
    );
}

/// Elected in term 3 with votes of node1 and node2, then accepted its own
/// reconfiguration to `{node2}`.
pub(crate) fn reconfiguring() -> Three {
    let mut t = bootstrapped();
    let n1 = t.n1.clone();
    let v1 = t.cs1.handle_start_join(&n1, 3).unwrap();
    let v2 = t.cs2.handle_start_join(&n1, 3).unwrap();
    t.cs1.handle_join(&v1).unwrap();
    t.cs1.handle_join(&v2).unwrap();
    let s = state(3, 2, &n1, &config(&["node1"]), &config(&["node2"]), 42);
    t.cs1.handle_client_value(&s).unwrap();
    t.cs1.handle_publish_request(s).unwrap();
    t
}

#[test]
fn one_reconfiguration_at_a_time() {
    let mut t = reconfiguring();
    let n1 = t.n1.clone();
    let other = state(3, 3, &n1, &config(&["node1"]), &config(&["node3"]), 42);
    assert!(
        message(t.cs1.handle_client_value(&other).unwrap_err())
            .contains("only allow reconfiguration while not already reconfiguring")
    );
    let same = state(3, 3, &n1, &config(&["node1"]), &config(&["node2"]), 42);
    t.cs1.handle_client_value(&same).unwrap();
}

#[test]
fn the_committed_configuration_never_changes_by_a_value() {
    let mut t = bootstrapped();
    let n1 = t.n1.clone();
    let v1 = t.cs1.handle_start_join(&n1, 3).unwrap();
    let v2 = t.cs2.handle_start_join(&n1, 3).unwrap();
    t.cs1.handle_join(&v1).unwrap();
    t.cs1.handle_join(&v2).unwrap();
    let both = config(&["node2"]);
    let refused = t
        .cs1
        .handle_client_value(&state(3, 2, &n1, &both, &both, 42))
        .unwrap_err();
    assert!(message(refused).contains("last committed configuration should not change"));
}

#[test]
fn vote_collection() {
    let mut votes = VoteCollection::new();
    assert!(votes.is_empty());
    assert!(!votes.add_vote(&node("ineligible", false)));
    assert!(votes.is_empty());
    let (n1, n2, n3) = (
        node("node1", true),
        node("node2", true),
        node("node3", true),
    );
    assert!(votes.add_vote(&n1));
    assert!(!votes.add_vote(&n1));
    assert!(votes.contains_vote_for(&n1) && !votes.contains_vote_for(&n2));
    votes.add_vote(&n2);
    assert!(votes.contains_vote_for(&n2) && !votes.contains_vote_for(&n3));
    assert!(votes.is_quorum(&config(&["node1", "node2"])));
    assert!(votes.is_quorum(&config(&["node1"])));
    assert!(!votes.is_quorum(&config(&["node3"])));
    assert!(!votes.is_quorum(&config(&["node1", "node3", "x", "y"])));
    assert!(!votes.is_quorum(&Set::default()));
}

#[test]
fn committing_changes_only_what_moves() {
    let n1 = node("node1", true);
    let same = config(&["node1"]);
    let mut s = state(3, 2, &n1, &same, &same, 1);
    s.metadata.cluster_uuid_committed = true;
    assert!(committed_form(&s).is_none());
    s.metadata.cluster_uuid = oss_stock_manager::persisted::UNKNOWN_CLUSTER_UUID.into();
    s.metadata.cluster_uuid_committed = false;
    assert!(committed_form(&s).is_none());
    s.metadata.coordination.last_accepted = config(&["node2"]);
    let committed = committed_form(&s).unwrap();
    assert_eq!(
        committed.metadata.coordination.last_committed,
        config(&["node2"])
    );
    assert!(!committed.metadata.cluster_uuid_committed);
}
