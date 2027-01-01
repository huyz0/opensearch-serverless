//! The full leader's small parts: the room it holds states in, its id
//! sources, and at its wire the reports it reads and the Java exceptions
//! its answers are.

use oss_stock_cluster_state::ClusterState;
use oss_stock_coordination::wire::{Rejection, RejectionKind};
use oss_stock_coordination::{CallFailure, RequestId};
use oss_stock_leader::{SendFailure, StateBudget, TaskFailure};
use oss_stock_wire::cluster_shard::actions::{FAILURE, STARTED};
use oss_stock_wire::shard::ShardId;
use oss_transport::exception::{
    ExceptionIndex, ExceptionKind, ExceptionShard, RemoteException, SetOn,
};
use oss_transport::stream::Input;

use super::super::{Out, unreadable};
use super::HELD_STATES;
use crate::profile::stock::applier::StateApplier;
use crate::profile::stock::manager::{DirFiles, Voter, accepted_of};
use oss_stock_coordination::Follower;
use oss_stock_manager::{DiskPersistedState, PersistedState};

/// The room a leader reserves for the states it publishes, counted in
/// states: each is at most the state limit.
#[derive(Default)]
pub(super) struct Held(Vec<i64>);

impl StateBudget for Held {
    fn reserve(&mut self, state: &ClusterState) -> Result<(), String> {
        if self.0.len() >= HELD_STATES {
            return Err(format!(
                "this node holds at most [{HELD_STATES}] cluster states"
            ));
        }
        self.0.push(state.version);
        Ok(())
    }

    fn release(&mut self, version: i64) {
        self.0.retain(|held| *held != version);
    }
}

/// New allocation and batch ids, as Java's `UUIDs.randomBase64UUID`.
pub(super) struct UuidIds(pub(super) Box<dyn FnMut() -> String + Send>);

impl oss_stock_allocation::AllocationIds for UuidIds {
    fn next_id(&mut self) -> String {
        (self.0)()
    }
}

pub(in super::super) fn wall_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Registry ids of the Java exceptions a leader answers with.
const NODE_CLOSED: i32 = 9;
const NOT_CLUSTER_MANAGER: i32 = 144;
const FAILED_TO_COMMIT: i32 = 140;
const EVENT_TIMEOUT: i32 = 116;
const INDEX_NOT_FOUND: i32 = 16;
const NO_LONGER_PRIMARY: i32 = 142;
const NODE_DECOMMISSIONED: i32 = 164;
const CLUSTER_MANAGER_THROTTLING: i32 = 165;
const SNAPSHOT_IN_PROGRESS: i32 = 151;
/// `OpenSearchException` itself, for a name with no registry id here.
const OPENSEARCH: i32 = 68;
/// The stream's keys for `IllegalArgumentException` and `IllegalStateException`.
const ILLEGAL_ARGUMENT_KEY: i32 = 6;
const ILLEGAL_STATE_KEY: i32 = 14;

/// Whether `action` is a shard's started or failed report.
pub(in super::super) fn is_shard_report(action: &str) -> bool {
    action == STARTED || action == FAILURE
}

/// The registry entry of a Java exception named by its simple class name.
fn named(exception: &str) -> ExceptionKind {
    match exception {
        "IllegalArgumentException" => ExceptionKind::Jdk(ILLEGAL_ARGUMENT_KEY),
        "IllegalStateException" => ExceptionKind::Jdk(ILLEGAL_STATE_KEY),
        "IndexNotFoundException" => ExceptionKind::OpenSearch(INDEX_NOT_FOUND),
        "NoLongerPrimaryShardException" => ExceptionKind::OpenSearch(NO_LONGER_PRIMARY),
        "NodeDecommissionedException" => ExceptionKind::OpenSearch(NODE_DECOMMISSIONED),
        "SnapshotInProgressException" => ExceptionKind::OpenSearch(SNAPSHOT_IN_PROGRESS),
        _ => ExceptionKind::OpenSearch(OPENSEARCH),
    }
}

/// A metadata task's failure as the node that forwarded the request reads
/// it. Java's manager itself retries one that stopped leading or did not
/// commit; here the sender does, and it retries a forwarded request on
/// `NodeClosedException` only.
pub(super) fn admin_exception_of(failure: TaskFailure) -> RemoteException {
    let retried = matches!(
        failure,
        TaskFailure::NotClusterManager | TaskFailure::FailedToCommit(_)
    );
    let mut exception = exception_of(failure, None);
    if retried {
        exception.kind = Some(ExceptionKind::OpenSearch(NODE_CLOSED));
        // ALLOC: one message per failed task.
        exception.message = exception.message.map(|m| format!("node closed: {m}"));
    }
    exception
}

