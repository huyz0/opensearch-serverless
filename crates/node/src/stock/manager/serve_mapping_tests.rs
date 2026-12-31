//! Compiled only under `#[cfg(test)]`.

use oss_stock_coordination::RequestId;
use oss_stock_leader::{MappingFailure, TaskFailure};
use oss_stock_mapping::{Failure, Kind};
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::stream::{Input, Output};

use super::super::super::Out;
use super::answer;

fn failed(result: Result<bool, MappingFailure>) -> RemoteException {
    match answer(RequestId(7), result) {
        Out::Fail { request, exception } => {
            assert_eq!(request, RequestId(7));
            *exception
        }
        _ => panic!("a failure answers a failure"),
    }
}

#[test]
fn an_acknowledgement_is_one_boolean() {
    for acknowledged in [false, true] {
        let Out::Reply { result, .. } = answer(RequestId(1), Ok(acknowledged)) else {
            panic!("an answer");
        };
        assert_eq!(result.unwrap(), [u8::from(acknowledged)]);
    }
}

#[test]
fn failures_the_sender_retries_on_answer_node_closed() {
    for failure in [
        TaskFailure::NotClusterManager,
        TaskFailure::FailedToCommit("full".into()),
    ] {
        let exception = failed(Err(MappingFailure::Task(failure)));
        assert_eq!(exception.kind, Some(ExceptionKind::OpenSearch(9)));
    }
    let throttled = failed(Err(MappingFailure::Task(TaskFailure::Exception {
        exception: "ClusterManagerThrottlingException",
        message: "Throttling Exception : Limit exceeded for put-mapping".into(),
    })));
    assert_eq!(throttled.kind, Some(ExceptionKind::OpenSearch(165)));
    let missing = failed(Err(MappingFailure::Task(TaskFailure::Exception {
        exception: "IndexNotFoundException",
        message: "no such index [i]".into(),
    })));
    assert_eq!(missing.kind, Some(ExceptionKind::OpenSearch(16)));
}

#[test]
fn a_merge_failure_keeps_each_class_and_cause_and_writes() {
    let kinds = [
        (Kind::MapperParsing, ExceptionKind::OpenSearch(126)),
        (Kind::IllegalArgument, ExceptionKind::Jdk(6)),
        (Kind::Mapper, ExceptionKind::OpenSearch(37)),
        (Kind::OpenSearchParse, ExceptionKind::OpenSearch(35)),
        (Kind::InvalidTypeName, ExceptionKind::OpenSearch(38)),
        (Kind::NumberFormat, ExceptionKind::Jdk(5)),
        (Kind::Unsupported, ExceptionKind::OpenSearch(68)),
    ];
    for (kind, expected) in kinds {
        let mut failure = Failure::new(kind, "outer");
        failure.cause = Some(Box::new(Failure::new(Kind::IllegalArgument, "inner")));
        let exception = failed(Err(MappingFailure::Mapping(failure)));
        assert_eq!(exception.kind, Some(expected.clone()));
        assert_eq!(exception.message.as_deref(), Some("outer"));
        let cause = exception.cause.as_deref().unwrap();
        assert_eq!(
            (cause.kind.clone(), cause.message.as_deref()),
            (Some(ExceptionKind::Jdk(6)), Some("inner"))
        );
        let mut bytes = Vec::new();
        exception.write(&mut Output::new(&mut bytes, 4096)).unwrap();
        let read = RemoteException::read(&mut Input::new(&bytes))
            .unwrap()
            .unwrap();
        assert_eq!(read.kind, Some(expected));
    }
}
