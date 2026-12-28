//! `PreVoteCollectorTests` at 3.10.0: the answer an eligible node gives,
//! and a candidate's round.

use oss_stock_cluster_state::ClusterState;
use oss_stock_coordination::wire::RejectionKind;
use oss_stock_manager::{
    DefaultElectionStrategy, PreVoteAnswerer, PreVoteRequest, PreVoteResponse, PreVotingRound,
    RoundStep,
};
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::TaskId;

use crate::support::{config, node, state};

const OWN: PreVoteResponse = PreVoteResponse {
    current_term: 5,
    last_accepted_term: 3,
    last_accepted_version: 10,
};

fn request(from: &DiscoveryNode) -> PreVoteRequest {
    PreVoteRequest {
        parent: TaskId::EMPTY,
        source: from.clone(),
        current_term: 9,
    }
}

#[test]
fn answers_while_a_candidate() {
    let mut answerer = PreVoteAnswerer::default();
    answerer.update(OWN, None);
    assert_eq!(answerer.answer(&request(&node("other", true))), Ok(OWN));
}

#[test]
fn refuses_others_while_following_a_leader_but_answers_the_leader() {
    let leader = node("leader", true);
    let mut answerer = PreVoteAnswerer::default();
    answerer.update(OWN, Some(leader.clone()));
    let refused = answerer.answer(&request(&node("other", true))).unwrap_err();
    assert_eq!(refused.kind, RejectionKind::CoordinationState);
    assert!(
        refused
            .message
            .starts_with("rejecting PreVoteRequest{sourceNode={other}{other-eph}")
    );
    assert!(
        refused
            .message
            .ends_with(", currentTerm=9} as there is already a leader")
    );
    assert_eq!(answerer.answer(&request(&leader)), Ok(OWN));
}

/// A candidate `local` over a state of term 3, version 10, configuration
/// `voters`.
fn round(local: &DiscoveryNode, voters: &[&str]) -> (PreVotingRound, ClusterState) {
    let c = config(voters);
    let s = state(3, 10, local, &c, &c, 1);
    (PreVotingRound::new(local.clone(), &s, OWN), s)
}

#[test]
fn the_only_node_starts_an_election_on_its_own_answer() {
    let local = node("local", true);
    let (mut r, _) = round(&local, &["local"]);
    assert_eq!(r.request().current_term, 5);
    assert_eq!(
        r.handle(&local, OWN, &DefaultElectionStrategy),
        RoundStep::StartElection
    );
    assert_eq!(
        r.handle(&local, OWN, &DefaultElectionStrategy),
        RoundStep::AlreadyStarted
    );
}

#[test]
fn another_node_can_be_the_quorum_and_silence_is_none() {
    let (local, other) = (node("local", true), node("other", true));
    let (mut r, _) = round(&local, &["other"]);
    assert_eq!(
        r.handle(&local, OWN, &DefaultElectionStrategy),
        RoundStep::NoQuorum
    );
    assert_eq!(
        r.handle(&other, OWN, &DefaultElectionStrategy),
        RoundStep::StartElection
    );
}

#[test]
fn fresher_answers_are_ignored_older_terms_count() {
    let (local, other) = (node("local", true), node("other", true));
    let strategy = DefaultElectionStrategy;
    for fresher in [
        PreVoteResponse {
            current_term: 5,
            last_accepted_term: 4,
            last_accepted_version: 0,
        },
        PreVoteResponse {
            current_term: 5,
            last_accepted_term: 3,
            last_accepted_version: 11,
        },
    ] {
        let (mut r, _) = round(&local, &["other"]);
        assert_eq!(r.handle(&other, fresher, &strategy), RoundStep::Fresher);
    }
    let (mut r, _) = round(&local, &["other"]);
    let older = PreVoteResponse {
        current_term: 5,
        last_accepted_term: 2,
        last_accepted_version: 99,
    };
    assert_eq!(r.handle(&other, older, &strategy), RoundStep::StartElection);
}

#[test]
fn a_closed_round_starts_nothing() {
    let local = node("local", true);
    let (mut r, _) = round(&local, &["local"]);
    r.close();
    assert_eq!(
        r.handle(&local, OWN, &DefaultElectionStrategy),
        RoundStep::Closed
    );
}

#[test]
fn an_ineligible_answer_never_makes_a_quorum() {
    let (local, data) = (node("local", true), node("data", false));
    let (mut r, _) = round(&local, &["local", "data", "x"]);
    assert_eq!(
        r.handle(&data, OWN, &DefaultElectionStrategy),
        RoundStep::NoQuorum
    );
    assert_eq!(
        r.handle(&local, OWN, &DefaultElectionStrategy),
        RoundStep::NoQuorum
    );
}
