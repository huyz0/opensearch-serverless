//! `GET /_tasks`, `GET /_tasks/{id}` and `POST /_tasks/{id}/_cancel`.

use std::sync::Arc;

use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router};

use oss_transport::actions::tasks::{TaskRequest, TaskResponse};

use std::time::Duration;

use super::tasks::Target;
use super::tasks_wait::{DEFAULT_TIMEOUT, wait_for};
use super::{ByQueryService, now_millis};
use crate::time_value::time_millis;

/// Answers a read or a cancel of the task `req` names: here, or by the node
/// the id names.
fn answer(
    service: &ByQueryService,
    req: &Request<'_>,
    resp: &mut Response<'_>,
    cancel: bool,
) -> Result<(), RestError> {
    let text = req
        .path_param("task_id")
        .ok_or_else(|| RestError::illegal_argument("a task id is required"))?;
    let user = req.principal().unwrap_or_default();
    let target = service.tasks.route(&text)?;
    let read = || -> Result<(u16, String), RestError> {
        let (number, remote) = match &target {
            Target::Local(number) => (*number, None),
            Target::Remote { node, number } => (*number, Some(node)),
        };
        let request = TaskRequest {
            cancel,
            number,
            actions: None,
            viewer: None,
        }
        .for_viewer(Some(user));
        let TaskResponse { status, body } = match remote {
            None => service.tasks.call_as(request, Some(user), now_millis()),
            Some(node) => service.tasks.remote(node, request)?,
        };
        Ok((status, body))
    };
    let (status, body) = match wait_of(req, cancel)? {
        Some(timeout) => wait_for(&text, timeout, read)?,
        None => read()?,
    };
    resp.send(status, JSON, body.as_bytes())
}

/// How long `GET /_tasks/{id}` waits for the task to end: none unless
/// `wait_for_completion=true`, then `timeout` (core's 30 s when not given).
fn wait_of(req: &Request<'_>, cancel: bool) -> Result<Option<Duration>, RestError> {
    if cancel {
        return Ok(None);
    }
    let wait = match req.param("wait_for_completion").as_deref() {
        None | Some("false") => false,
        Some("true") => true,
        Some(other) => {
            return Err(RestError::illegal_argument(format!(
                "Failed to parse value [{other}] as only [true] or [false] are allowed."
            )));
        }
    };
    if !wait {
        return Ok(None);
    }
    match req.param("timeout") {
        None => Ok(Some(DEFAULT_TIMEOUT)),
        Some(text) => Ok(Some(Duration::from_millis(time_millis("timeout", &text)?))),
    }
}

/// The task routes added to `router`.
///
/// # Errors
///
/// A route registered twice.
pub(super) fn routes(router: Router, service: Arc<ByQueryService>) -> Result<Router, RouteError> {
    let listing = Arc::clone(&service);
    let cancels = Arc::clone(&service);
    router
        .route(
            Method::Get,
            "/_tasks",
            &["actions", "nodes", "detailed"],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                let actions = req.param("actions");
                let all = req.param("nodes").is_some_and(|n| n == "_all");
                let detailed = match req.param("detailed").as_deref() {
                    None | Some("false") => false,
                    Some("true") => true,
                    Some(other) => {
                        return Err(RestError::illegal_argument(format!(
                            "Failed to parse value [{other}] as only [true] or [false] are allowed."
                        )));
                    }
                };
                let user = req.principal().unwrap_or_default();
                let body = if all {
                    listing
                        .tasks
                        .list_all(actions.as_deref(), detailed, Some(user), now_millis())
                } else {
                    listing
                        .tasks
                        .listing_as(actions.as_deref(), detailed, Some(user), now_millis())
                };
                resp.send(200, JSON, body.as_bytes())
            },
        )?
        .route(
            Method::Get,
            "/_tasks/{task_id}",
            &["wait_for_completion", "timeout"],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                answer(&service, req, resp, false)
            },
        )?
        .route(
            Method::Post,
            "/_tasks/{task_id}/_cancel",
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| answer(&cancels, req, resp, true),
        )
}
