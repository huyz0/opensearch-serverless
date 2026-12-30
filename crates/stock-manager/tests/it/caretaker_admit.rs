use oss_stock_coordination::wire::{PublishResponse, PublishWithJoinResponse};
use oss_stock_manager::abdication::{CARETAKER_ATTRIBUTE, LEADER_ATTRIBUTE};
use oss_stock_manager::caretaker::{Caretaker, Effect, Mode};
use oss_stock_manager::{CoordinationState, DefaultElectionStrategy, InMemoryPersistedState};
use oss_transport::node::DiscoveryNode;

use crate::caretaker_sim::{node, uuids};
use crate::support::{config, node_with_ephemeral, state};

pub(crate) type Keeper = Caretaker<InMemoryPersistedState, DefaultElectionStrategy>;

/// A lone Rust voter that won, committed and found no one to hand to,
/// with `known` in its state.
pub(crate) fn stayed(known: &[DiscoveryNode]) -> Keeper {
    let mut keeper = won(known);
    let effects = drain(&mut keeper);
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::NoAbdicationTarget))
    );
    assert_eq!(keeper.mode(), &Mode::Leader);
    keeper
}

/// As [`stayed`], its effects not yet polled.
pub(crate) fn won(known: &[DiscoveryNode]) -> Keeper {
    let rust_node = node("rust", true);
    let voters = config(&["rust"]);
    let mut s = state(2, 5, &rust_node, &voters, &voters, 5);
    for n in known {
        s.nodes.nodes.insert(n.id.clone(), n.clone());
    }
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
    keeper
}

fn drain(keeper: &mut Keeper) -> Vec<Effect> {
    std::iter::from_fn(|| keeper.poll()).collect()
}

fn accepted(keeper: &Keeper) -> PublishWithJoinResponse {
    let s = keeper.coordination().last_accepted();
    PublishWithJoinResponse {
        publish: PublishResponse {
            term: s.metadata.coordination.term,
            version: s.version,
        },
        join: None,
    }
}

fn caretaker_node(id: &str) -> DiscoveryNode {
    let mut n = node(id, true);
    n.attributes.push((
        CARETAKER_ATTRIBUTE.0.to_owned(),
        CARETAKER_ATTRIBUTE.1.to_owned(),
    ));
    n
}

#[test]
fn a_joining_java_node_gets_the_state_then_the_role() {
    let mut keeper = stayed(&[node("d1", false)]);
    let committed = keeper.coordination().last_accepted().version;
    let j1 = node("j1", true);
    assert!(keeper.admit(&j1).expect("no write fails"));
    let effects = drain(&mut keeper);
    let Some(Effect::Publish { to, state }) = effects.first() else {
        panic!("a publication first: {effects:?}");
    };
    let mut to: Vec<_> = to.iter().map(|n| n.id.as_str()).collect();
    to.sort_unstable();
    assert_eq!(to, ["d1", "j1"]);
    assert_eq!(state.version, committed + 1);
    assert!(state.nodes.nodes.contains_key("j1"));
    assert_eq!(state.nodes.cluster_manager.as_deref(), Some("rust"));
    assert!(
        !effects.iter().any(|e| matches!(e, Effect::Commit { .. })),
        "a lone voter's acceptance waits for the joiner's: {effects:?}"
    );

    let d1 = node("d1", false);
    keeper
        .publish_response(&d1, accepted(&keeper))
        .expect("no write fails");
    assert!(drain(&mut keeper).is_empty(), "a data node is no target");

    keeper
        .publish_response(&j1, accepted(&keeper))
        .expect("no write fails");
    let effects = drain(&mut keeper);
    assert!(effects.iter().any(|e| matches!(e, Effect::Commit { .. })));
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Abdicated { to, .. } if to.id == "j1")),
        "{effects:?}"
    );
    assert_eq!(keeper.mode(), &Mode::Candidate, "it voted for j1");
    assert!(keeper.standing_held());
}

#[test]
fn a_restarted_java_node_replaces_its_old_entry() {
    let old = node_with_ephemeral("j1", "j1-old", true);
    let mut keeper = stayed(&[old]);
    let new = node_with_ephemeral("j1", "j1-new", true);
    assert!(keeper.admit(&new).expect("no write fails"));
    let effects = drain(&mut keeper);
    let Some(Effect::Publish { state, .. }) = effects.first() else {
        panic!("a publication: {effects:?}");
    };
    let entries: Vec<_> = state
        .nodes
        .nodes
        .iter()
        .filter(|(_, n)| n.ephemeral_id.starts_with("j1"))
        .map(|(_, n)| n.ephemeral_id.as_str())
        .collect();
    assert_eq!(entries, ["j1-new"]);
}

