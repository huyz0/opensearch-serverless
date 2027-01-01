//! `indices:admin/mapping/auto_put` (`TransportAutoPutMappingAction`),
//! served by a leading member: a data node's mapping update for the
//! fields a document added, merged by the leader's mapping task and
//! answered `AcknowledgedResponse`.
//!
//! A member that does not lead, a leader that steps down before the
//! update commits, or one whose queue is full answers
//! `NodeClosedException`: the Java's sender asks the manager it learns
//! next on that one (`retryOnMasterChange`), where a
//! `NotClusterManagerException` or `FailedToCommitClusterStateException`
//! over the wire would fail the document. Other failures go back as the
//! Java exception the manager would throw, with its causes; this port's
//! refusals as an `OpenSearchException` naming what it does not merge.

use oss_stock_coordination::{Follower, Millis, RequestId};
use oss_stock_leader::{MappingFailure, TaskFailure};
use oss_stock_mapping::{Failure, Kind};
use oss_stock_wire::mapping::{PutMappingRequest, write_acknowledged};
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::stream::Output;

use super::super::{Out, Stand};
use super::Asker;
use super::parts::{exception_of, read_entry};
use crate::profile::stock::applier::StateApplier;

/// `NodeClosedException`'s registry id.
const NODE_CLOSED: i32 = 9;
/// `ClusterManagerThrottlingException`'s registry id.
const THROTTLED: i32 = 165;
/// `IllegalArgumentException`'s and `NumberFormatException`'s stream keys.
const ILLEGAL_ARGUMENT_KEY: i32 = 6;
const NUMBER_FORMAT_KEY: i32 = 5;

impl Stand {
    /// Takes an `auto_put` to the leader, or answers it at once.
    pub(in super::super) fn auto_put(
        &mut self,
        follower: &mut Follower<StateApplier>,
        now: Millis,
        request: RequestId,
        body: &[u8],
    ) {
        let Some(lead) = self.lead.as_mut().filter(|lead| lead.leader.is_leading()) else {
            self.out.push_back(Out::Fail {
                request,
                exception: Box::new(node_closed()),
            });
            return;
        };
        match read_entry(body, "a put mapping request", PutMappingRequest::read) {
            Ok(put) => {
                let asker = Asker {
                    request,
                    shard: None,
                };
                lead.leader.auto_put_mapping(put, asker, now);
                self.lead_drain(follower, now);
            }
            Err(refused) => self.out.push_back(Out::Reply {
                request,
                result: Err(refused),
            }),
        }
    }
}

/// The answer to a mapping update.
pub(super) fn answer(request: RequestId, result: Result<bool, MappingFailure>) -> Out {
    match result {
        Ok(acknowledged) => {
            // ALLOC: one boolean.
            let mut body = Vec::with_capacity(1);
            let written = write_acknowledged(&mut Output::new(&mut body, 1), acknowledged);
            debug_assert!(written.is_ok(), "one byte fits");
            Out::Reply {
                request,
                result: Ok(body),
            }
        }
        Err(failure) => Out::Fail {
            request,
            exception: Box::new(exception(failure)),
        },
    }
}

/// The exception a mapping failure answers.
fn exception(failure: MappingFailure) -> RemoteException {
    match failure {
        MappingFailure::Task(TaskFailure::NotClusterManager | TaskFailure::FailedToCommit(_)) => {
            node_closed()
        }
        MappingFailure::Task(TaskFailure::Exception {
            exception: "ClusterManagerThrottlingException",
            message,
        }) => plain(ExceptionKind::OpenSearch(THROTTLED), message),
        MappingFailure::Task(failure) => exception_of(failure, None),
        MappingFailure::Mapping(failure) => mapping_exception(failure),
    }
}

/// The merge's exception and its causes, each as Java writes its class.
fn mapping_exception(failure: Failure) -> RemoteException {
    let kind = match failure.kind {
        Kind::MapperParsing => ExceptionKind::OpenSearch(126),
        Kind::IllegalArgument => ExceptionKind::Jdk(ILLEGAL_ARGUMENT_KEY),
        Kind::Mapper => ExceptionKind::OpenSearch(37),
        Kind::OpenSearchParse => ExceptionKind::OpenSearch(35),
        Kind::InvalidTypeName => ExceptionKind::OpenSearch(38),
        Kind::NumberFormat => ExceptionKind::Jdk(NUMBER_FORMAT_KEY),
        Kind::Unsupported => ExceptionKind::OpenSearch(68),
    };
    let mut exception = plain(kind, failure.message);
    exception.cause = failure
        .cause
        .map(|cause| Box::new(mapping_exception(*cause)));
    exception
}

fn plain(kind: ExceptionKind, message: String) -> RemoteException {
    RemoteException {
        kind: Some(kind),
        message: Some(message),
        complete: true,
        ..RemoteException::default()
    }
}

fn node_closed() -> RemoteException {
    plain(
        ExceptionKind::OpenSearch(NODE_CLOSED),
        // ALLOC: one message per refused update.
        "node closed: this node does not lead the cluster".to_owned(),
    )
}

#[cfg(test)]
#[path = "serve_mapping_tests.rs"]
mod tests;
