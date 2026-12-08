//! A task read or cancel forwarded to the node that runs the task: the
//! owner's handler, and the send side. The node is found in the leases this
//! node already holds, so a forward makes no request to the store.

use std::sync::Arc;
use std::time::Duration;

use oss_rest::RestError;
use oss_transport::actions::tasks::bulk_cancel::{
    BULK_CANCEL_ACTION, BulkCancelRequest, BulkCancelResponse,
};
use oss_transport::actions::tasks::{
    DeleteTaskResultRequest, TASK_DELETE_RESULT_ACTION, TASKS_ACTION, TaskRequest, TaskResponse,
};
use oss_transport::auth::Authenticator;
use oss_transport::client::Client;
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};

use super::node_selectors::NodeSelectors;
use super::now_millis;
use super::tasks::Tasks;
use super::tasks_wait::DEFAULT_TIMEOUT;
use crate::forward::ForwardError;
use crate::forward_call::{owner_of, signed_call};
use crate::push_link::Leases;

/// How long a forwarded task call waits for the node that runs the task.
pub const TASK_TIMEOUT: Duration = Duration::from_secs(10);

/// Answers forwarded task calls from this node's tasks. It never forwards
/// again: a call names a number on this node.
pub struct TaskHandler {
    tasks: Arc<Tasks>,
}

impl TaskHandler {
    /// A handler answering from `tasks`.
    #[must_use]
    pub fn new(tasks: Arc<Tasks>) -> Self {
        Self { tasks }
    }
}

impl Handler for TaskHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        if request.action == BULK_CANCEL_ACTION {
            return self.cancel_matching(request, out);
        }
        let failure = |error| {
            // ALLOC: one error describing a malformed internal task call.
            RemoteException::status(&format!("bad task request: {error}"), "BAD_REQUEST")
        };
        let mut input = Input::new(request.message);
        let reply = if request.action == TASK_DELETE_RESULT_ACTION {
            let call = DeleteTaskResultRequest::read(&mut input).map_err(failure)?;
            self.tasks
                .delete_result(call.number, call.viewer.as_deref(), now_millis())
        } else {
            let call = TaskRequest::read(&mut input).map_err(failure)?;
            // ALLOC: the decoded viewer, kept across the task call.
            let viewer = call.viewer.clone();
            self.tasks.call_as(call, viewer.as_deref(), now_millis())
        };
        reply.write(out).map_err(|_| {
            RemoteException::status("the answer is too large to send", "INTERNAL_SERVER_ERROR")
        })
    }
}

impl TaskHandler {
    fn cancel_matching(
        &self,
        request: &Request<'_>,
        out: &mut Output<'_>,
    ) -> Result<(), RemoteException> {
        let call = BulkCancelRequest::read(&mut Input::new(request.message)).map_err(|e| {
            // ALLOC: error path, one bounded wire-parse error.
            RemoteException::status(&format!("bad task cancellation: {e}"), "BAD_REQUEST")
        })?;
        let answer = match call {
            BulkCancelRequest::Cancel {
                number,
                actions,
                viewer,
                parent_filtered,
            } => {
                match self.tasks.cancel_matching(
                    number,
                    actions.as_deref(),
                    Some(&viewer),
                    parent_filtered,
                    now_millis(),
                ) {
                    Ok(receipt) => BulkCancelResponse {
                        response: TaskResponse {
                            status: 200,
                            body: receipt.body,
                        },
                        ids: receipt.ids,
                    }
                    .write(out),
                    Err(error) => bulk_error(error).write(out),
                }
            }
            BulkCancelRequest::Wait { mut ids, viewer } => {
                ids.sort_unstable();
                match self
                    .tasks
                    .wait_for_cancelled(&ids, Some(&viewer), DEFAULT_TIMEOUT)
                {
                    Ok(()) => BulkCancelResponse {
                        response: TaskResponse {
                            status: 200,
                            body: String::new(),
                        },
                        ids: Vec::new(),
                    }
                    .write(out),
                    Err(error) => bulk_error(error).write(out),
                }
            }
        };
        answer.map_err(|_| {
            RemoteException::status("the answer is too large to send", "INTERNAL_SERVER_ERROR")
        })
    }
}

fn bulk_error(error: RestError) -> BulkCancelResponse {
    // ALLOC: one bounded error from the task registry.
    let mut bytes = Vec::new();
    let _ = error.write_body(&mut bytes);
    BulkCancelResponse {
        response: TaskResponse {
            status: error.status(),
            body: String::from_utf8(bytes).unwrap_or_default(),
        },
        ids: Vec::new(),
    }
}

/// The call a task id of another node makes.
pub trait TaskSend: Send + Sync {
    /// Sends `request` to node `node_id` and reads its answer.
    ///
    /// # Errors
    ///
    /// [`ForwardError`]: nothing sent, or the call failed.
    fn call(&self, node_id: &str, request: TaskRequest) -> Result<TaskResponse, ForwardError>;

    /// As [`Self::call`], waiting at most `timeout` for the answer.
    ///
    /// # Errors
    ///
    /// As [`Self::call`].
    fn call_within(
        &self,
        node_id: &str,
        request: TaskRequest,
        _timeout: Duration,
    ) -> Result<TaskResponse, ForwardError> {
        self.call(node_id, request)
    }

    /// Removes the viewer's stored result for a task on another node.
    ///
    /// # Errors
    ///
    /// The owner could not be reached or its answer could not be read.
    fn delete_result(
        &self,
        _node_id: &str,
        _number: i64,
        _viewer: Option<&str>,
    ) -> Result<TaskResponse, ForwardError> {
        Err(ForwardError::BadAnswer)
    }