#[test]
fn only_a_java_eligible_joiner_is_admitted_and_only_while_it_stays() {
    let mut keeper = stayed(&[]);
    assert!(!keeper.admits(&node("d1", false)), "a data node");
    assert!(!keeper.admits(&caretaker_node("r2")), "another caretaker");
    assert!(!keeper.admits(&node("rust", true)), "itself");
    assert!(keeper.admits(&node("j1", true)));
    assert!(keeper.admit(&node("j1", true)).expect("no write fails"));
    assert!(
        !keeper.admits(&node("j2", true)),
        "not while a publication is in flight"
    );
    assert!(!keeper.admit(&node("j2", true)).expect("no write fails"));
}

#[test]
fn a_failed_admission_publication_drops_the_held_acceptance() {
    let mut keeper = stayed(&[]);
    let j1 = node("j1", true);
    assert!(keeper.admit(&j1).expect("no write fails"));
    drain(&mut keeper);
    let late = accepted(&keeper);
    keeper.publication_failed();
    assert_eq!(keeper.mode(), &Mode::Candidate);
    keeper.publish_response(&j1, late).expect("no write fails");
    assert!(
        !drain(&mut keeper)
            .iter()
            .any(|e| matches!(e, Effect::Commit { .. })),
        "nothing commits after the publication failed"
    );
}

#[test]
fn a_caretaker_never_hands_the_role_to_another() {
    let rust_node = node("rust", true);
    let r2 = caretaker_node("r2");
    let voters = config(&["rust", "r2"]);
    let mut s = state(2, 5, &rust_node, &voters, &voters, 5);
    s.nodes.nodes.insert("r2".into(), r2.clone());
    let mut keeper = Caretaker::new(
        CoordinationState::new(
            rust_node.clone(),
            InMemoryPersistedState::new(2, s),
            DefaultElectionStrategy,
        ),
        rust_node.clone(),
        uuids(),
    );
    keeper.discovered(vec![r2.clone()]);
    keeper.election_due().expect("no write fails");
    drain(&mut keeper);
    // r2 holds the same state: it grants the pre-vote.
    let granted = keeper.pre_vote_response();
    keeper
        .pre_vote_answer(&r2, granted)
        .expect("no write fails");
    let effects = drain(&mut keeper);
    let Some(join) = effects.iter().find_map(|e| match e {
        Effect::StartJoin { request, .. } => Some(request.clone()),
        _ => None,
    }) else {
        panic!("a lone pre-vote quorum starts the election: {effects:?}");
    };
    let vote = oss_stock_manager::CoordinationState::new(
        r2.clone(),
        InMemoryPersistedState::new(2, keeper.coordination().last_accepted().clone()),
        DefaultElectionStrategy,
    )
    .handle_start_join(&join.source, join.term)
    .expect("r2 votes");
    keeper.join(&vote).expect("no write fails");
    drain(&mut keeper);
    keeper
        .publish_response(&r2, accepted(&keeper))
        .expect("no write fails");
    let effects = drain(&mut keeper);
    assert!(effects.iter().any(|e| matches!(e, Effect::Commit { .. })));
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::NoAbdicationTarget)),
        "{effects:?}"
    );
}

#[test]
fn other_voters_commit_nothing_before_the_joiner_accepted() {
    let rust_node = node("rust", true);
    let (r2, r3) = (caretaker_node("r2"), caretaker_node("r3"));
    let voters = config(&["rust", "r2", "r3"]);
    let mut s = state(2, 5, &rust_node, &voters, &voters, 5);
    s.nodes.nodes.insert("r2".into(), r2.clone());
    s.nodes.nodes.insert("r3".into(), r3.clone());
    let mut keeper = Caretaker::new(
        CoordinationState::new(
            rust_node.clone(),
            InMemoryPersistedState::new(2, s),
            DefaultElectionStrategy,
        ),
        rust_node,
        uuids(),
    );
    keeper.discovered(vec![r2.clone(), r3.clone()]);
    keeper.election_due().expect("no write fails");
    drain(&mut keeper);
    let granted = keeper.pre_vote_response();
    keeper
        .pre_vote_answer(&r2, granted)
        .expect("no write fails");
    let join = drain(&mut keeper)
        .into_iter()
        .find_map(|e| match e {
            Effect::StartJoin { request, .. } => Some(request),
            _ => None,
        })
        .expect("an election");
    let vote = CoordinationState::new(
        r2.clone(),
        InMemoryPersistedState::new(2, keeper.coordination().last_accepted().clone()),
        DefaultElectionStrategy,
    )
    .handle_start_join(&join.source, join.term)
    .expect("r2 votes");
    keeper.join(&vote).expect("no write fails");
    drain(&mut keeper);
    keeper
        .publish_response(&r2, accepted(&keeper))
        .expect("no write fails");
    assert!(
        drain(&mut keeper)
            .iter()
            .any(|e| matches!(e, Effect::NoAbdicationTarget))
    );

    let j1 = node("j1", true);
    assert!(keeper.admit(&j1).expect("no write fails"));
    drain(&mut keeper);
    for voter in [&r2, &r3] {
        keeper
            .publish_response(voter, accepted(&keeper))
            .expect("no write fails");
        assert!(
            !drain(&mut keeper)
                .iter()
                .any(|e| matches!(e, Effect::Commit { .. })),
            "{} made a quorum, but j1 has not accepted",
            voter.id
        );
    }
    keeper
        .publish_response(&j1, accepted(&keeper))
        .expect("no write fails");
    let effects = drain(&mut keeper);
    assert!(effects.iter().any(|e| matches!(e, Effect::Commit { .. })));
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Abdicated { to, .. } if to.id == "j1")),
        "{effects:?}"
    );
}

