//! The term handed to a standing machine and back: a suspended follower
//! moves no term, a resumed one takes up the term, state and vote it is
//! given, and a halt from outside stops it as its own would.

use oss_stock_coordination::actions::{
    COMMIT_STATE, FOLLOWER_CHECK, JOIN, PUBLISH_STATE, REQUEST_PEERS, REQUEST_PRE_VOTE, START_JOIN,
};
use oss_stock_coordination::state::Accepted;
use oss_stock_coordination::wire::{
    Join, PeersResponse, PublishWithJoinResponse, RejectionKind, StartJoinRequest, decode, encode,
};
use oss_stock_coordination::{Effect, Mode};
use oss_transport::stream::TaskId;

use crate::follower::{ask, effects, follower, node, publish_body, sends, state};

fn accepted(term: i64, version: i64) -> Accepted {
    Accepted {
        term,
        version,
        cluster_uuid: "c".into(),
        cluster_uuid_committed: true,
        committed: false,
    }
}

fn vote(target: &str, last: u8, term: i64) -> Join {
    Join {
        source: node("r1", 7, false),
        target: node(target, last, true),
        term,
        last_accepted_term: 1,
        last_accepted_version: 1,
    }
}

fn publish_join(body: &[u8]) -> Option<Join> {
    decode(body, "a publish answer", PublishWithJoinResponse::read)
        .unwrap()
        .join
}

#[test]
fn a_suspended_follower_moves_no_term() {
    let mut f = follower();
    effects(&mut f);
    assert_eq!(f.mode(), Some(Mode::Candidate));
    f.suspend();
    assert!(f.suspended());
    for action in [
        START_JOIN,
        PUBLISH_STATE,
        COMMIT_STATE,
        FOLLOWER_CHECK,
        REQUEST_PRE_VOTE,
    ] {
        let refused = ask(&mut f, action, b"").0.unwrap_err();
        assert_eq!(refused.kind, RejectionKind::IllegalState);
        assert_eq!(
            refused.message,
            format!("[{action}] reached the follower while this node stands")
        );
    }
    assert_eq!(f.current_term(), 0, "nothing moved the term");
}

#[test]
fn only_a_candidate_that_runs_is_suspended() {
    let mut f = follower();
    effects(&mut f);
    ask(
        &mut f,
        PUBLISH_STATE,
        &publish_body(&state(Some("m1"), 1, 1, "c")),
    )
    .0
    .unwrap();
    effects(&mut f);
    assert_eq!(f.mode(), Some(Mode::Follower));
    f.suspend();
    assert!(!f.suspended(), "a follower keeps its term");

    let mut halted = follower();
    effects(&mut halted);
    halted.halt_with("the disk went".into());
    let reasons: Vec<String> = effects(&mut halted)
        .into_iter()
        .filter_map(|e| match e {
            Effect::Halted { reason } => Some(reason),
            _ => None,
        })
        .collect();
    assert_eq!(reasons, ["the disk went"]);
    assert_eq!(halted.halted(), Some("the disk went"));
    halted.suspend();
    assert!(!halted.suspended(), "a halted follower stands no more");
}

#[test]
fn a_resumed_follower_takes_up_the_term_and_its_vote() {
    let mut f = follower();
    effects(&mut f);
    f.suspend();
    f.resume(4, accepted(3, 2), Some(vote("m1", 1, 4)));
    assert!(!f.suspended());
    assert_eq!(f.current_term(), 4);
    assert_eq!((f.accepted().term, f.accepted().version), (3, 2));
    // A publication of the vote's term from its target carries the vote.
    let answer = ask(
        &mut f,
        PUBLISH_STATE,
        &publish_body(&state(Some("m1"), 4, 3, "c")),
    )
    .0
    .unwrap();
    assert_eq!(publish_join(&answer).map(|j| j.term), Some(4));

    let mut stale = follower();
    effects(&mut stale);
    stale.suspend();
    stale.resume(5, accepted(3, 2), Some(vote("m1", 1, 4)));
    let answer = ask(
        &mut stale,
        PUBLISH_STATE,
        &publish_body(&state(Some("m1"), 5, 3, "c")),
    )
    .0
    .unwrap();
    assert_eq!(
        publish_join(&answer),
        None,
        "a vote of another term is dropped"
    );
}

#[test]
fn a_resumed_follower_votes_once_a_term() {
    let mut f = follower();
    effects(&mut f);
    f.suspend();
    // The standing machine voted for itself in term 4.
    f.resume(4, accepted(3, 2), Some(vote("r1", 7, 4)));
    let request = StartJoinRequest {
        parent: TaskId::EMPTY,
        source: node("m2", 2, true),
        term: 4,
    };
    let body = encode(1 << 20, |o| request.write(o)).unwrap();
    let refused = ask(&mut f, START_JOIN, &body).0.unwrap_err();
    assert_eq!(
        refused.kind,
        RejectionKind::CoordinationState,
        "{}",
        refused.message
    );
}

#[test]
fn discovery_names_the_peers_it_found() {
    let mut f = follower();
    effects(&mut f);
    assert!(f.found_peers().is_empty());
    let m1 = node("m1", 1, true);
    f.connected(1, &m1.address.clone(), m1);
    let found: Vec<String> = f.found_peers().into_iter().map(|n| n.id).collect();
    assert_eq!(found, ["m1-id"]);
}

#[test]
fn a_hand_back_with_no_vote_keeps_the_followers_own() {
    let mut f = follower();
    effects(&mut f);
    let request = StartJoinRequest {
        parent: TaskId::EMPTY,
        source: node("m1", 1, true),
        term: 2,
    };
    let body = encode(1 << 20, |o| request.write(o)).unwrap();
    assert!(f.last_vote().is_none(), "no vote before the start-join");
    ask(&mut f, START_JOIN, &body).0.unwrap();
    assert_eq!(
        f.last_vote().map(|j| (j.term, j.target.id.as_str())),
        Some((2, "m1-id"))
    );
    effects(&mut f);
    f.suspend();
    f.resume(2, accepted(1, 1), None);
    let answer = ask(
        &mut f,
        PUBLISH_STATE,
        &publish_body(&state(Some("m1"), 2, 3, "c")),
    )
    .0
    .unwrap();
    assert_eq!(
        publish_join(&answer).map(|j| (j.term, j.target.id)),
        Some((2, "m1-id".to_owned())),
        "the vote for m1 still rides on the publish answer"
    );
}

#[test]
fn a_suspended_follower_joins_no_manager_it_finds() {
    let mut f = follower();
    let m1 = node("m1", 1, true);
    effects(&mut f);
    f.suspend();
    f.connected(1, &m1.address, m1.clone());
    let peers = sends(&effects(&mut f), REQUEST_PEERS);
    let answer = PeersResponse {
        cluster_manager: Some(m1.clone()),
        known_peers: Vec::new(),
        term: 4,
    };
    let body = encode(1 << 20, |o| answer.write(o)).unwrap();
    f.answered(2, peers[0].0, Ok(&body));
    assert!(
        sends(&effects(&mut f), JOIN).is_empty(),
        "the stand holds the term"
    );
    assert_eq!(f.current_term(), 0);
}
