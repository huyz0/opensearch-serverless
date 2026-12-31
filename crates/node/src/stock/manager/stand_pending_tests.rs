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

fn failed(outs: &[Out], id: u64) -> Option<(Option<ExceptionKind>, String)> {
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
    let Some(lead) = rig.stand.lead.as_ref() else {
        panic!("it leads");
    };
    let queue = lead.leader.pending_tasks(rig.now);
    assert!(!queue.is_empty(), "the join batch is executing");
    assert_eq!(listed.tasks.len(), queue.len());
    for (wire, task) in listed.tasks.iter().zip(&queue) {
        assert_eq!(wire.source, task.source);
        assert_eq!(wire.insert_order, task.insert_order);
        assert_eq!(wire.priority, task.priority.byte());
        assert_eq!(wire.executing, task.executing);
        assert_eq!(wire.time_in_queue, i64::try_from(task.age_ms).unwrap());
        assert_eq!(
            wire.time_in_execution,
            i64::try_from(task.execution_ms).unwrap()
        );
    }
    assert!(
        listed
            .tasks
            .iter()
            .any(|t| t.executing && t.time_in_execution >= 7)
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
