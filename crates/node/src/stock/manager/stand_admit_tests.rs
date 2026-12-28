//! A lone voter that won and found no one to hand to takes a Java
//! cluster-manager-eligible joiner in, after validating it, and hands it
//! the role.

use oss_stock_cluster_state::{ClusterState, WireCtx};
use oss_stock_coordination::actions::{
    COMMIT_STATE, JOIN, PUBLISH_STATE, REQUEST_PEERS, REQUEST_PRE_VOTE, START_JOIN,
    VALIDATE_COMPRESSED_JOIN,
};
use oss_stock_coordination::wire::read_state_payload;
use oss_stock_coordination::wire::{
    MAX_MESSAGE_BYTES, PublishResponse, PublishWithJoinResponse, Rejection, encode,
};
use oss_stock_coordination::{CallFailure, RequestId};
use oss_transport::version::WireVersion;

use super::{Out, Rig, TERM, VERSION, java, join_body, pre_vote, sent};

/// A rig whose member is the only voter, leading with no target.
fn stayed(tag: &str) -> Rig {
    let mut rig = Rig::with_voters(tag, &[]);
    rig.fire();
    let outs = rig.outs();
    if let Some(call) = sent(&outs, REQUEST_PRE_VOTE).first() {
        rig.answer(*call, pre_vote(TERM));
        rig.outs();
    }
    assert!(rig.stand.holds(), "it leads");
    assert!(rig.stand.handing_on(&rig.follower));
    rig
}

fn reply(outs: &[Out], id: u64) -> Option<&Result<Vec<u8>, Rejection>> {
    outs.iter().find_map(|out| match out {
        Out::Reply { request, result } if *request == RequestId(id) => Some(result),
        _ => None,
    })
}

#[test]
fn a_java_joiner_is_validated_taken_in_and_handed_the_role() {
    let mut rig = stayed("stand-admit");
    let local = rig.follower.local().clone();
    let j3 = java("j3", 19303);
    assert!(rig.ask(1, JOIN, &join_body(&j3, &local, TERM + 1)));
    let outs = rig.outs();
    assert!(reply(&outs, 1).is_none(), "answered after the validation");
    let validate = sent(&outs, VALIDATE_COMPRESSED_JOIN);
    assert_eq!(validate.len(), 1, "{outs:?}");
    let body = outs
        .iter()
        .find_map(|out| match out {
            Out::Send { action, body, .. } if *action == VALIDATE_COMPRESSED_JOIN => {
                Some(body.clone())
            }
            _ => None,
        })
        .unwrap();
    let (_, plain) = read_state_payload(&body, 1 << 20).unwrap();
    let customs = oss_stock_cluster_state::customs::registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &customs).unwrap();
    let state = ClusterState::from_bytes(&plain, &ctx).expect("the state alone, no flag");
    assert_eq!(state.version, VERSION + 1, "the state it leads with");

    rig.answer(validate[0], Vec::new());
    let outs = rig.outs();
    assert!(matches!(reply(&outs, 1), Some(Ok(_))), "{outs:?}");
    let publishes = sent(&outs, PUBLISH_STATE);
    assert_eq!(publishes.len(), 1, "the state with j3 goes to j3");
    assert!(
        sent(&outs, COMMIT_STATE).is_empty(),
        "not before j3 accepts"
    );

    let accepted = encode(MAX_MESSAGE_BYTES, |o| {
        PublishWithJoinResponse {
            publish: PublishResponse {
                term: TERM + 1,
                version: VERSION + 2,
            },
            join: None,
        }
        .write(o)
    })
    .unwrap();
    rig.answer(publishes[0], accepted);
    let outs = rig.outs();
    assert_eq!(sent(&outs, COMMIT_STATE).len(), 1);
    assert_eq!(sent(&outs, START_JOIN).len(), 1, "j3 is handed the role");
    assert!(!rig.stand.holds(), "the term is back with the follower");
    assert_eq!(rig.follower.accepted().version, VERSION + 2);
}

#[test]
fn a_leader_names_itself_to_a_peers_request() {
    let mut rig = stayed("stand-admit-peers");
    assert!(rig.ask(1, REQUEST_PEERS, &[]));
    let outs = rig.outs();
    let Some(Ok(body)) = reply(&outs, 1) else {
        panic!("{outs:?}");
    };
    let mut input = oss_transport::stream::Input::new(body);
    let answer = oss_stock_coordination::wire::PeersResponse::read(&mut input).unwrap();
    assert_eq!(
        answer.cluster_manager.map(|n| n.id),
        Some(rig.follower.local().id.clone())
    );
    assert_eq!(answer.term, TERM + 1);
}

