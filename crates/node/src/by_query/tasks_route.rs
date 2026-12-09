//! `GET /_tasks`, `GET /_tasks/{id}` and `POST /_tasks/{id}/_cancel`.

use std::sync::Arc;

use oss_rest::{Exception, JSON, Method, Request, Response, RestError, RouteError, Router};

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
    let read_as = |cancel: bool| -> Result<(u16, String), RestError> {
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
    let wait = wait_of(req)?;
    let (status, body) = match wait {
        // A cancel answers with the task it cancelled once that task has ended: the waits read
        // it without cancelling again, and a task gone from the finished set has ended too.
        Some(timeout) if cancel => {
            let cancelled = read_as(true)?;
            if cancelled.0 != 200 {
                cancelled
            } else {
                wait_for(&text, timeout, || read_as(false))?;
                cancelled
            }
        }
        Some(timeout) => wait_for(&text, timeout, || read_as(false))?,
        None => read_as(cancel)?,
    };
    resp.send(status, JSON, body.as_bytes())
}

/// Stock DELETE parses the task number as a signed long. Split from the
/// right so a configured Rust node id can still contain a colon.
fn delete_task_id(text: &str) -> Result<(&str, i64), RestError> {
    let required = || {
        RestError::exception(
            400,
            Exception::new(
                "action_request_validation_exception",
                "Validation Failed: 1: task id is required;",
            ),
        )
    };
    if text == "unset" {
        return Err(required());
    }
    let malformed = || {
        // ALLOC: one bounded path value in a validation error.
        Exception::new(
            "illegal_argument_exception",
            format!("malformed task id {text}"),
        )
    };
    let (node, number) = text
        .rsplit_once(':')
        .ok_or_else(|| RestError::exception(400, malformed()))?;
    let number = number.parse::<i64>().map_err(|_| {
        // ALLOC: one bounded task number in the Java parse cause.
        let cause = Exception::new(
            "number_format_exception",
            format!("For input string: \"{number}\""),
        )
        .plain();
        RestError::exception(400, malformed().caused_by(cause))
    })?;
    if number == -1 {
        return Err(required());
    }
    Ok((node, number))
}

