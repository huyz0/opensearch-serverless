//! A node's answer to a task call, and the forwarding of a call to the node
//! a task id names.

use oss_rest::{Exception, RestError};
use oss_transport::actions::tasks::{TaskRequest, TaskResponse};

use super::{Entry, Tasks, not_found};
use crate::forward::ForwardError;

impl Tasks {
    /// This node's answer to `request`: what `GET /_tasks/{id}` or the
    /// cancel would send.
    pub fn call(&self, request: TaskRequest, now: u64) -> TaskResponse {
        self.call_as(request, None, now)
    }

    /// `call`, for the user `viewer`; with none (a peer's call) a task owned
    /// by a user is neither listed nor reachable.
    pub fn call_as(&self, request: TaskRequest, viewer: Option<&str>, now: u64) -> TaskResponse {
        if !request.cancel && request.number == oss_transport::actions::tasks::LIST {
            return TaskResponse {
                status: 200,
                body: self.listing_as(request.actions.as_deref(), false, viewer, now),
            };
        }
        let result = if request.cancel {
            self.cancel_as(request.number, viewer, now)
        } else {
            self.get_as(request.number, viewer, now)
        };
        task_response(result)
    }

    pub(in crate::by_query) fn delete_result(
        &self,
        number: i64,
        viewer: Option<&str>,
        now: u64,
    ) -> TaskResponse {
        task_response(self.remove_result(number, viewer, now).map(|()| {
            // ALLOC: one fixed acknowledgement.
            ACK.to_owned()
        }))
    }

    fn remove_result(&self, number: i64, viewer: Option<&str>, now: u64) -> Result<(), RestError> {
        let missing = || RestError::exception(404, missing_result(&self.node, number));
        let id = u64::try_from(number).map_err(|_| missing())?;
        let mut state = self.lock();
        Self::expire(&mut state, now);
        let owns =
            |entry: &Entry| entry.id == id && viewer.is_some() && entry.owner.as_deref() == viewer;
        if state.running.iter().any(owns) {
            // ALLOC: a bounded message containing the node name and task number.
            return Err(RestError::exception(
                409,
                Exception::new(
                    "status_exception",
                    format!(
                        "task [{}:{number}] is still running and cannot be deleted; use the cancel tasks API to cancel running tasks",
                        self.node
                    ),
                ),
            ));
        }
        let position = state.kept.iter().position(owns);
        let Some(position) = position else {
            return Err(missing());
        };
        state.kept.remove(position);
        Ok(())
    }

    pub(in crate::by_query) fn delete_remote_result(
        &self,
        node: &str,
        number: i64,
        viewer: Option<&str>,
    ) -> Result<TaskResponse, RestError> {
        let missing = || {
            let cause = missing_result(node, number);
            // ALLOC: one stock exception message and its cause, on failure.
            RestError::exception(404, Exception::new(
                "resource_not_found_exception",
                format!("task [{node}:{number}] belongs to the node [{node}] which isn't part of the cluster and there is no record of the task"),
            ).caused_by(cause))
        };
        let forward = self.forward.get().ok_or_else(missing)?;
        match forward.delete_result(node, number, viewer) {
            Ok(answer) => Ok(answer),
            Err(ForwardError::NoPeer | ForwardError::Gone) => Err(missing()),
            // ALLOC: one error message when deletion did not get a transport answer.
            Err(error) => Err(RestError::simple(
                503,
                format!("the node holding the task did not answer: {error}"),
            )),
        }
    }

    /// Asks node `node` to answer `request`, for a task id that names it.
    ///
    /// # Errors
    ///
    /// 404 when no forwarding is wired or no live node holds the id's node,
    /// 503 when the call failed.
    pub(in crate::by_query) fn remote(
        &self,
        node: &str,
        request: TaskRequest,
    ) -> Result<TaskResponse, RestError> {
        let number = request.number;
        let gone = || {
            // ALLOC: error path; one message.
            not_found(format!(
                "task [{node}:{number}] belongs to node [{node}], which this node cannot reach"
            ))
        };
        let Some(forward) = self.forward.get() else {
            return Err(gone());
        };
        match forward.call(node, request) {
            Ok(answer) => Ok(answer),
            Err(ForwardError::NoPeer | ForwardError::Gone) => Err(gone()),
            Err(error) => Err(RestError::simple(
                503,
                // ALLOC: error path; one message.
                format!("the node holding the task did not answer: {error}"),
            )),
        }
    }
}

const ACK: &str = r#"{"acknowledged":true}"#;

fn missing_result(node: &str, number: i64) -> Exception {
    // ALLOC: one error with the node and task id.
    Exception::new(
        "resource_not_found_exception",
        format!("task [{node}:{number}] isn't running and hasn't stored its results"),
    )
}

fn task_response(result: Result<String, RestError>) -> TaskResponse {
    match result {
        Ok(body) => TaskResponse { status: 200, body },
        Err(error) => {
            // ALLOC: one REST error carrying a bounded task id and at most one cause.
            let mut out = Vec::new();
            let _ = error.write_body(&mut out);
            TaskResponse {
                status: error.status(),
                body: String::from_utf8(out).unwrap_or_default(),
            }
        }
    }
}

/// Whether `viewer` may see `entry`: any task without an owner, and an owned
/// one only for its owner.
pub(super) fn visible(entry: &Entry, viewer: Option<&str>) -> bool {
    match &entry.owner {
        None => true,
        Some(owner) => viewer == Some(owner.as_str()),
    }
}