#[test]
fn a_failed_validation_refuses_the_join_and_the_stand_stays() {
    let mut rig = stayed("stand-admit-refused");
    let local = rig.follower.local().clone();
    let j3 = java("j3", 19303);
    assert!(rig.ask(1, JOIN, &join_body(&j3, &local, TERM + 1)));
    let validate = sent(&rig.outs(), VALIDATE_COMPRESSED_JOIN);
    rig.stand.answered(
        &mut rig.follower,
        rig.now,
        validate[0],
        Err(CallFailure::Remote(Rejection::coordination(
            "join validation on cluster state with a different cluster uuid".to_owned(),
        ))),
    );
    let outs = rig.outs();
    assert!(
        matches!(reply(&outs, 1), Some(Err(r)) if r.message.contains("different cluster uuid")),
        "{outs:?}"
    );
    assert!(sent(&outs, PUBLISH_STATE).is_empty());
    assert!(rig.stand.holds());
}

#[test]
fn a_caretaker_or_data_joiner_is_refused_at_once() {
    let mut rig = stayed("stand-admit-other");
    let local = rig.follower.local().clone();
    let mut r2 = java("r2", 19311);
    super::super::super::announce(&mut r2);
    let mut d1 = java("d1", 19312);
    d1.roles.clear();
    for (id, joiner) in [(1, r2), (2, d1)] {
        assert!(rig.ask(id, JOIN, &join_body(&joiner, &local, TERM + 1)));
        let outs = rig.outs();
        assert!(
            matches!(reply(&outs, id), Some(Err(r)) if r.message.starts_with("this node takes a joiner only")),
            "{outs:?}"
        );
        assert!(sent(&outs, VALIDATE_COMPRESSED_JOIN).is_empty());
    }
}

#[test]
fn a_vote_for_a_java_node_holds_standing_and_one_for_a_caretaker_does_not() {
    let times = oss_stock_manager::election::ElectionTimes::default();
    let hold = super::super::millis(times.max + times.duration);
    for (target, held) in [("j1", true), ("r2", false)] {
        let mut rig = Rig::with_voters(&format!("stand-hold-{target}"), &["j1", "j2"]);
        let mut source = java(target, 19301);
        if !held {
            super::super::super::announce(&mut source);
        }
        let request = oss_stock_coordination::wire::StartJoinRequest {
            parent: oss_transport::stream::TaskId::EMPTY,
            source,
            term: TERM + 1,
        };
        let body = encode(MAX_MESSAGE_BYTES, |o| request.write(o)).unwrap();
        rig.follower
            .request(rig.now, RequestId(1), START_JOIN, &body);
        rig.stand.tick(&mut rig.follower, rig.now);
        let wake = rig.stand.next_wake().expect("the timer is armed");
        assert_eq!(wake == rig.now + hold, held, "{target}: {wake}");
    }
}

#[test]
fn a_join_still_in_validation_is_refused_when_the_role_is_handed_on() {
    let mut rig = stayed("stand-admit-two");
    let local = rig.follower.local().clone();
    let (j3, j4) = (java("j3", 19303), java("j4", 19304));
    assert!(rig.ask(1, JOIN, &join_body(&j3, &local, TERM + 1)));
    assert!(rig.ask(2, JOIN, &join_body(&j4, &local, TERM + 1)));
    let validate = sent(&rig.outs(), VALIDATE_COMPRESSED_JOIN);
    assert_eq!(validate.len(), 2);
    rig.answer(validate[0], Vec::new());
    let publishes = sent(&rig.outs(), PUBLISH_STATE);
    let accepted = encode(MAX_MESSAGE_BYTES, |o| {
        PublishWithJoinResponse {
            publish: PublishResponse {
                term: TERM + 1,
                version: VERSION + 2,
            },
            join: None,
        }
        .write(o)
    })
    .unwrap();
    rig.answer(publishes[0], accepted);
    let outs = rig.outs();
    assert_eq!(sent(&outs, START_JOIN).len(), 1, "j3 is handed the role");
    assert!(
        matches!(reply(&outs, 2), Some(Err(r)) if r.message == "this node no longer leads"),
        "j4's join is answered: {outs:?}"
    );
}
