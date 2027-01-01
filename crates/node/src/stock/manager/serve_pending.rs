//! `cluster:monitor/task` on a member that stands: the leader lists its
//! queue of cluster-state tasks, as `GET _cluster/pending_tasks` asks it
//! through a Java node. A member that does not lead refuses with
//! `NodeClosedException`, which the asking node's retry takes to the next
//! elected manager.
//!
//! Ported from `server/src/main/java/org/opensearch/action/admin/cluster/tasks/TransportPendingClusterTasksAction.java`
//! at 3.10.0.

use oss_stock_coordination::RequestId;
use oss_stock_leader::tasks::PendingTask;
use oss_stock_wire::cluster_tasks::{
    PendingClusterTask, PendingClusterTasksRequest, PendingClusterTasksResponse,
};
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::stream::{Input, Output};

use super::super::errors::ILLEGAL_STATE_KEY;
use super::serve_health::{illegal, not_leading};
use super::stand::Out;

/// The largest answer written; a longer queue is refused, not cut.
const ANSWER_LIMIT: usize = 16 << 20;

/// The answer to `request`: the queue `tasks` lists once the request
/// reads, or `None` when this member does not lead.
pub(super) fn answer(
    request: RequestId,
    body: &[u8],
    tasks: impl FnOnce() -> Option<Vec<PendingTask>>,
) -> Out {
    let result = match PendingClusterTasksRequest::read(&mut Input::new(body)) {
        Err(e) => Err(illegal(format!("unreadable pending tasks request: {e}"))),
        Ok(_) => match tasks() {
            None => Err(not_leading()),
            Some(tasks) => write(tasks),
        },
    };
    match result {
        Ok(bytes) => Out::Reply {
            request,
            result: Ok(bytes),
        },
        Err(exception) => Out::Fail {
            request,
            exception: Box::new(exception),
        },
    }
}

/// `tasks` as the Java writes them, in the queue's order.
fn write(tasks: Vec<PendingTask>) -> Result<Vec<u8>, RemoteException> {
    let count = tasks.len();
    let response = PendingClusterTasksResponse {
        // ALLOC: one entry per queued run, which the leader's queue bounds.
        tasks: tasks.into_iter().map(task).collect(),
    };
    // ALLOC: at most ANSWER_LIMIT bytes, once per request.
    let mut bytes = Vec::new();
    response
        .write(&mut Output::new(&mut bytes, ANSWER_LIMIT))
        .map_err(|_| RemoteException {
            kind: Some(ExceptionKind::Jdk(ILLEGAL_STATE_KEY)),
            // ALLOC: one message per refused request.
            message: Some(format!(
                "the {count} pending tasks take more than {ANSWER_LIMIT} bytes"
            )),
            complete: true,
            ..RemoteException::default()
        })?;
    Ok(bytes)
}

fn task(task: PendingTask) -> PendingClusterTask {
    PendingClusterTask {
        insert_order: i64::try_from(task.insert_order).unwrap_or(i64::MAX),
        priority: task.priority.byte(),
        source: task.source,
        time_in_queue: i64::try_from(task.age_ms).unwrap_or(i64::MAX),
        executing: task.executing,
        time_in_execution: i64::try_from(task.execution_ms).unwrap_or(i64::MAX),
    }
}

#[cfg(test)]
mod tests {
    use oss_stock_leader::tasks::{PendingTask, Priority};

    use super::{ANSWER_LIMIT, write};

    #[test]
    fn a_queue_past_the_answer_limit_is_refused_not_cut() {
        let task = PendingTask {
            insert_order: 1,
            priority: Priority::Normal,
            source: "s".repeat(1 << 20),
            age_ms: 0,
            executing: false,
            execution_ms: 0,
        };
        let fits = ANSWER_LIMIT / (1 << 20) - 1;
        assert!(write(vec![task.clone(); fits]).is_ok());
        let refused = write(vec![task; fits + 1]).unwrap_err();
        assert!(refused.message.unwrap().contains("take more than"), "named");
    }
}
