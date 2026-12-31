//! A lone voter that won and found no Java node to hand to leads as a
//! full leader: it takes joins, answers shard reports, checks its
//! followers, sends gateway fetches and hands the role to a Java node
//! that joins.

use oss_stock_coordination::actions::{
    COMMIT_STATE, FOLLOWER_CHECK, JOIN, LEADER_CHECK, PUBLISH_STATE, REQUEST_PRE_VOTE, START_JOIN,
    VALIDATE_COMPRESSED_JOIN,
};
use oss_stock_coordination::wire::{
    LeaderCheckRequest, MAX_MESSAGE_BYTES, PreVoteRequest, PublishResponse,
    PublishWithJoinResponse, Rejection, StartJoinRequest, encode,
};
use oss_stock_coordination::{CallFailure, CallId, RequestId};
use oss_stock_wire::cluster_shard::actions::{FAILURE, STARTED};
use oss_stock_wire::cluster_shard::{FailedShardEntry, StartedShardEntry};
use oss_stock_wire::shard::{Index, ShardId};
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::node::{DiscoveryNode, NodeRole};
use oss_transport::stream::{Output, TaskId};

use super::super::super::Unserved;
use super::super::super::announce;
use super::admit::{reply, stayed};
use super::{Out, Rig, TERM, VERSION, java, join_body, pre_vote, sent};

/// The leader's term: one above the term it held.
const LED: i64 = TERM + 1;

pub(super) fn data(id: &str, port: i32) -> DiscoveryNode {
    let mut node = java(id, port);
    node.roles = vec![NodeRole::data()];
    node
}

pub(super) fn pre_vote_request(term: i64) -> Vec<u8> {
    encode(MAX_MESSAGE_BYTES, |o| {
        PreVoteRequest {
            parent: TaskId::EMPTY,
            source: java("j7", 19307),
            current_term: term,
        }
        .write(o)
    })
    .unwrap()
}

fn accepted(version: i64) -> Vec<u8> {
    encode(MAX_MESSAGE_BYTES, |o| {
        PublishWithJoinResponse {
            publish: PublishResponse { term: LED, version },
            join: None,
        }
        .write(o)
    })
    .unwrap()
}

pub(super) fn shard() -> ShardId {
    ShardId {
        index: Index {
            name: "gone".into(),
            uuid: "u".into(),
        },
        id: 0,
    }
}

fn started_body() -> Vec<u8> {
    let entry = StartedShardEntry {
        parent: TaskId::EMPTY,
        shard: shard(),
        allocation_id: "a".into(),
        primary_term: 1,
        message: "after peer recovery".into(),
    };
    let mut body = Vec::new();
    entry.write(&mut Output::new(&mut body, 1 << 20)).unwrap();
    body
}

fn failed_body() -> Vec<u8> {
    let entry = FailedShardEntry {
        parent: TaskId::EMPTY,
        shard: shard(),
        allocation_id: "a".into(),
        primary_term: 0,
        message: "failed".into(),
        failure: None,
        mark_as_stale: true,
    };
    let mut body = Vec::new();
    entry.write(&mut Output::new(&mut body, 1 << 20)).unwrap();
    body
}

fn failed(outs: &[Out], id: u64) -> Option<&RemoteException> {
    outs.iter().find_map(|out| match out {
        Out::Fail { request, exception } if *request == RequestId(id) => Some(exception.as_ref()),
        _ => None,
    })
}

pub(super) fn timeout_of(outs: &[Out], call: CallId) -> Option<std::time::Duration> {
    outs.iter().find_map(|out| match out {
        Out::Send {
            call: c, timeout, ..
        } if *c == call => *timeout,
        _ => None,
    })
}

