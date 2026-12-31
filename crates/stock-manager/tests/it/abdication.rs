use std::cell::RefCell;

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::Set;
use oss_stock_cluster_state::metadata::coordination::VotingConfigExclusion;
use oss_stock_manager::abdication::{
    CARETAKER_ATTRIBUTE, LEADER_ATTRIBUTE, abdication_candidates, may_win_election,
};
use oss_stock_manager::caretaker::Caretaker;
use oss_stock_manager::{
    CoordinationState, DefaultElectionStrategy, ElectionStrategy, InMemoryPersistedState,
    LocalTerms, PreVoteRequest, VoteCollection,
};
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::TaskId;

use crate::caretaker_admit::{stayed, won};
use crate::caretaker_sim::{node, uuids};
use crate::support::{config, state};

fn excluding(mut s: ClusterState, ids: &[&str]) -> ClusterState {
    s.metadata.coordination.exclusions = Set::from_vec(
        ids.iter()
            .map(|id| VotingConfigExclusion {
                node_id: (*id).to_owned(),
                node_name: String::new(),
            })
            .collect(),
    );
    s
}

fn with(mut n: DiscoveryNode, attribute: (&str, &str)) -> DiscoveryNode {
    n.attributes
        .push((attribute.0.to_owned(), attribute.1.to_owned()));
    n
}

fn ids(nodes: &[&DiscoveryNode]) -> Vec<String> {
    nodes.iter().map(|n| n.id.clone()).collect()
}

#[test]
fn a_node_may_win_unless_excluded_and_outside_both_configurations() {
    let local = node("rust", true);
    let s = excluding(
        state(2, 5, &local, &config(&["a", "b"]), &config(&["a", "c"]), 5),
        &["a", "b", "c", "e"],
    );
    for (id, may) in [
        ("a", true),
        ("b", true),
        ("c", true),
        ("e", false),
        ("f", true),
    ] {
        assert_eq!(may_win_election(&s, &node(id, true)), may, "{id}");
    }
}

#[test]
fn candidates_are_eligible_java_peers_with_a_next_term_quorum() {
    let local = node("rust", true);
    let voters = config(&["a", "b", "x"]);
    let s = excluding(state(2, 5, &local, &voters, &voters, 5), &["e"]);
    let completed = [
        local.clone(),
        node("a", true),
        node("d", false),
        with(node("c", true), CARETAKER_ATTRIBUTE),
        with(node("l", true), LEADER_ATTRIBUTE),
        node("e", true),
        node("b", true),
        node("f", true),
    ];
    let found = abdication_candidates(&s, &completed, &local, &DefaultElectionStrategy);
    assert_eq!(ids(&found), ["a", "b", "f"]);
}

#[test]
fn no_candidate_without_a_quorum_of_completed_voters() {
    let local = node("rust", true);
    let voters = config(&["a", "b", "x"]);
    let s = state(2, 5, &local, &voters, &voters, 5);
    let completed = [local.clone(), node("a", true), node("f", true)];
    assert!(abdication_candidates(&s, &completed, &local, &DefaultElectionStrategy).is_empty());
}

#[test]
fn a_joint_configuration_needs_a_quorum_in_both() {
    let local = node("rust", true);
    let s = state(
        2,
        5,
        &local,
        &config(&["a", "b", "x"]),
        &config(&["a", "y", "z"]),
        5,
    );
    let completed = [local.clone(), node("a", true), node("b", true)];
    assert!(abdication_candidates(&s, &completed, &local, &DefaultElectionStrategy).is_empty());
    let completed = [
        local.clone(),
        node("a", true),
        node("b", true),
        node("y", true),
    ];
    let found = abdication_candidates(&s, &completed, &local, &DefaultElectionStrategy);
    assert_eq!(ids(&found), ["a", "b", "y"]);
}

#[test]
fn the_local_node_is_never_a_candidate() {
    let local = node("a", true);
    let voters = config(&["a"]);
    let s = state(2, 5, &local, &voters, &voters, 5);
    let completed = [local.clone()];
    assert!(abdication_candidates(&s, &completed, &local, &DefaultElectionStrategy).is_empty());
}

#[test]
fn a_settled_caretaker_hands_over_its_term_and_vote() {
    let mut keeper = stayed(&[]);
    keeper.discovered(vec![node("j1", true), node("d1", false)]);
    assert!(keeper.can_hand_over());
    let term = keeper.coordination().current_term();
    let accepted = keeper.coordination().last_accepted().version;
    let Ok(handover) = keeper.hand_over() else {
        panic!("a settled leader hands over");
    };
    assert_eq!(handover.coordination.current_term(), term);
    assert_eq!(handover.coordination.last_accepted().version, accepted);
    assert_eq!(handover.max_term_seen, term);
    let join = handover.last_join.expect("it voted for itself");
    assert_eq!((join.target.id.as_str(), join.term), ("rust", term));
    let found: Vec<_> = handover.discovered.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(found, ["j1"]);
}

