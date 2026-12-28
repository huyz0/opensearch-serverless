use oss_stock_cluster_state::{ClusterState, Set};
use oss_stock_coordination::wire::{
    ApplyCommitRequest, Join, PublishResponse, PublishWithJoinResponse,
};
use oss_stock_manager::caretaker::{Caretaker, Effect, Mode};
use oss_stock_manager::elected::elected_state;
use oss_stock_manager::election::ElectionScheduler;
use oss_stock_manager::gateway::{
    NO_CLUSTER_MANAGER_BLOCK_ID, STATE_NOT_RECOVERED_BLOCK_ID, has_global_block,
    prepare_initial_state, state_not_recovered_block, without_global_block,
};
use oss_stock_manager::{CoordinationState, DefaultElectionStrategy, InMemoryPersistedState};
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::TaskId;

use crate::caretaker_sim::{node, uuids};
use crate::support::{config, state};

type Plain = Caretaker<InMemoryPersistedState, DefaultElectionStrategy>;

/// A caretaker for `rust` with voters `ids`, at term 2 and version 5.
fn caretaker(ids: &[&str]) -> Plain {
    let rust = node("rust", true);
    let voters = config(ids);
    let mut s = state(2, 5, &rust, &voters, &voters, 5);
    for id in ids {
        s.nodes.nodes.insert((*id).to_owned(), node(id, true));
    }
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

fn vote(source: &DiscoveryNode, term: i64) -> Join {
    Join {
        source: source.clone(),
        target: node("rust", true),
        term,
        last_accepted_term: 2,
        last_accepted_version: 4,
    }
}

fn drain(caretaker: &mut Plain) -> Vec<Effect> {
    std::iter::from_fn(|| caretaker.poll()).collect()
}

#[test]
fn a_vote_in_a_newer_term_moves_this_node_there_and_counts() {
    let mut caretaker = caretaker(&["rust", "j1", "j2"]);
    // j1 votes in term 5 before any start-join reached this node.
    caretaker
        .join(&vote(&node("j1", true), 5))
        .expect("counted");
    assert_eq!(caretaker.coordination().current_term(), 5);
    assert_eq!(
        caretaker.mode(),
        &Mode::Leader,
        "its own vote and j1's: two of three"
    );
    // A vote after winning is counted quietly, and a bad one ignored.
    caretaker.join(&vote(&node("j2", true), 5)).expect("quiet");
    caretaker
        .join(&vote(&node("j2", true), 4))
        .expect("ignored");
    assert!(
        caretaker
            .coordination()
            .join_votes()
            .contains_vote_for(&node("j2", true))
    );
}

#[test]
fn a_vote_riding_on_a_publish_answer_is_counted() {
    let mut caretaker = caretaker(&["rust", "j1", "j2"]);
    caretaker.join(&vote(&node("j1", true), 3)).expect("won");
    let published = drain(&mut caretaker)
        .into_iter()
        .find_map(|e| match e {
            Effect::Publish { state, .. } => Some(state),
            _ => None,
        })
        .expect("published");
    let accepted = PublishResponse {
        term: 3,
        version: published.version,
    };
    caretaker
        .publish_response(
            &node("j2", true),
            PublishWithJoinResponse {
                publish: accepted,
                join: Some(vote(&node("j2", true), 3)),
            },
        )
        .expect("committed");
    let effects = drain(&mut caretaker);
    assert!(effects.iter().any(|e| matches!(e, Effect::Commit { .. })));
    // Counted in term 3, then the hand-over moved this node to term 4.
    assert_eq!(caretaker.coordination().current_term(), 4);
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Abdicated { term: 4, .. }))
    );
    // A late answer after the hand-over changes nothing.
    caretaker
        .publish_response(
            &node("j1", true),
            PublishWithJoinResponse {
                publish: accepted,
                join: None,
            },
        )
        .expect("ignored");
    assert!(drain(&mut caretaker).is_empty());
}

#[test]
fn a_publication_of_a_newer_term_votes_follows_and_commits() {
    let mut caretaker = caretaker(&["rust", "j1"]);
    let j1 = node("j1", true);
    let voters = config(&["rust", "j1"]);
    let next = state(7, 9, &j1, &voters, &voters, 9);
    let answer = caretaker.publish_request(&j1, next).expect("accepted");
    assert_eq!(
        answer.publish,
        PublishResponse {
            term: 7,
            version: 9
        }
    );
    assert_eq!(answer.join.map(|j| j.term), Some(7));
    assert_eq!(caretaker.mode(), &Mode::Follower(Box::new(j1.clone())));
    assert_eq!(
        caretaker.accepted(),
        PublishResponse {
            term: 7,
            version: 9
        }
    );
    caretaker
        .apply_commit(&ApplyCommitRequest {
            parent: TaskId::EMPTY,
            source: j1,
            term: 7,
            version: 9,
        })
        .expect("committed");
    caretaker.leader_failed();
    assert_eq!(caretaker.mode(), &Mode::Candidate);
    caretaker.leader_failed();
    assert_eq!(
        caretaker.mode(),
        &Mode::Candidate,
        "only a follower fails over"
    );
}

#[test]
fn a_pre_vote_answer_without_a_round_is_dropped() {
    let mut caretaker = caretaker(&["rust", "j1"]);
    let own = caretaker.pre_vote_response();
    caretaker
        .pre_vote_answer(&node("j1", true), own)
        .expect("no round");
    assert!(caretaker.poll().is_none());
    // Only manager-eligible others are asked.
    caretaker.discovered(vec![
        node("rust", true),
        node("d1", false),
        node("j1", true),
    ]);
    caretaker.election_due().expect("no write fails");
    let asked: Vec<String> = drain(&mut caretaker)
        .into_iter()
        .filter_map(|e| match e {
            Effect::PreVote { to, .. } => Some(to.id),
            _ => None,
        })
        .collect();
    assert_eq!(asked, vec!["j1".to_owned()]);
}

#[test]
fn the_elected_state_adds_the_local_node_and_drops_the_no_manager_block() {
    let rust = node("rust", true);
    let voters = config(&["rust"]);
    let mut last: ClusterState = state(2, 5, &node("other", true), &voters, &voters, 5);
    let mut blocks = vec![state_not_recovered_block()];
    blocks.push(oss_stock_cluster_state::blocks::ClusterBlock {
        id: NO_CLUSTER_MANAGER_BLOCK_ID,
        ..state_not_recovered_block()
    });
    last.blocks.global = Set::from_vec(blocks);
    let elected = elected_state(&last, &rust, 3, &[], "u".into());
    assert!(elected.state.nodes.nodes.contains_key("rust"));
    assert!(!has_global_block(
        &elected.state,
        NO_CLUSTER_MANAGER_BLOCK_ID
    ));
    assert!(has_global_block(
        &elected.state,
        STATE_NOT_RECOVERED_BLOCK_ID
    ));
    assert_eq!(elected.state.metadata.version, 1);

    // Preparing twice adds the block once; removing an absent block changes nothing.
    let prepared = prepare_initial_state(elected.state.clone(), &rust);
    assert_eq!(prepared.blocks.global.len(), 1);
    assert_eq!(prepared.nodes.nodes.len(), 1);
    let unchanged = without_global_block(prepared.clone(), 99);
    assert_eq!(unchanged.blocks, prepared.blocks);
}

#[test]
fn later_attempts_wait_the_election_duration() {
    let scheduler = ElectionScheduler::new(Default::default());
    assert_eq!(scheduler.after_attempt().as_millis(), 500);
}
