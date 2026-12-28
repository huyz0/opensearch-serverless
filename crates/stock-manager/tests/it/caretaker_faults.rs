use oss_stock_coordination::wire::{Join, StartJoinRequest};
use oss_stock_manager::caretaker::{Caretaker, Effect, Mode};
use oss_stock_manager::state::CoordinationError;
use oss_stock_manager::{
    CoordinationState, DefaultElectionStrategy, InMemoryPersistedState, PreVoteRequest,
};
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::TaskId;

use crate::caretaker_sim::{Cluster, node, uuids};
use crate::support::{config, state};

type Plain = Caretaker<InMemoryPersistedState, DefaultElectionStrategy>;

/// A caretaker for `rust` with voters `voters`, its state naming only
/// itself, at term 2 and version 5.
fn alone(voters: &[&str]) -> Plain {
    let rust = node("rust", true);
    let voting = config(voters);
    let s = state(2, 5, &rust, &voting, &voting, 5);
    Caretaker::new(
        CoordinationState::new(
            rust.clone(),
            InMemoryPersistedState::new(2, s),
            DefaultElectionStrategy,
        ),
        rust,
        uuids(),
    )
}

fn vote(source: &str, term: i64) -> Join {
    Join {
        source: node(source, true),
        target: node("rust", true),
        term,
        last_accepted_term: 2,
        last_accepted_version: 4,
    }
}

fn drain(caretaker: &mut Plain) -> Vec<Effect> {
    std::iter::from_fn(|| caretaker.poll()).collect()
}

fn rejection(error: CoordinationError) -> String {
    match error {
        CoordinationError::Rejected(rejection) => format!("{rejection:?}"),
        CoordinationError::Persist(error) => panic!("a write failed: {}", error.message),
    }
}

#[test]
fn the_role_goes_to_a_node_that_accepted_not_the_first_voter() {
    // "ja" comes first in the state but is down; "jb" accepts.
    let mut cluster = Cluster::new(&["ja", "jb"], 5, 4);
    cluster.java.remove(0);
    cluster.rust.election_due().expect("no write fails");
    cluster.run();
    assert!(cluster.effects.iter().any(|e| matches!(
        e,
        Effect::Abdicated { to, .. } if to.id == "jb"
    )));
    assert_eq!(cluster.leaders(), vec!["jb".to_owned()]);
}

#[test]
fn a_failed_publication_lets_it_stand_again() {
    let mut caretaker = alone(&["rust", "j1"]);
    caretaker.join(&vote("j1", 3)).expect("won");
    assert_eq!(caretaker.mode(), &Mode::Leader);
    drain(&mut caretaker);
    caretaker.publication_failed();
    assert_eq!(caretaker.mode(), &Mode::Candidate);
    caretaker.discovered(vec![node("j1", true)]);
    caretaker.election_due().expect("no write fails");
    assert!(matches!(caretaker.poll(), Some(Effect::PreVote { .. })));
    // Nothing to fail while a candidate.
    caretaker.publication_failed();
    assert_eq!(caretaker.mode(), &Mode::Candidate);
}

#[test]
fn joiners_of_an_earlier_term_are_not_published() {
    let mut caretaker = alone(&["rust", "j1", "j2", "j3", "j4"]);
    caretaker.join(&vote("j1", 3)).expect("counted");
    assert_eq!(caretaker.mode(), &Mode::Candidate, "two of five");
    caretaker.join(&vote("j2", 4)).expect("counted");
    caretaker.join(&vote("j3", 4)).expect("won");
    let published = drain(&mut caretaker)
        .into_iter()
        .find_map(|e| match e {
            Effect::Publish { state, .. } => Some(state),
            _ => None,
        })
        .expect("published");
    let mut ids: Vec<&String> = published.nodes.nodes.keys().collect();
    ids.sort();
    assert_eq!(ids, vec!["j2", "j3", "rust"]);
}