/// A metadata executor's refusal, with its index and its cause.
fn refusal(failure: oss_stock_metadata::Failure) -> RemoteException {
    RemoteException {
        kind: Some(named(failure.kind.java_class())),
        message: Some(failure.message),
        cause: failure.cause.map(|cause| {
            Box::new(RemoteException {
                kind: Some(named(cause.class)),
                message: Some(cause.message),
                complete: true,
                ..RemoteException::default()
            })
        }),
        set_on: failure.index.map(|index| {
            Box::new(SetOn::Index(ExceptionIndex {
                name: index.name,
                uuid: index.uuid,
            }))
        }),
        complete: true,
        ..RemoteException::default()
    }
}

/// A task's failure as the Java exception its sender reads, set on
/// `shard` when there is one.
pub(in super::super) fn exception_of(
    failure: TaskFailure,
    shard: Option<&ShardId>,
) -> RemoteException {
    let (kind, message) = match failure {
        TaskFailure::NotClusterManager => (
            ExceptionKind::OpenSearch(NOT_CLUSTER_MANAGER),
            "no longer cluster-manager".to_owned(),
        ),
        TaskFailure::FailedToCommit(message) => {
            (ExceptionKind::OpenSearch(FAILED_TO_COMMIT), message)
        }
        TaskFailure::TimedOut { timeout_ms } => (
            ExceptionKind::OpenSearch(EVENT_TIMEOUT),
            // ALLOC: one message per timed-out task.
            format!("failed to process cluster event within {timeout_ms}ms"),
        ),
        TaskFailure::Refused(message) => (ExceptionKind::Jdk(ILLEGAL_STATE_KEY), message),
        TaskFailure::Throttled(message) => (
            ExceptionKind::OpenSearch(CLUSTER_MANAGER_THROTTLING),
            message,
        ),
        TaskFailure::Metadata(failure) => return refusal(*failure),
        TaskFailure::Exception { exception, message } => (named(exception), message),
    };
    // Only Java's `NoLongerPrimaryShardException` is set on its shard.
    let set_on = shard
        .filter(|_| kind == ExceptionKind::OpenSearch(NO_LONGER_PRIMARY))
        .map(|shard| {
            Box::new(SetOn::Shard(ExceptionShard {
                // ALLOC: the shard's names, once per answer naming it.
                index: shard.index.name.clone(),
                uuid: shard.index.uuid.clone(),
                shard: shard.id,
            }))
        });
    RemoteException {
        kind: Some(kind),
        message: Some(message),
        set_on,
        complete: true,
        ..RemoteException::default()
    }
}

/// `NotClusterManagerException` for a request only the manager serves.
pub(in super::super) fn not_cluster_manager(request: RequestId) -> Out {
    Out::Fail {
        request,
        exception: Box::new(exception_of(TaskFailure::NotClusterManager, None)),
    }
}

pub(super) fn send_failure(failure: CallFailure) -> SendFailure {
    match failure {
        CallFailure::Remote(Rejection {
            kind: RejectionKind::IncompatibleVersion,
            message,
        }) => SendFailure::Incompatible(message),
        other => SendFailure::Other(failure_text(&other)),
    }
}

pub(super) fn failure_text(failure: &CallFailure) -> String {
    match failure {
        CallFailure::Remote(rejection) => rejection.message.clone(),
        // ALLOC: one message per failed call.
        other => format!("{other:?}"),
    }
}

