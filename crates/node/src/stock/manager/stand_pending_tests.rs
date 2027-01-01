//! The pending tasks list: a leader answers its queue, a member that does
//! not lead refuses for a retry.

use oss_stock_coordination::RequestId;
use oss_stock_coordination::actions::{JOIN, PUBLISH_STATE, VALIDATE_COMPRESSED_JOIN};
use oss_stock_wire::cluster_tasks::actions::PENDING;
use oss_stock_wire::cluster_tasks::{PendingClusterTasksRequest, PendingClusterTasksResponse};
use oss_stock_wire::common::TimeValue;
use oss_transport::exception::ExceptionKind;
use oss_transport::stream::{Input, Output, TaskId};

use super::admit::{reply, stayed};
use super::{Out, Rig, TERM, java, join_body, sent};

fn asked() -> Vec<u8> {
    let mut bytes = Vec::new();
    PendingClusterTasksRequest {
        parent: TaskId::EMPTY,
        cluster_manager_timeout: TimeValue {
            duration: 30,
            unit: 3,
        },
        local: false,
    }
    .write(&mut Output::new(&mut bytes, 1 << 10))
    .unwrap();
    bytes
}

pub(super) fn failed(outs: &[Out], id: u64) -> Option<(Option<ExceptionKind>, String)> {
    outs.iter().find_map(|out| match out {
        Out::Fail { request, exception } if *request == RequestId(id) => Some((
            exception.kind.clone(),
            exception.message.clone().unwrap_or_default(),
        )),
        _ => None,
    })
}

#[test]
fn a_leader_lists_the_join_it_is_publishing() {
    let mut rig = stayed("stand-pending");
    let local = rig.follower.local().clone();
    let j3 = java("j3", 19303);
    assert!(rig.ask(1, JOIN, &join_body(&j3, &local, TERM + 1)));
    let validate = sent(&rig.outs(), VALIDATE_COMPRESSED_JOIN);
    rig.answer(validate[0], Vec::new());
    assert_eq!(sent(&rig.outs(), PUBLISH_STATE).len(), 1);
    rig.now += 7;
    assert!(rig.ask(2, PENDING, &asked()), "the stand answers it");
    let outs = rig.outs();
    let Some(Ok(body)) = reply(&outs, 2) else {
        panic!("{outs:?}");
    };
    let listed = PendingClusterTasksResponse::read(&mut Input::new(body)).unwrap();
    let [join, reroute] = listed.tasks.as_slice() else {
        panic!("the join batch and its reroute: {listed:?}");
    };
    assert_eq!(join.source, "node-join");
    assert!(join.executing, "published, not yet committed");
    assert_eq!(join.priority, 1, "URGENT, as the Java submits joins");
    assert_eq!((join.time_in_queue, join.time_in_execution), (7, 7));
    assert_eq!(reroute.source, "cluster_reroute(post-join reroute)");
    assert!(!reroute.executing);
    assert_eq!(reroute.priority, 2, "HIGH");
    assert_eq!((reroute.time_in_queue, reroute.time_in_execution), (7, 0));
    assert!(
        join.insert_order < reroute.insert_order,
        "in the queue's order"
    );
}

#[test]
fn a_member_that_does_not_lead_refuses_for_a_retry() {
    let mut rig = Rig::new("stand-pending-follow");
    assert!(rig.ask(1, PENDING, &asked()));
    let (kind, message) = failed(&rig.outs(), 1).expect("refused");
    assert_eq!(
        kind,
        Some(ExceptionKind::OpenSearch(9)),
        "NodeClosedException"
    );
    assert!(message.contains("does not lead"), "{message}");
}

#[test]
fn a_caretaker_standing_for_the_term_refuses_for_a_retry() {
    let mut rig = Rig::new("stand-pending-care");
    rig.fire();
    assert!(rig.stand.holds(), "it stands");
    assert!(!rig.stand.leads(), "a caretaker, not a full leader");
    assert!(rig.ask(1, PENDING, &asked()));
    let (kind, _) = failed(&rig.outs(), 1).expect("refused");
    assert_eq!(
        kind,
        Some(ExceptionKind::OpenSearch(9)),
        "NodeClosedException"
    );
}

#[test]
fn an_unreadable_request_is_refused_by_name() {
    let mut rig = stayed("stand-pending-bad");
    assert!(rig.ask(1, PENDING, &[1, 2]));
    let (kind, message) = failed(&rig.outs(), 1).expect("refused");
    assert_eq!(
        kind,
        Some(ExceptionKind::Jdk(6)),
        "IllegalArgumentException"
    );
    assert!(
        message.starts_with("unreadable pending tasks request"),
        "{message}"
    );
}