#[test]
fn follower_checks_follow_the_java_rules() {
    let mut caretaker = alone(&["rust", "j1"]);
    let j1 = node("j1", true);
    // A newer term: joined, and nothing of it accepted yet, so followed.
    caretaker.follower_check(&j1, 4).expect("followed");
    assert_eq!(caretaker.mode(), &Mode::Follower(Box::new(j1.clone())));
    assert_eq!(caretaker.coordination().current_term(), 4);
    // An older term is refused with the Java's words.
    let error = rejection(caretaker.follower_check(&j1, 3).expect_err("older"));
    assert!(
        error.contains("current term is [4], rejecting FollowerCheckRequest{term=3"),
        "{error}"
    );
    // A candidate that accepted a state of this term refuses a check.
    let mut leader = alone(&["rust"]);
    leader.election_due().expect("won alone");
    drain(&mut leader);
    leader.release_standing();
    let term = leader.coordination().current_term();
    let error = rejection(leader.follower_check(&j1, term).expect_err("faulty"));
    assert!(
        error.contains("received check from faulty cluster-manager"),
        "{error}"
    );
}

#[test]
fn pre_votes_are_answered_by_mode_and_raise_the_term_seen() {
    let mut caretaker = alone(&["rust", "j1"]);
    let request = |source: &str, term: i64| PreVoteRequest {
        parent: TaskId::EMPTY,
        source: node(source, true),
        current_term: term,
    };
    let answer = caretaker
        .pre_vote_request(&request("j1", 9))
        .expect("a candidate answers");
    assert_eq!(answer.current_term, 2);
    // The next election starts above the term seen.
    caretaker.discovered(vec![node("j1", true)]);
    caretaker.election_due().expect("no write fails");
    let answer = drain(&mut caretaker);
    assert!(matches!(answer.first(), Some(Effect::PreVote { .. })));
    let own = caretaker.pre_vote_response();
    caretaker
        .pre_vote_answer(&node("j1", true), own)
        .expect("no write fails");
    let start = drain(&mut caretaker).into_iter().find_map(|e| match e {
        Effect::StartJoin { request, .. } => Some(request.term),
        _ => None,
    });
    assert_eq!(start, Some(10));
    // A follower answers its leader only.
    let j1 = node("j1", true);
    caretaker.follower_check(&j1, 11).expect("followed");
    assert!(caretaker.pre_vote_request(&request("j1", 11)).is_ok());
    assert!(caretaker.pre_vote_request(&request("j2", 11)).is_err());
}

#[test]
fn a_state_of_another_committed_cluster_is_refused() {
    let rust = node("rust", true);
    let voting = config(&["rust", "j1"]);
    let mut s = state(2, 5, &rust, &voting, &voting, 5);
    s.metadata.cluster_uuid_committed = true;
    let mut caretaker: Plain = Caretaker::new(
        CoordinationState::new(
            rust.clone(),
            InMemoryPersistedState::new(2, s),
            DefaultElectionStrategy,
        ),
        rust,
        uuids(),
    );
    let j1 = node("j1", true);
    let mut other = state(3, 6, &j1, &voting, &voting, 6);
    other.metadata.cluster_uuid = "another".into();
    let error = rejection(caretaker.publish_request(&j1, other).expect_err("refused"));
    assert!(
        error
            .contains("with a different cluster uuid another than local cluster uuid cluster-uuid"),
        "{error}"
    );
    assert_eq!(caretaker.coordination().current_term(), 2, "nothing moved");
}

#[test]
fn a_lost_vote_rides_on_the_publish_answer() {
    let mut caretaker = alone(&["rust", "j1"]);
    let j1 = node("j1", true);
    caretaker
        .start_join(&StartJoinRequest {
            parent: TaskId::EMPTY,
            source: j1.clone(),
            term: 5,
        })
        .expect("voted");
    // The vote's join request is lost; j1 wins with others and publishes.
    drain(&mut caretaker);
    let voting = config(&["rust", "j1"]);
    let answer = caretaker
        .publish_request(&j1, state(5, 6, &j1, &voting, &voting, 6))
        .expect("accepted");
    assert_eq!(
        answer.join.map(|j| (j.term, j.target.id)),
        Some((5, "j1".to_owned()))
    );
    // To another publisher of the term, no vote.
    let j2: DiscoveryNode = node("j2", true);
    let answer = caretaker
        .publish_request(&j2, state(5, 7, &j2, &voting, &voting, 7))
        .expect("accepted");
    assert!(answer.join.is_none());
}