/// A leader that took `joiner` in: its validation and publication
/// answered, the state with it applied. Returns what it sent since the
/// validation's answer.
pub(super) fn joined(rig: &mut Rig, joiner: &DiscoveryNode) -> Vec<Out> {
    let local = rig.follower.local().clone();
    assert!(rig.ask(1, JOIN, &join_body(joiner, &local, LED)));
    let outs = rig.outs();
    assert!(
        reply(&outs, 1).is_none(),
        "answered once the state is applied"
    );
    let validate = sent(&outs, VALIDATE_COMPRESSED_JOIN);
    assert_eq!(validate.len(), 1, "{outs:?}");
    rig.answer(validate[0], Vec::new());
    let mut seen = rig.outs();
    let publishes = sent(&seen, PUBLISH_STATE);
    assert_eq!(publishes.len(), 1, "the state with the joiner: {seen:?}");
    rig.answer(publishes[0], accepted(VERSION + 2));
    let outs = rig.outs();
    let commits = sent(&outs, COMMIT_STATE);
    assert_eq!(commits.len(), 1, "{outs:?}");
    seen.extend(outs);
    let committed = seen.iter().position(
        |out| matches!(out, Out::Committed(c) if c.version == VERSION + 2 && c.term == LED),
    );
    let commit = seen
        .iter()
        .position(|out| matches!(out, Out::Send { action, .. } if *action == COMMIT_STATE));
    assert!(
        committed < commit && committed.is_some(),
        "the term check first: {seen:?}"
    );
    rig.answer(commits[0], Vec::new());
    let outs = rig.outs();
    assert!(matches!(reply(&outs, 1), Some(Ok(_))), "{outs:?}");
    let applied = outs.iter().find_map(|out| match out {
        Out::Apply(state) => Some(state.version),
        _ => None,
    });
    assert_eq!(applied, Some(VERSION + 2), "applied here: {outs:?}");
    assert_eq!(
        rig.follower.applier().committed_shared().unwrap().version,
        VERSION + 2
    );
    seen.extend(outs);
    seen
}

#[test]
fn a_lone_voter_hands_over_to_a_full_leader_that_does_not_hand_on() {
    let mut rig = stayed("lead-over");
    assert_eq!(rig.stand.unserved(&rig.follower), Unserved::Leading);
    assert_eq!(
        rig.stand.next_wake(),
        None,
        "nothing due: no follower, no delay"
    );
    assert!(rig.ask(2, REQUEST_PRE_VOTE, &pre_vote_request(LED)));
    assert!(
        matches!(reply(&rig.outs(), 2), Some(Err(r)) if !r.message.starts_with("failed to read")),
        "a leader refuses every other pre-voter"
    );
    let own = encode(MAX_MESSAGE_BYTES, |o| {
        LeaderCheckRequest {
            parent: TaskId::EMPTY,
            sender: java("j9", 19309),
        }
        .write(o)
    })
    .unwrap();
    assert!(rig.ask(3, LEADER_CHECK, &own));
    assert!(
        matches!(reply(&rig.outs(), 3), Some(Err(r)) if r.message.contains("has been removed")),
        "a node not in the state"
    );
    assert!(!rig.ask(4, "indices:admin/create", &[]), "not the leader's");
}

#[test]
fn a_java_joiner_is_validated_published_answered_and_handed_the_role() {
    let mut rig = stayed("lead-java");
    let j3 = java("j3", 19303);
    let outs = joined(&mut rig, &j3);
    assert_eq!(sent(&outs, START_JOIN).len(), 1, "j3 is handed the role");
    assert!(!rig.stand.holds(), "the term is back with the follower");
    assert!(rig.follower.applier().votes());
    assert_eq!(rig.follower.accepted().version, VERSION + 2);
    assert_eq!(rig.follower.current_term(), LED + 1, "its own vote for j3");
    assert_eq!(
        rig.stand.unserved(&rig.follower),
        Unserved::HandingOn,
        "until it follows j3"
    );
    let times = oss_stock_manager::election::ElectionTimes::default();
    assert_eq!(
        rig.stand.next_wake(),
        Some(rig.now + super::super::millis(times.max + times.duration)),
        "j3 gets the longest election delay to win"
    );
}

#[test]
fn a_failed_validation_refuses_the_join_and_the_leader_goes_on() {
    let mut rig = stayed("lead-refused");
    let local = rig.follower.local().clone();
    let j3 = java("j3", 19303);
    assert!(rig.ask(1, JOIN, &join_body(&j3, &local, LED)));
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
    let refused = failed(&outs, 1).expect("the join fails");
    assert!(
        refused
            .message
            .as_deref()
            .is_some_and(|m| m.contains("different cluster uuid")),
        "{outs:?}"
    );
    assert!(sent(&outs, PUBLISH_STATE).is_empty());
    assert!(rig.stand.leads());
}

