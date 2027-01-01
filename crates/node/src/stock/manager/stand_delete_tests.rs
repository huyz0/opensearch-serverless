//! An index delete through the standing machine: a leader deletes it and
//! answers once it applied the state; any other member refuses for a retry.

use oss_stock_coordination::actions::{JOIN, PUBLISH_STATE, START_JOIN, VALIDATE_COMPRESSED_JOIN};
use oss_stock_coordination::wire::{MAX_MESSAGE_BYTES, StartJoinRequest, encode};
use oss_stock_wire::common::TimeValue;
use oss_stock_wire::index_delete::{ACTION, DeleteIndexRequest};
use oss_transport::exception::ExceptionKind;
use oss_transport::stream::{Output, TaskId};

use super::admit::{leading, reply, stayed};
use super::pending::failed;
use super::{Out, Rig, TERM, java, join_body, sent};
use crate::profile::stock::rest::health::compute::tests::recorded;

fn body(request: &DeleteIndexRequest) -> Vec<u8> {
    let mut bytes = Vec::new();
    request
        .write(&mut Output::new(&mut bytes, 1 << 10))
        .unwrap();
    bytes
}

fn delete(names: &[&str]) -> Vec<u8> {
    body(&DeleteIndexRequest::new(
        names.iter().map(|&n| n.to_owned()).collect(),
    ))
}

/// A leader of a state holding one recorded index, and the index's name.
fn with_index(tag: &str) -> (Rig, String) {
    let from = recorded(16);
    let name = from.metadata.indices.keys().next().unwrap().clone();
    let index = from.metadata.indices.get(&name).unwrap().clone();
    let held = name.clone();
    let rig = Rig::with_state(tag, &[], move |state| {
        state.metadata.indices.insert(held, index);
    });
    (leading(rig), name)
}

fn applied(outs: &[Out]) -> Option<&oss_stock_cluster_state::ClusterState> {
    outs.iter().rev().find_map(|out| match out {
        Out::Apply(state) => Some(state.as_ref()),
        _ => None,
    })
}

#[test]
fn a_leader_deletes_an_index_then_acknowledges_it() {
    let (mut rig, name) = with_index("delete-one");
    assert!(rig.ask(1, ACTION, &delete(&[&name])), "the stand takes it");
    let outs = rig.outs();
    let state = applied(&outs).expect("a state without it");
    assert!(state.metadata.indices.get(&name).is_none());
    assert_eq!(reply(&outs, 1), Some(&Ok(vec![1])), "{outs:?}");
    let apply = outs.iter().position(|o| matches!(o, Out::Apply(_)));
    let answer = outs.iter().position(|o| matches!(o, Out::Reply { .. }));
    assert!(apply < answer, "answered once applied here: {outs:?}");
    assert!(rig.ask(2, ACTION, &delete(&[&name])));
    let (kind, message) = failed(&rig.outs(), 2).expect("it is gone");
    assert_eq!(kind, Some(ExceptionKind::OpenSearch(16)));
    assert_eq!(message, format!("no such index [{name}]"));
}

#[test]
fn a_delete_of_nothing_is_acknowledged_without_a_task() {
    let mut rig = stayed("delete-none");
    assert!(rig.ask(1, ACTION, &delete(&["none-*"])));
    let outs = rig.outs();
    assert_eq!(reply(&outs, 1), Some(&Ok(vec![1])), "{outs:?}");
    assert!(applied(&outs).is_none(), "no state made");
}

#[test]
fn a_member_that_does_not_lead_refuses_a_delete_for_a_retry() {
    let mut rig = Rig::new("delete-follow");
    assert!(rig.ask(1, ACTION, &delete(&["a"])));
    let (kind, message) = failed(&rig.outs(), 1).expect("refused");
    assert_eq!(kind, Some(ExceptionKind::OpenSearch(9)));
    assert!(message.contains("does not lead"), "{message}");
}

/// A leader publishing a joiner's state with a delete queued behind it.
fn queued(tag: &str, request: &DeleteIndexRequest) -> Rig {
    let (mut rig, name) = with_index(tag);
    let local = rig.follower.local().clone();
    assert!(rig.ask(1, JOIN, &join_body(&java("j3", 19303), &local, TERM + 1)));
    let validate = sent(&rig.outs(), VALIDATE_COMPRESSED_JOIN);
    rig.answer(validate[0], Vec::new());
    assert_eq!(sent(&rig.outs(), PUBLISH_STATE).len(), 1);
    let request = DeleteIndexRequest {
        indices: vec![name],
        ..request.clone()
    };
    assert!(rig.ask(2, ACTION, &body(&request)));
    let outs = rig.outs();
    assert!(reply(&outs, 2).is_none() && failed(&outs, 2).is_none());
    rig
}

#[test]
fn a_delete_queued_when_the_leader_steps_down_is_refused_for_a_retry() {
    let mut rig = queued("delete-down", &DeleteIndexRequest::new(vec![]));
    let later = encode(MAX_MESSAGE_BYTES, |o| {
        StartJoinRequest {
            parent: TaskId::EMPTY,
            source: java("j4", 19304),
            term: TERM + 6,
        }
        .write(o)
    })
    .unwrap();
    assert!(!rig.ask(3, START_JOIN, &later), "the follower answers it");
    let (kind, message) = failed(&rig.outs(), 2).expect("refused");
    assert_eq!(kind, Some(ExceptionKind::OpenSearch(9)), "{message}");
}

#[test]
fn a_delete_waits_in_the_queue_no_longer_than_its_manager_time_out() {
    let mut rig = queued(
        "delete-late",
        &DeleteIndexRequest {
            cluster_manager_timeout: TimeValue::millis(50),
            ..DeleteIndexRequest::new(vec![])
        },
    );
    rig.now += 50;
    rig.stand.tick(&mut rig.follower, rig.now);
    let (kind, _) = failed(&rig.outs(), 2).expect("timed out");
    assert_eq!(kind, Some(ExceptionKind::OpenSearch(116)));
}