#[test]
fn a_node_at_the_joiners_address_is_replaced_and_others_kept() {
    let mut elsewhere = node("d1", false);
    elsewhere.address.port = 9999;
    let mut at_address = node("old", true);
    let j1 = node("j1", true);
    at_address.address = j1.address.clone();
    let mut keeper = stayed(&[elsewhere, at_address]);
    assert!(keeper.admit(&j1).expect("no write fails"));
    let effects = drain(&mut keeper);
    let Some(Effect::Publish { state, .. }) = effects.first() else {
        panic!("a publication: {effects:?}");
    };
    let mut ids: Vec<_> = state
        .nodes
        .nodes
        .iter()
        .map(|(id, _)| id.as_str())
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, ["d1", "j1", "rust"]);
}

#[test]
fn only_the_rust_manager_values_of_the_attribute_mark_a_rust_manager() {
    let keeper = stayed(&[]);
    for (key, value, caretaker) in [
        (CARETAKER_ATTRIBUTE.0, CARETAKER_ATTRIBUTE.1, true),
        (LEADER_ATTRIBUTE.0, LEADER_ATTRIBUTE.1, true),
        (CARETAKER_ATTRIBUTE.0, "other", false),
        ("other", CARETAKER_ATTRIBUTE.1, false),
    ] {
        let mut joiner = node("j1", true);
        joiner.attributes.push((key.to_owned(), value.to_owned()));
        assert_eq!(keeper.admits(&joiner), !caretaker, "{key}={value}");
    }
}

#[test]
fn the_role_goes_to_a_voter_before_a_node_outside_the_configuration() {
    let rust_node = node("rust", true);
    let (j1, j2) = (node("j1", true), node("j2", true));
    // j1 is a voter only in the accepted configuration: a reconfiguration
    // under way; j2 is no voter at all.
    let mut s = state(
        2,
        5,
        &rust_node,
        &config(&["rust"]),
        &config(&["rust", "j1"]),
        5,
    );
    s.nodes.nodes.insert("j1".into(), j1.clone());
    s.nodes.nodes.insert("j2".into(), j2.clone());
    let mut keeper = Caretaker::new(
        CoordinationState::new(
            rust_node.clone(),
            InMemoryPersistedState::new(2, s),
            DefaultElectionStrategy,
        ),
        rust_node,
        uuids(),
    );
    keeper.discovered(vec![j1.clone(), j2.clone()]);
    keeper.election_due().expect("no write fails");
    drain(&mut keeper);
    let granted = keeper.pre_vote_response();
    keeper
        .pre_vote_answer(&j1, granted)
        .expect("no write fails");
    let join = drain(&mut keeper)
        .into_iter()
        .find_map(|e| match e {
            Effect::StartJoin { request, .. } => Some(request),
            _ => None,
        })
        .expect("an election");
    let vote = CoordinationState::new(
        j1.clone(),
        InMemoryPersistedState::new(2, keeper.coordination().last_accepted().clone()),
        DefaultElectionStrategy,
    )
    .handle_start_join(&join.source, join.term)
    .expect("j1 votes");
    keeper.join(&vote).expect("no write fails");
    drain(&mut keeper);
    keeper
        .publish_response(&j2, accepted(&keeper))
        .expect("no write fails");
    keeper
        .publish_response(&j1, accepted(&keeper))
        .expect("no write fails");
    let effects = drain(&mut keeper);
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Abdicated { to, .. } if to.id == "j1")),
        "j2 accepted first, but j1 is a voter: {effects:?}"
    );
}