#[test]
fn a_join_in_validation_is_refused_when_the_leader_steps_down() {
    let mut rig = stayed("lead-down");
    let local = rig.follower.local().clone();
    assert!(rig.ask(1, JOIN, &join_body(&java("j3", 19303), &local, LED)));
    assert_eq!(sent(&rig.outs(), VALIDATE_COMPRESSED_JOIN).len(), 1);
    let later = encode(MAX_MESSAGE_BYTES, |o| {
        StartJoinRequest {
            parent: TaskId::EMPTY,
            source: java("j4", 19304),
            term: LED + 5,
        }
        .write(o)
    })
    .unwrap();
    assert!(!rig.ask(2, START_JOIN, &later), "the follower answers it");
    let outs = rig.outs();
    assert!(
        matches!(reply(&outs, 1), Some(Err(r)) if r.message == "this node no longer leads"),
        "{outs:?}"
    );
    assert!(!rig.stand.holds());
    assert!(rig.follower.applier().votes(), "the voter is back");
    let stale = encode(MAX_MESSAGE_BYTES, |o| {
        StartJoinRequest {
            parent: TaskId::EMPTY,
            source: java("j4", 19304),
            term: TERM,
        }
        .write(o)
    })
    .unwrap();
    let mut rig = stayed("lead-stale");
    assert!(rig.ask(3, START_JOIN, &stale));
    assert!(
        matches!(reply(&rig.outs(), 3), Some(Err(r)) if r.message.contains("not greater than current term")),
        "an older term is refused and the leader stays"
    );
    assert!(rig.stand.leads());
}

#[test]
fn shard_reports_are_answered_by_the_leader_and_refused_by_any_other() {
    let mut rig = stayed("lead-shards");
    assert!(rig.ask(1, STARTED, &started_body()));
    assert!(
        matches!(
            rig.outs().first(),
            Some(Out::Reply {
                request: RequestId(1),
                result: Ok(_)
            })
        ),
        "started is answered at once"
    );
    assert!(rig.ask(2, FAILURE, &failed_body()));
    assert!(
        matches!(reply(&rig.outs(), 2), Some(Ok(_))),
        "a copy of an index gone fails with no change"
    );
    assert!(rig.ask(3, FAILURE, &[1, 2, 3]));
    assert!(
        matches!(reply(&rig.outs(), 3), Some(Err(r)) if r.message.starts_with("failed to read"))
    );
    let mut extra = started_body();
    extra.push(0);
    assert!(rig.ask(4, STARTED, &extra));
    assert!(
        matches!(reply(&rig.outs(), 4), Some(Err(_))),
        "bytes left over"
    );

    let mut follower = Rig::new("lead-shards-follower");
    assert!(follower.ask(5, STARTED, &started_body()));
    let outs = follower.outs();
    let refused = failed(&outs, 5).expect("refused");
    assert_eq!(refused.kind, Some(ExceptionKind::OpenSearch(144)));
}

#[test]
fn a_data_joiner_is_checked_and_removed_once_unreachable() {
    let mut rig = stayed("lead-check");
    let d1 = data("d1", 19311);
    let outs = joined(&mut rig, &d1);
    assert!(
        sent(&outs, START_JOIN).is_empty(),
        "no Java eligible node to hand to"
    );
    assert!(rig.stand.leads());
    let checks = sent(&outs, FOLLOWER_CHECK);
    assert_eq!(
        checks.len(),
        1,
        "d1 is checked from its publication: {outs:?}"
    );
    assert_eq!(
        timeout_of(&outs, checks[0]),
        Some(std::time::Duration::from_secs(10)),
        "with the check's time-out"
    );
    rig.stand.answered(
        &mut rig.follower,
        rig.now,
        checks[0],
        Err(CallFailure::Disconnected),
    );
    let outs = rig.outs();
    assert!(
        outs.iter()
            .any(|out| matches!(out, Out::Apply(state) if !state.nodes.nodes.contains_key("d1"))),
        "an unreachable node is removed at once: {outs:?}"
    );
    rig.stand.disconnected(&mut rig.follower, rig.now, &d1);
    assert!(rig.stand.leads());
}

#[test]
fn unreadable_requests_are_refused_and_the_leader_goes_on() {
    let mut rig = stayed("lead-unreadable");
    for (id, action) in [(1, REQUEST_PRE_VOTE), (2, JOIN), (3, LEADER_CHECK)] {
        assert!(rig.ask(id, action, &[9, 9, 9]));
        assert!(
            matches!(reply(&rig.outs(), id), Some(Err(r)) if r.message.starts_with("failed to read")),
            "{action}"
        );
    }
    assert!(rig.stand.leads());
}

