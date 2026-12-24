//! Edges of the follower's rules that the scenarios pass over: when a mode
//! change is reported, which join rides on a publish answer, when joins
//! count as duplicates, when discovery asks and probes, when the leader is
//! checked, and the follower check's refusal text.

use oss_stock_coordination::actions::{
    FOLLOWER_CHECK, JOIN, LEADER_CHECK, PUBLISH_STATE, REQUEST_PEERS, START_JOIN,
};
use oss_stock_coordination::wire::{
    FollowerCheckRequest, JoinRequest, PeersResponse, PublishWithJoinResponse, StartJoinRequest,
    decode, encode,
};
use oss_stock_coordination::{CallFailure, Effect, Follower, Mode};
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::TaskId;

use crate::follower::{ask, effects, follower, node, publish_body, sends, state};
use crate::sim::toy::ToyApplier;

fn modes(effects: &[Effect]) -> Vec<Mode> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Mode { mode, .. } => Some(*mode),
            _ => None,
        })
        .collect()
}

#[test]
fn a_mode_change_is_reported_once_and_again_after_losing_the_manager() {
    let mut f = follower();
    effects(&mut f);
    let publish = |f: &mut _, version| {
        ask(
            f,
            PUBLISH_STATE,
            &publish_body(&state(Some("m1"), 1, version, "c")),
        )
    };
    let (reply, rest) = publish(&mut f, 1);
    reply.unwrap();
    assert_eq!(modes(&rest), vec![Mode::Follower]);
    let check = sends(&rest, LEADER_CHECK);
    let (reply, rest) = publish(&mut f, 2);
    reply.unwrap();
    assert!(modes(&rest).is_empty(), "the same manager again");
    // Losing the manager and then hearing from it again is a change.
    f.answered(20, check[0].0, Err(CallFailure::Disconnected));
    assert_eq!(modes(&effects(&mut f)), vec![Mode::Candidate]);
    let (reply, rest) = publish(&mut f, 3);
    reply.unwrap();
    assert_eq!(modes(&rest), vec![Mode::Follower]);
}

#[test]
fn a_start_join_changes_the_mode_only_of_a_follower() {
    let mut f = follower();
    effects(&mut f);
    let start = |term| {
        let request = StartJoinRequest {
            parent: TaskId::EMPTY,
            source: node("m2", 2, true),
            term,
        };
        encode(1 << 20, |o| request.write(o)).unwrap()
    };
    let (reply, rest) = ask(&mut f, START_JOIN, &start(2));
    reply.unwrap();
    assert!(modes(&rest).is_empty(), "already a candidate");
    ask(
        &mut f,
        PUBLISH_STATE,
        &publish_body(&state(Some("m1"), 2, 1, "c")),
    )
    .0
    .unwrap();
    let (reply, rest) = ask(&mut f, START_JOIN, &start(3));
    reply.unwrap();
    assert_eq!(modes(&rest), vec![Mode::Candidate]);
}

#[test]
fn a_publish_answer_carries_only_a_vote_for_its_sender_in_its_term() {
    let mut f = follower();
    effects(&mut f);
    // A vote for m2 in term 5, then m1 publishes in term 5.
    let request = StartJoinRequest {
        parent: TaskId::EMPTY,
        source: node("m2", 2, true),
        term: 5,
    };
    ask(
        &mut f,
        START_JOIN,
        &encode(1 << 20, |o| request.write(o)).unwrap(),
    )
    .0
    .unwrap();
    let (reply, _) = ask(
        &mut f,
        PUBLISH_STATE,
        &publish_body(&state(Some("m1"), 5, 1, "c")),
    );
    let answer = decode(&reply.unwrap(), "x", PublishWithJoinResponse::read).unwrap();
    assert_eq!(answer.join, None);
}