/// How long `GET /_tasks/{id}`, or a cancel, waits for the task to end: none unless
/// `wait_for_completion=true`, then `timeout` (core's 30 s when not given).
fn wait_of(req: &Request<'_>) -> Result<Option<Duration>, RestError> {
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

/// The `_cat/tasks` columns, as stock's `RestTasksAction` draws them.
const CAT_COLUMNS: [&str; 14] = [
    "id",
    "action",
    "task_id",
    "parent_task_id",
    "type",
    "start_time",
    "timestamp",
    "running_time_ns",
    "running_time",
    "node_id",
    "ip",
    "port",
    "node",
    "x_opaque_id",
];

/// The columns shown when `h` names none.
const CAT_DEFAULTS: &[&str] = &[
    "id",
    "action",
    "task_id",
    "parent_task_id",
    "type",
    "start_time",
    "timestamp",
    "running_time",
    "ip",
    "node",
];

const CAT_ALIASES: &[(&str, &str)] = &[
    ("ac", "action"),
    ("ti", "task_id"),
    ("pti", "parent_task_id"),
    ("ty", "type"),
    ("start", "start_time"),
    ("ts", "timestamp"),
    ("hms", "timestamp"),
    ("rt", "running_time_ns"),
    ("time", "running_time"),
    ("ni", "node_id"),
    ("i", "ip"),
    ("po", "port"),
    ("n", "node"),
    ("x", "x_opaque_id"),
];

/// The listing `listing` (the `_tasks` answer) as a cat table.
fn cat_table(listing: &str) -> oss_coordinator::cat::table::Table<14> {
    use oss_coordinator::cat::table::Table;
    let mut table = Table::new(CAT_COLUMNS)
        .with_defaults(CAT_DEFAULTS)
        .with_aliases(CAT_ALIASES);
    let parsed: serde_json::Value = serde_json::from_str(listing).unwrap_or_default();
    let Some(nodes) = parsed.get("nodes").and_then(|n| n.as_object()) else {
        return table;
    };
    for (node_id, node) in nodes {
        let name = node.get("name").and_then(|n| n.as_str()).unwrap_or(node_id);
        let Some(tasks) = node.get("tasks").and_then(|t| t.as_object()) else {
            continue;
        };
        for (task_id, task) in tasks {
            let text = |k: &str| task.get(k).and_then(|v| v.as_str()).map(str::to_owned);
            let number = |k: &str| task.get(k).and_then(serde_json::Value::as_u64);
            let start = number("start_time_in_millis").unwrap_or(0);
            let nanos = number("running_time_in_nanos").unwrap_or(0);
            let secs = start / 1000 % 86_400;
            // ALLOC: fourteen short cells a task, one a running task (bounded by the task table).
            table.row_opt([
                Some(task_id.rsplit(':').next().unwrap_or(task_id).to_owned()),
                text("action"),
                Some(task_id.clone()),
                Some("-".to_owned()),
                text("type"),
                Some(start.to_string()),
                Some(format!(
                    "{:02}:{:02}:{:02}",
                    secs / 3600,
                    secs / 60 % 60,
                    secs % 60
                )),
                Some(nanos.to_string()),
                Some(running(nanos)),
                Some(node_id.clone()),
                None,
                None,
                Some(name.to_owned()),
                None,
            ]);
        }
    }
    table
}

/// A duration as stock's `TimeValue` prints it: the largest unit it fills.
fn running(nanos: u64) -> String {
    match nanos {
        n if n >= 3_600_000_000_000 => format!("{:.1}h", n as f64 / 3.6e12),
        n if n >= 60_000_000_000 => format!("{:.1}m", n as f64 / 6e10),
        n if n >= 1_000_000_000 => format!("{:.1}s", n as f64 / 1e9),
        n if n >= 1_000_000 => format!("{}ms", n / 1_000_000),
        n if n >= 1_000 => format!("{}micros", n / 1_000),
        n => format!("{n}nanos"),
    }
}

/// How a task listing is laid out: `group_by` of the stock listing.
#[derive(Clone, Copy)]
enum Group {
    /// Tasks under their node (the default).
    Nodes,
    /// One flat list of tasks.
    None,
    /// Tasks keyed by id; no task has a parent, so each is a root.
    Parents,
}

impl Group {
    fn of(value: Option<&str>) -> Result<Self, RestError> {
        match value {
            None | Some("nodes") => Ok(Self::Nodes),
            Some("none") => Ok(Self::None),
            Some("parents") => Ok(Self::Parents),
            Some(other) => Err(RestError::illegal_argument(format!(
                "[group_by] must be one of [nodes], [none] or [parents] but was [{other}]"
            ))),
        }
    }

    /// `listing` (grouped by node) laid out as this grouping asks.
    fn shape(self, listing: String) -> String {
        if matches!(self, Self::Nodes) {
            return listing;
        }
        let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&listing) else {
            return listing;
        };
        let mut flat = Vec::new();
        for node in parsed
            .get("nodes")
            .and_then(|n| n.as_object())
            .into_iter()
            .flat_map(|n| n.values())
        {
            for task in node
                .get("tasks")
                .and_then(|t| t.as_object())
                .into_iter()
                .flat_map(|t| t.iter())
            {
                flat.push((task.0.clone(), task.1.clone()));
            }
        }
        let tasks = if matches!(self, Self::None) {
            serde_json::Value::Array(flat.into_iter().map(|(_, task)| task).collect())
        } else {
            serde_json::Value::Object(flat.into_iter().collect())
        };
        serde_json::json!({ "tasks": tasks }).to_string()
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
    let deletes = Arc::clone(&service);
    let cat = Arc::clone(&service);
    super::task_cancel_route::routes(router, Arc::clone(&service))?
        .route(
            Method::Get,
            "/_tasks",
            &["actions", "nodes", "detailed", "group_by"],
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
                let group = Group::of(req.param("group_by").as_deref())?;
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
                resp.send(200, JSON, group.shape(body).as_bytes())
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
            Method::Delete,
            "/_tasks/{task_id}",
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                let text = req
                    .path_param("task_id")
                    .ok_or_else(|| RestError::illegal_argument("a task id is required"))?;
                let (node, number) = delete_task_id(&text)?;
                let viewer = Some(req.principal().unwrap_or_default());
                let reply = if node == deletes.tasks.node() {
                    deletes.tasks.delete_result(number, viewer, now_millis())
                } else {
                    deletes.tasks.delete_remote_result(node, number, viewer)?
                };
                if reply.status == 200 {
                    resp.send(200, JSON, reply.body.as_bytes())
                } else {
                    resp.send_serialized_error(reply.status, reply.body.as_bytes())
                }
            },
        )?
        .route(
            Method::Get,
            "/_cat/tasks",
            &[
                "format",
                "v",
                "h",
                "s",
                "help",
                "local",
                "actions",
                "nodes",
                "detailed",
                "parent_task_id",
                "master_timeout",
                "cluster_manager_timeout",
            ],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                let user = req.principal().unwrap_or_default();
                let listing = cat.tasks.listing_as(
                    req.param("actions").as_deref(),
                    false,
                    Some(user),
                    now_millis(),
                );
                let mut table = cat_table(&listing);
                table
                    .shape(req.param("h").as_deref(), req.param("s").as_deref())
                    .map_err(RestError::illegal_argument)?;
                let verbose = crate::route_util::flag(req, "v", false);
                let format = req.param("format");
                crate::route_util::send_table(resp, &table.answer(format.as_deref(), verbose, None))
            },
        )?
        .route(
            Method::Post,
            "/_tasks/{task_id}/_cancel",
            &["wait_for_completion", "timeout", "reason"],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| answer(&cancels, req, resp, true),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_listing_becomes_one_row_a_task() {
        let listing = r#"{"nodes":{"n1":{"name":"n1","tasks":{"n1:7":{"node":"n1","id":7,"type":"transport","action":"indices:data/write/update/byquery","start_time_in_millis":3723000,"running_time_in_nanos":2500000000}}}}}"#;
        let answer = cat_table(listing).answer(None, true, None);
        let text = answer.body;
        assert!(text.starts_with("id action"), "{text}");
        let row: Vec<&str> = text
            .lines()
            .nth(1)
            .unwrap_or("")
            .split_whitespace()
            .collect();
        // The `ip` cell is unknown, so it is blank and splits away.
        assert_eq!(
            row,
            [
                "7",
                "indices:data/write/update/byquery",
                "n1:7",
                "-",
                "transport",
                "3723000",
                "01:02:03",
                "2.5s",
                "n1"
            ],
            "{text}"
        );
        let none = cat_table(r#"{"nodes":{}}"#).answer(None, false, None);
        assert!(none.body.is_empty(), "{}", none.body);
    }

    #[test]
    fn durations_print_in_their_largest_unit() {
        assert_eq!(running(500), "500nanos");
        assert_eq!(running(2_000), "2micros");
        assert_eq!(running(42_000_000), "42ms");
        assert_eq!(running(2_500_000_000), "2.5s");
        assert_eq!(running(90_000_000_000), "1.5m");
        assert_eq!(running(7_200_000_000_000), "2.0h");
    }
}
