//! A peers request to a leader, and standing held for a Java node's
//! election.

use oss_stock_coordination::RequestId;
use oss_stock_coordination::actions::{REQUEST_PEERS, REQUEST_PRE_VOTE, START_JOIN};
use oss_stock_coordination::wire::{MAX_MESSAGE_BYTES, Rejection, encode};

use super::{Out, Rig, TERM, java, pre_vote, sent};

/// A rig whose member is the only voter, leading with no target: the
/// full leader it handed over to.
pub(super) fn stayed(tag: &str) -> Rig {
    leading(Rig::with_voters(tag, &[]))
}

/// `rig`, its member the only voter, once it leads.
pub(super) fn leading(mut rig: Rig) -> Rig {
    rig.fire();
    let outs = rig.outs();
    if let Some(call) = sent(&outs, REQUEST_PRE_VOTE).first() {
        rig.answer(*call, pre_vote(TERM));
        rig.outs();
    }
    assert!(rig.stand.holds(), "it leads");
    assert!(rig.stand.leads(), "a full leader");
    rig
}

pub(super) fn reply(outs: &[Out], id: u64) -> Option<&Result<Vec<u8>, Rejection>> {
    outs.iter().find_map(|out| match out {
        Out::Reply { request, result } if *request == RequestId(id) => Some(result),
        _ => None,
    })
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