    /// Cancels matching tasks on the addressed owner.
    ///
    /// # Errors
    ///
    /// The owner is absent or its answer could not be read.
    fn cancel_selected(
        &self,
        _node_id: &str,
        _request: BulkCancelRequest,
        _timeout: Duration,
    ) -> Result<BulkCancelResponse, ForwardError> {
        Err(ForwardError::BadAnswer)
    }

    /// The fields that describe node `node_id` in a task listing, from its
    /// lease; none when no lease is held for it.
    fn describe(&self, _node_id: &str) -> Option<String> {
        None
    }

    /// The held nodes matched by the bulk cancellation selectors.
    fn cancel_peers(
        &self,
        nodes: Option<&str>,
        local: &str,
        admit: &mut dyn FnMut(usize) -> Result<(), RestError>,
    ) -> Result<Vec<String>, RestError> {
        let mut selectors = NodeSelectors::new(nodes);
        selectors.prepare(std::iter::empty(), local)?;
        if selectors.contains_id(local, true) {
            admit(local.len().saturating_add(size_of::<String>()))?;
            Ok(vec![local.to_owned()])
        } else {
            Ok(Vec::new())
        }
    }

    /// The nodes this node holds a lease for, itself included; none when it
    /// knows of no peers.
    fn peers(&self) -> Vec<String> {
        Vec::new()
    }
}

/// Sends task calls over the transport client, signed.
pub struct TaskForwarder<L> {
    client: Arc<Client>,
    auth: Arc<Authenticator>,
    leases: L,
}

impl<L: Leases> TaskForwarder<L> {
    /// A forwarder calling through `client`, signing with `auth`, finding
    /// nodes in `leases`.
    pub fn new(client: Arc<Client>, auth: Arc<Authenticator>, leases: L) -> Self {
        Self {
            client,
            auth,
            leases,
        }
    }
}

impl<L: Leases> TaskSend for TaskForwarder<L> {
    fn call(&self, node_id: &str, request: TaskRequest) -> Result<TaskResponse, ForwardError> {
        self.call_within(node_id, request, TASK_TIMEOUT)
    }

    fn cancel_selected(
        &self,
        node_id: &str,
        request: BulkCancelRequest,
        timeout: Duration,
    ) -> Result<BulkCancelResponse, ForwardError> {
        let (lease, address) = owner_of(&self.leases, node_id)?;
        let answer = signed_call(
            &self.client,
            &self.auth,
            BULK_CANCEL_ACTION,
            (&lease, address),
            timeout,
            16,
            |out| request.write(out),
        )?;
        BulkCancelResponse::read(&mut Input::new(answer.message()))
            .map_err(|_| ForwardError::BadAnswer)
    }

    fn describe(&self, node_id: &str) -> Option<String> {
        let leases = self.leases.current();
        let lease = leases.iter().find(|lease| lease.node_id == node_id)?;
        Some(crate::nodes_route::task_node_fields(lease))
    }

    fn cancel_peers(
        &self,
        nodes: Option<&str>,
        local: &str,
        admit: &mut dyn FnMut(usize) -> Result<(), RestError>,
    ) -> Result<Vec<String>, RestError> {
        let leases = self.leases.current();
        let live = leases.iter().filter(|lease| !lease.revoked);
        let mut selectors = NodeSelectors::new(nodes);
        selectors.prepare(live.clone(), local)?;
        let chosen = live.filter(|lease| selectors.contains(lease, local));
        let add_local = !leases.iter().any(|lease| lease.node_id == local)
            && selectors.contains_id(local, true);
        let initial = if add_local {
            local.len().saturating_add(size_of::<String>())
        } else {
            0
        };
        let bytes = chosen.clone().fold(initial, |sum, lease| {
            sum.saturating_add(lease.node_id.len())
                .saturating_add(size_of::<String>())
        });
        // ALLOC: the ID strings and bounded growth of their vector.
        admit(bytes.saturating_mul(2))?;
        let mut peers: Vec<_> = chosen.map(|lease| lease.node_id.clone()).collect();
        if add_local {
            peers.push(local.to_owned());
        }
        Ok(peers)
    }

    fn peers(&self) -> Vec<String> {
        self.leases
            .current()
            .iter()
            .map(|lease| lease.node_id.clone())
            .collect()
    }

    fn call_within(
        &self,
        node_id: &str,
        request: TaskRequest,
        timeout: Duration,
    ) -> Result<TaskResponse, ForwardError> {
        self.send(node_id, TASKS_ACTION, timeout, |out| request.write(out))
    }

    fn delete_result(
        &self,
        node_id: &str,
        number: i64,
        viewer: Option<&str>,
    ) -> Result<TaskResponse, ForwardError> {
        let request = DeleteTaskResultRequest {
            number,
            // ALLOC: at most one already bounded request identity.
            viewer: viewer.map(str::to_owned),
        };
        self.send(node_id, TASK_DELETE_RESULT_ACTION, TASK_TIMEOUT, |out| {
            request.write(out)
        })
    }
}

impl<L: Leases> TaskForwarder<L> {
    fn send(
        &self,
        node_id: &str,
        action: &'static str,
        timeout: Duration,
        write: impl FnOnce(&mut Output<'_>) -> Result<(), oss_transport::WireError>,
    ) -> Result<TaskResponse, ForwardError> {
        let (lease, address) = owner_of(&self.leases, node_id)?;
        let answer = signed_call(
            &self.client,
            &self.auth,
            action,
            (&lease, address),
            timeout,
            16,
            write,
        )?;
        TaskResponse::read(&mut Input::new(answer.message())).map_err(|_| ForwardError::BadAnswer)
    }
}
