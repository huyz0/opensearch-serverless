//! A node's answer to a task call, and the forwarding of a call to the node
//! a task id names.

use oss_rest::RestError;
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
        match result {
            Ok(body) => TaskResponse { status: 200, body },
            Err(error) => {
                let mut out = Vec::new();
                let _ = error.write_body(&mut out);
                TaskResponse {
                    status: error.status(),
                    body: String::from_utf8(out).unwrap_or_default(),
                }
            }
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

/// Whether `viewer` may see `entry`: any task without an owner, and an owned
/// one only for its owner.
pub(super) fn visible(entry: &Entry, viewer: Option<&str>) -> bool {
    match &entry.owner {
        None => true,
        Some(owner) => viewer == Some(owner.as_str()),
    }
}