#[test]
fn joins_to_other_managers_or_terms_are_not_duplicates() {
    let mut f = follower();
    f.set_seeds(
        [("m1", 1), ("m2", 2), ("m3", 3)]
            .iter()
            .map(|(name, last)| node(name, *last, true).address)
            .collect(),
    );
    f.tick(1_000);
    effects(&mut f);
    let join_to = |f: &mut Follower<ToyApplier>, name: &str, last: u8, term: i64| {
        let manager = node(name, last, true);
        f_connected(f, &manager);
        let peers = sends(&effects(f), REQUEST_PEERS);
        let answer = PeersResponse {
            cluster_manager: Some(manager),
            known_peers: Vec::new(),
            term,
        };
        let body = encode(1 << 20, |o| answer.write(o)).unwrap();
        f.answered(1_001, peers[0].0, Ok(&body));
        sends(&effects(f), JOIN)
            .iter()
            .map(|(_, body)| decode(body, "x", JoinRequest::read).unwrap().minimum_term)
            .collect::<Vec<_>>()
    };
    assert_eq!(join_to(&mut f, "m1", 1, 4), vec![4]);
    // Without a vote for them, the joins to m2 and m3 differ by destination only.
    assert_eq!(join_to(&mut f, "m2", 2, 4), vec![4], "another manager");
    assert_eq!(join_to(&mut f, "m3", 3, 4), vec![4], "a third");
    // m1 again in a later term: the same destination, another term.
    f.tick(2_000);
    let round = effects(&mut f);
    let to_m1 = round
        .iter()
        .find_map(|e| match e {
            Effect::Send {
                call, to, action, ..
            } if *action == REQUEST_PEERS && to.name == "m1" => Some(*call),
            _ => None,
        })
        .expect("m1 asked again");
    let answer = PeersResponse {
        cluster_manager: Some(node("m1", 1, true)),
        known_peers: Vec::new(),
        term: 6,
    };
    let body = encode(1 << 20, |o| answer.write(o)).unwrap();
    f.answered(2_001, to_m1, Ok(&body));
    let joins = sends(&effects(&mut f), JOIN);
    assert_eq!(joins.len(), 1);
    assert_eq!(
        decode(&joins[0].1, "x", JoinRequest::read)
            .unwrap()
            .minimum_term,
        6
    );
}

fn f_connected(f: &mut Follower<ToyApplier>, manager: &DiscoveryNode) {
    f.connected(1_001, &manager.address, manager.clone());
}

#[test]
fn discovery_asks_a_peer_once_at_a_time_and_never_probes_itself() {
    let mut f = follower();
    let m1 = node("m1", 1, true);
    effects(&mut f);
    f.connected(1, &m1.address, m1.clone());
    let peers = sends(&effects(&mut f), REQUEST_PEERS);
    assert_eq!(peers.len(), 1);
    // The next round, inside the request's timeout, does not ask again.
    f.tick(1_000);
    assert!(sends(&effects(&mut f), REQUEST_PEERS).is_empty());
    // An answer naming this node does not make it probe itself.
    let answer = PeersResponse {
        cluster_manager: None,
        known_peers: vec![node("r1", 7, false)],
        term: 0,
    };
    let body = encode(1 << 20, |o| answer.write(o)).unwrap();
    f.answered(1_001, peers[0].0, Ok(&body));
    assert!(!effects(&mut f).contains(&Effect::Connect {
        address: node("r1", 7, false).address
    }));
}

#[test]
fn the_leader_is_checked_only_when_its_check_is_due() {
    let mut f = follower();
    effects(&mut f);
    let (reply, rest) = ask(
        &mut f,
        PUBLISH_STATE,
        &publish_body(&state(Some("m1"), 1, 1, "c")),
    );
    reply.unwrap();
    let check = sends(&rest, LEADER_CHECK);
    f.answered(11, check[0].0, Ok(&[]));
    f.tick(500);
    assert!(sends(&effects(&mut f), LEADER_CHECK).is_empty());
    f.tick(1_011);
    assert_eq!(sends(&effects(&mut f), LEADER_CHECK).len(), 1);
}

#[test]
fn a_follower_check_of_an_old_term_is_refused_with_the_java_text() {
    let mut f = follower();
    effects(&mut f);
    let check = |term| {
        let request = FollowerCheckRequest {
            parent: TaskId::EMPTY,
            term,
            sender: node("m1", 1, true),
        };
        encode(1 << 20, |o| request.write(o)).unwrap()
    };
    ask(&mut f, FOLLOWER_CHECK, &check(3)).0.unwrap();
    let refused = ask(&mut f, FOLLOWER_CHECK, &check(2)).0.unwrap_err();
    assert_eq!(
        refused.message,
        "onFollowerCheckRequest: current term is [3], rejecting FollowerCheckRequest{term=2, sender=m1}"
    );
}
