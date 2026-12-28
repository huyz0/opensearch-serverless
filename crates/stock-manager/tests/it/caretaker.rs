use oss_stock_coordination::wire::Join;
use oss_stock_manager::caretaker::{Caretaker, Effect, Mode};
use oss_stock_manager::gateway::{
    STATE_NOT_RECOVERED_BLOCK_ID, has_global_block, prepare_initial_state,
};
use oss_stock_manager::state::term_of;
use oss_stock_manager::{
    CoordinationState, DefaultElectionStrategy, InMemoryPersistedState, PreVoteResponse,
};

use crate::caretaker_sim::{Cluster, node, uuids};
use crate::support::{config, state, value};

#[test]
fn a_fresher_rust_voter_stalls_java_elections_until_it_takes_care() {
    // Two voters of three: the Java ones are behind the Rust one.
    let mut cluster = Cluster::new(&["j1", "j2"], 5, 4);
    cluster.java_stands("j1");
    cluster.run();
    // j1 still wins with j2's vote: two of three. The fresher vote alone is refused.
    assert_eq!(cluster.refused_joins, 1, "the fresher Rust join is refused");

    // With j2 gone, j1 can never win: the Rust vote is refused.
    let mut stalled = Cluster::new(&["j1", "j2"], 5, 4);
    stalled.java.remove(1);
    stalled.java_stands("j1");
    stalled.run();
    assert!(stalled.leaders().is_empty());
    assert_eq!(stalled.refused_joins, 1);
}

#[test]
fn the_caretaker_publishes_then_hands_the_role_to_a_java_node() {
    // Only j1 is up besides the Rust voter: two of three.
    let mut cluster = Cluster::new(&["j1"], 5, 4);
    cluster.rust.election_due().expect("no write fails");
    cluster.run();

    assert_eq!(
        cluster.leaders(),
        vec!["j1".to_owned()],
        "the Java node leads"
    );
    assert_eq!(cluster.refused_joins, 0, "no vote is refused after care");
    let j1 = &cluster.java[0];
    // The Rust state reached j1 in the caretaker's term, then j1's own term.
    assert_eq!(value(j1.state.last_accepted()), 5);
    assert!(j1.state.current_term() >= 4, "two terms past the start");
    assert_eq!(
        cluster.rust.mode(),
        &Mode::Follower(Box::new(node("j1", true))),
        "the caretaker follows the new manager"
    );
    assert!(!cluster.rust.standing_held());
    assert!(cluster.effects.iter().any(|e| matches!(
        e,
        Effect::Abdicated { to, .. } if to.id == "j1"
    )));
    assert_eq!(
        cluster
            .rust
            .coordination()
            .last_accepted()
            .nodes
            .cluster_manager
            .as_deref(),
        Some("j1")
    );
}

#[test]
fn the_published_state_is_the_elected_one() {
    let mut cluster = Cluster::new(&["j1"], 5, 4);
    cluster.rust.election_due().expect("no write fails");
    cluster.run();
    let published = cluster
        .effects
        .iter()
        .find_map(|e| match e {
            Effect::Publish { state, .. } => Some(state.clone()),
            _ => None,
        })
        .expect("a publication");
    assert_eq!(published.version, 6);
    assert_eq!(published.state_uuid, "caretaker-1");
    assert_eq!(published.nodes.cluster_manager.as_deref(), Some("rust"));
    assert_eq!(term_of(&published), 3);
    assert_eq!(value(&published), 5);
}

#[test]
fn after_a_restart_the_published_state_says_it_is_not_recovered() {
    let mut cluster = Cluster::new(&["j1"], 5, 4);
    // A restart keeps metadata only: the Rust node starts as the gateway prepares it.
    let rust_node = cluster.rust_node();
    let voters = config(&["rust", "j1"]);
    let mut kept = state(2, 5, &rust_node, &voters, &voters, 5);
    kept.nodes.nodes = oss_stock_cluster_state::Map::new();
    let prepared = prepare_initial_state(kept, &rust_node);
    cluster.rust = Caretaker::new(
        CoordinationState::new(
            rust_node.clone(),
            InMemoryPersistedState::new(2, prepared),
            DefaultElectionStrategy,
        ),
        rust_node,
        uuids(),
    );
    cluster.rust.discovered(vec![node("j1", true)]);
    cluster.rust.election_due().expect("no write fails");
    cluster.run();
    let published = cluster
        .effects
        .iter()
        .find_map(|e| match e {
            Effect::Publish { state, to } => Some((state.clone(), to.clone())),
            _ => None,
        })
        .expect("a publication");
    assert!(has_global_block(&published.0, STATE_NOT_RECOVERED_BLOCK_ID));
    assert_eq!(
        published.1,
        vec![node("j1", true)],
        "the joiner is added and published to"
    );
    assert_eq!(cluster.leaders(), vec!["j1".to_owned()]);
}

#[test]
fn a_node_outside_the_voting_configuration_never_stands() {
    let mut cluster = Cluster::new(&["j1", "j2"], 5, 4);
    let outsider = node("rust", true);
    let voters = config(&["j1", "j2"]);
    let s = state(2, 5, &outsider, &voters, &voters, 5);
    cluster.rust = Caretaker::new(
        CoordinationState::new(
            outsider.clone(),
            InMemoryPersistedState::new(2, s),
            DefaultElectionStrategy,
        ),
        outsider,
        uuids(),
    );
    cluster.rust.election_due().expect("no write fails");
    assert!(cluster.rust.poll().is_none());
}