#[test]
fn a_publication_a_node_refused_still_commits_on_this_node_alone() {
    for (tag, refusal) in [
        (
            "lead-incompatible",
            Rejection::incompatible("no diff base".to_owned()),
        ),
        (
            "lead-refused-publish",
            Rejection::coordination("not now".to_owned()),
        ),
    ] {
        let mut rig = stayed(tag);
        let local = rig.follower.local().clone();
        let d1 = data("d1", 19311);
        assert!(rig.ask(1, JOIN, &join_body(&d1, &local, LED)));
        let validate = sent(&rig.outs(), VALIDATE_COMPRESSED_JOIN);
        rig.answer(validate[0], Vec::new());
        let publishes = sent(&rig.outs(), PUBLISH_STATE);
        rig.stand.answered(
            &mut rig.follower,
            rig.now,
            publishes[0],
            Err(CallFailure::Remote(refusal)),
        );
        let outs = rig.outs();
        assert!(
            outs.iter().any(|out| matches!(out, Out::Apply(_))),
            "the only voter commits it: {outs:?}"
        );
        assert!(rig.stand.leads(), "{tag}");
    }
}

#[test]
fn each_check_answer_goes_back_to_the_leader() {
    for (tag, answer, stays) in [
        ("lead-check-ok", Ok(Vec::new()), true),
        ("lead-check-unhealthy", Err(CallFailure::Unhealthy), false),
    ] {
        let mut rig = stayed(tag);
        let outs = joined(&mut rig, &data("d1", 19311));
        let checks = sent(&outs, FOLLOWER_CHECK);
        let result = answer.as_ref().map(Vec::as_slice).map_err(Clone::clone);
        rig.stand
            .answered(&mut rig.follower, rig.now, checks[0], result);
        let outs = rig.outs();
        let removed = outs
            .iter()
            .any(|out| matches!(out, Out::Apply(state) if !state.nodes.nodes.contains_key("d1")));
        assert_eq!(removed, !stays, "{tag}: {outs:?}");
    }
    let mut rig = stayed("lead-check-timeout");
    let outs = joined(&mut rig, &data("d1", 19311));
    let checks = sent(&outs, FOLLOWER_CHECK);
    rig.stand.answered(
        &mut rig.follower,
        rig.now,
        checks[0],
        Err(CallFailure::TimedOut),
    );
    assert!(rig.stand.leads(), "one failure is below the retry count");
}

#[path = "stand_lead_fetch_tests.rs"]
mod fetch;

#[test]
fn a_join_of_a_later_term_steps_the_leader_down_for_the_follower_to_answer() {
    let mut rig = stayed("lead-later-join");
    let local = rig.follower.local().clone();
    assert!(!rig.ask(1, JOIN, &join_body(&java("j3", 19303), &local, LED + 3)));
    assert!(!rig.stand.holds(), "the follower holds the term again");
    assert!(rig.follower.applier().votes());
}

/// A caretaker that won with a caretaker peer's vote, which is no one to
/// hand the role to; `later` sees a later term before its state commits.
fn won_with_a_caretaker(tag: &str, later: bool) -> Rig {
    let mut rig = Rig::new(tag);
    rig.fire();
    let pre_votes = sent(&rig.outs(), REQUEST_PRE_VOTE);
    rig.answer(pre_votes[0], pre_vote(TERM));
    rig.outs();
    let local = rig.follower.local().clone();
    let mut r1 = rig.j1.clone();
    announce(&mut r1);
    assert!(rig.ask(1, JOIN, &join_body(&r1, &local, LED)));
    let publishes = sent(&rig.outs(), PUBLISH_STATE);
    assert_eq!(publishes.len(), 1);
    if later {
        assert!(rig.ask(2, REQUEST_PRE_VOTE, &pre_vote_request(LED + 2)));
        rig.outs();
    }
    rig.answer(publishes[0], accepted(VERSION + 1));
    rig.outs();
    rig
}

#[test]
fn a_caretaker_with_no_one_to_hand_to_leads_unless_it_saw_a_later_term() {
    let rig = won_with_a_caretaker("lead-caretaker-peer", false);
    assert!(rig.stand.leads(), "a full leader goes on");
    let mut rig = won_with_a_caretaker("lead-later-term", true);
    assert!(
        !rig.stand.holds(),
        "the follower takes the term back to stand above it"
    );
    assert!(rig.follower.applier().votes());
    rig.stand.tick(&mut rig.follower, rig.now);
    assert!(rig.stand.next_wake().is_some(), "and stands again");
}