/// A shard report read whole, or the refusal of one that does not read.
pub(super) fn read_entry<T>(
    body: &[u8],
    what: &'static str,
    read: impl FnOnce(&mut Input<'_>) -> Result<T, oss_stock_wire::Error>,
) -> Result<T, Rejection> {
    let mut input = Input::new(body);
    let entry = read(&mut input).map_err(|e| Rejection {
        kind: RejectionKind::IllegalState,
        // ALLOC: one message per unreadable request.
        message: format!("failed to read the request: {e}"),
    })?;
    input.finish(what).map_err(|e| unreadable(&e))?;
    Ok(entry)
}
/// Gives the persisted state back to the follower, as the disk holds it.
pub(super) fn give_back(
    follower: &mut Follower<StateApplier>,
    persisted: DiskPersistedState<DirFiles>,
    last_join: Option<oss_stock_coordination::wire::Join>,
) {
    let term = persisted.current_term();
    let accepted = accepted_of(persisted.last_accepted());
    follower
        .applier_mut()
        .give_voter(Voter::from_state(persisted));
    follower.resume(term, accepted, last_join);
}

impl super::super::Stand {
    /// What a health answer reports of the leader at `now`: the tasks
    /// pending, the longest wait of one not yet executing in milliseconds,
    /// and the shards whose data is being fetched; nothing while it does
    /// not lead.
    pub(crate) fn load(&self, now: oss_stock_coordination::Millis) -> (usize, u64, usize) {
        self.lead.as_ref().map_or((0, 0, 0), |lead| {
            let (pending, waited) = lead.leader.task_load(now);
            (pending, waited, lead.allocation().in_flight())
        })
    }
}

#[cfg(test)]
mod tests {
    use oss_stock_wire::shard::Index;

    use super::*;

    fn shard() -> ShardId {
        ShardId {
            index: Index {
                name: "i".into(),
                uuid: "u".into(),
            },
            id: 2,
        }
    }

    #[test]
    fn each_task_failure_is_the_java_exception_its_sender_reads() {
        let cases = [
            (
                TaskFailure::NotClusterManager,
                ExceptionKind::OpenSearch(144),
            ),
            (
                TaskFailure::FailedToCommit("f".into()),
                ExceptionKind::OpenSearch(140),
            ),
            (
                TaskFailure::TimedOut { timeout_ms: 5 },
                ExceptionKind::OpenSearch(116),
            ),
            (TaskFailure::Refused("r".into()), ExceptionKind::Jdk(14)),
            (
                TaskFailure::Throttled("t".into()),
                ExceptionKind::OpenSearch(165),
            ),
            (
                TaskFailure::Metadata(Box::new(oss_stock_metadata::Failure {
                    kind: oss_stock_metadata::Kind::IndexNotFound,
                    message: "no such index [a]".into(),
                    index: None,
                    cause: None,
                })),
                ExceptionKind::OpenSearch(16),
            ),
        ];
        for (failure, kind) in cases {
            let e = exception_of(failure, None);
            assert_eq!(e.kind, Some(kind));
            assert!(e.complete);
        }
        let named = [
            ("IllegalArgumentException", ExceptionKind::Jdk(6)),
            ("IllegalStateException", ExceptionKind::Jdk(14)),
            ("IndexNotFoundException", ExceptionKind::OpenSearch(16)),
            (
                "NoLongerPrimaryShardException",
                ExceptionKind::OpenSearch(142),
            ),
            (
                "SnapshotInProgressException",
                ExceptionKind::OpenSearch(151),
            ),
            (
                "NodeDecommissionedException",
                ExceptionKind::OpenSearch(164),
            ),
            ("SomethingElse", ExceptionKind::OpenSearch(68)),
        ];
        for (exception, kind) in named {
            let e = exception_of(
                TaskFailure::Exception {
                    exception,
                    message: "m".into(),
                },
                None,
            );
            assert_eq!((e.kind, e.message.as_deref()), (Some(kind), Some("m")));
        }
        let timed = exception_of(TaskFailure::TimedOut { timeout_ms: 5 }, None);
        assert_eq!(
            timed.message.as_deref(),
            Some("failed to process cluster event within 5ms")
        );
    }

    #[test]
    fn a_metadata_task_s_failure_is_retried_or_names_its_index_and_cause() {
        for failure in [
            TaskFailure::NotClusterManager,
            TaskFailure::FailedToCommit("no quorum".into()),
        ] {
            let e = admin_exception_of(failure);
            assert_eq!(e.kind, Some(ExceptionKind::OpenSearch(9)), "{e:?}");
            assert!(e.message.unwrap().starts_with("node closed: "));
        }
        let late = admin_exception_of(TaskFailure::TimedOut { timeout_ms: 5 });
        assert_eq!(late.kind, Some(ExceptionKind::OpenSearch(116)));
        let e = admin_exception_of(TaskFailure::Metadata(Box::new(
            oss_stock_metadata::Failure {
                kind: oss_stock_metadata::Kind::IndexNotFound,
                message: "no such index [a]".into(),
                index: Some(oss_stock_cluster_state::customs::common::Index {
                    name: "a".into(),
                    uuid: "u".into(),
                }),
                cause: Some(oss_stock_metadata::Cause {
                    class: "IllegalStateException",
                    message: "why".into(),
                }),
            },
        )));
        let index = e.index().expect("its index");
        assert_eq!((index.name.as_str(), index.uuid.as_str()), ("a", "u"));
        let cause = e.cause.expect("its cause");
        assert_eq!(cause.kind, Some(ExceptionKind::Jdk(14)));
        assert_eq!(cause.message.as_deref(), Some("why"));
        assert!(cause.complete);
    }

    #[test]
    fn a_no_longer_primary_answer_names_its_shard_and_a_jdk_one_does_not() {
        let failure = |exception| TaskFailure::Exception {
            exception,
            message: "m".into(),
        };
        let e = exception_of(failure("NoLongerPrimaryShardException"), Some(&shard()));
        let named = e.shard().expect("the shard");
        assert_eq!(
            (named.index.as_str(), named.uuid.as_str(), named.shard),
            ("i", "u", 2)
        );
        let e = exception_of(failure("IllegalStateException"), Some(&shard()));
        assert!(e.shard().is_none(), "a JDK exception carries no metadata");
    }

    #[test]
    fn only_shard_reports_are_shard_reports() {
        assert!(is_shard_report(STARTED));
        assert!(is_shard_report(FAILURE));
        assert!(!is_shard_report(oss_stock_coordination::actions::JOIN));
        assert!(matches!(
            not_cluster_manager(RequestId(3)),
            Out::Fail { request: RequestId(3), exception } if exception.kind == Some(ExceptionKind::OpenSearch(144))
        ));
    }
}