#[test]
fn with_no_java_manager_eligible_node_the_caretaker_stays() {
    let rust_node = node("rust", true);
    let voters = config(&["rust"]);
    let mut s = state(2, 5, &rust_node, &voters, &voters, 5);
    s.nodes.nodes.insert("d1".into(), node("d1", false));
    let mut caretaker = Caretaker::new(
        CoordinationState::new(
            rust_node.clone(),
            InMemoryPersistedState::new(2, s),
            DefaultElectionStrategy,
        ),
        rust_node,
        uuids(),
    );
    caretaker.election_due().expect("no write fails");
    let mut effects = Vec::new();
    while let Some(effect) = caretaker.poll() {
        effects.push(effect);
    }
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::NoAbdicationTarget))
    );
    assert!(effects.iter().any(|e| matches!(e, Effect::Commit { .. })));
    assert_eq!(caretaker.mode(), &Mode::Leader);
    assert!(!caretaker.standing_held());
}

#[test]
fn a_conflicting_joiner_is_left_out_and_reported() {
    let rust_node = node("rust", true);
    let voters = config(&["rust", "j1"]);
    let mut s = state(2, 5, &rust_node, &voters, &voters, 5);
    s.nodes.nodes.insert("j1".into(), node("j1", true));
    let mut caretaker = Caretaker::new(
        CoordinationState::new(
            rust_node.clone(),
            InMemoryPersistedState::new(2, s),
            DefaultElectionStrategy,
        ),
        rust_node.clone(),
        uuids(),
    );
    // j1 restarted: same id, a new ephemeral id; it votes in term 3.
    let mut restarted = crate::support::node_with_ephemeral("j1", "j1-new", true);
    restarted.address = node("j1", true).address;
    caretaker.discovered(vec![restarted.clone()]);
    caretaker.election_due().expect("no write fails");
    caretaker
        .pre_vote_answer(
            &restarted,
            PreVoteResponse {
                current_term: 2,
                last_accepted_term: 2,
                last_accepted_version: 4,
            },
        )
        .expect("no write fails");
    caretaker
        .join(&Join {
            source: restarted.clone(),
            target: rust_node,
            term: 3,
            last_accepted_term: 2,
            last_accepted_version: 4,
        })
        .expect("a vote");
    let mut conflicts = None;
    let mut published = None;
    while let Some(effect) = caretaker.poll() {
        match effect {
            Effect::ConflictingJoiners(nodes) => conflicts = Some(nodes),
            Effect::Publish { state, .. } => published = Some(state),
            _ => {}
        }
    }
    assert_eq!(conflicts, Some(vec![restarted]));
    let published = published.expect("published");
    assert_eq!(published.nodes.nodes.get("j1"), Some(&node("j1", true)));
}

#[test]
fn a_held_caretaker_stands_again_only_when_released() {
    let rust_node = node("rust", true);
    let voters = config(&["rust", "j1", "j2"]);
    let mut s = state(2, 5, &rust_node, &voters, &voters, 5);
    s.nodes.nodes.insert("j1".into(), node("j1", true));
    let mut cluster = Cluster::new(&["j1"], 5, 4);
    cluster.rust = Caretaker::new(
        CoordinationState::new(
            rust_node.clone(),
            InMemoryPersistedState::new(2, s),
            DefaultElectionStrategy,
        ),
        rust_node,
        uuids(),
    );
    cluster.rust.discovered(vec![node("j1", true)]);
    cluster.rust.election_due().expect("no write fails");
    // j1 never hears of its election: the bus is dropped at the abdication.
    cluster.drain_rust();
    while let Some(message) = cluster.bus.pop_front() {
        cluster.deliver(message);
        cluster.drain_rust();
        if cluster.rust.standing_held() {
            cluster.bus.clear();
        }
    }
    assert!(cluster.rust.standing_held(), "abdicated, no manager yet");
    cluster.rust.election_due().expect("no write fails");
    assert!(cluster.rust.poll().is_none(), "held");
    cluster.rust.release_standing();
    cluster.rust.election_due().expect("no write fails");
    assert!(matches!(cluster.rust.poll(), Some(Effect::PreVote { .. })));
}

#[test]
fn the_host_gets_the_last_vote_and_the_state_back() {
    let mut cluster = Cluster::new(&["j1"], 5, 4);
    assert!(
        cluster.rust.last_join().is_none(),
        "no vote before standing"
    );
    cluster.rust.election_due().expect("no write fails");
    cluster.run();
    let vote = cluster.rust.last_join().cloned().expect("a vote for j1");
    assert_eq!(vote.target.id, "j1", "the hand-over vote is the last");
    let term = cluster.rust.coordination().current_term();
    assert_eq!(vote.term, term);
    let coordination = cluster.rust.into_coordination();
    assert_eq!(coordination.current_term(), term);
    assert_eq!(value(coordination.last_accepted()), 5);
}