#[test]
fn a_caretaker_mid_publication_or_not_leading_keeps_its_state() {
    let mut keeper = stayed(&[]);
    assert!(keeper.admit(&node("j1", true)).expect("no write fails"));
    assert!(!keeper.can_hand_over());
    let Err(keeper) = keeper.hand_over() else {
        panic!("a publication is out");
    };
    assert!(keeper.coordination().current_term() > 0);

    let rust_node = node("rust", true);
    let voters = config(&["rust"]);
    let fresh = Caretaker::new(
        CoordinationState::new(
            rust_node.clone(),
            InMemoryPersistedState::new(2, state(2, 5, &rust_node, &voters, &voters, 5)),
            DefaultElectionStrategy,
        ),
        rust_node,
        uuids(),
    );
    assert!(!fresh.can_hand_over());
    assert!(fresh.hand_over().is_err());
}

#[test]
fn a_caretaker_with_effects_to_poll_or_a_later_term_seen_keeps_its_state() {
    let keeper = won(&[]);
    assert!(!keeper.can_hand_over(), "its effects are not polled");

    let mut keeper = stayed(&[]);
    let term = keeper.coordination().current_term();
    let request = PreVoteRequest {
        parent: TaskId::EMPTY,
        source: node("j1", true),
        current_term: term + 1,
    };
    let _ = keeper.pre_vote_request(&request);
    assert!(!keeper.can_hand_over(), "a later term was seen");
    assert!(keeper.hand_over().is_err());
}

#[test]
fn an_excluded_java_joiner_outside_the_configurations_is_not_admitted() {
    let keeper = stayed(&[]);
    assert!(keeper.admits(&node("j1", true)));
    let rust_node = node("rust", true);
    let voters = config(&["rust"]);
    let s = excluding(state(2, 5, &rust_node, &voters, &voters, 5), &["j1"]);
    let mut keeper = Caretaker::new(
        CoordinationState::new(
            rust_node.clone(),
            InMemoryPersistedState::new(2, s),
            DefaultElectionStrategy,
        ),
        rust_node,
        uuids(),
    );
    keeper.election_due().expect("no write fails");
    while keeper.poll().is_some() {}
    assert!(!keeper.admits(&node("j1", true)));
    assert!(keeper.admits(&node("j2", true)));
}

/// A strategy that records the terms and votes it is asked about.
#[derive(Default)]
struct Recording(RefCell<Vec<(String, LocalTerms, Vec<String>)>>);

impl ElectionStrategy for Recording {
    fn satisfies_additional_constraints(
        &self,
        local: &DiscoveryNode,
        terms: LocalTerms,
        _last_committed: &Set<String>,
        _last_accepted: &Set<String>,
        votes: &VoteCollection,
    ) -> bool {
        let mut voters: Vec<_> = votes.nodes().iter().map(|n| n.id.clone()).collect();
        voters.sort_unstable();
        for join in votes.joins() {
            assert_eq!(
                (join.target.id.as_str(), join.term, join.last_accepted_term),
                (local.id.as_str(), terms.current_term, terms.accepted_term)
            );
            assert_eq!(join.last_accepted_version, terms.accepted_version);
        }
        self.0.borrow_mut().push((local.id.clone(), terms, voters));
        true
    }
}

#[test]
fn the_next_terms_votes_come_from_every_completed_node() {
    let local = node("rust", true);
    let voters = config(&["a", "b", "x"]);
    let s = state(4, 9, &local, &voters, &voters, 5);
    let completed = [local.clone(), node("a", true), node("b", true)];
    let strategy = Recording::default();
    let found = abdication_candidates(&s, &completed, &local, &strategy);
    assert_eq!(ids(&found), ["a", "b"]);
    let asked = strategy.0.into_inner();
    let expected = LocalTerms {
        current_term: 5,
        accepted_term: 4,
        accepted_version: 9,
    };
    assert_eq!(asked.len(), 2);
    for ((candidate, terms, votes), id) in asked.iter().zip(["a", "b"]) {
        assert_eq!(candidate, id);
        assert_eq!(terms, &expected);
        assert_eq!(votes, &["a", "b", "rust"]);
    }
}
