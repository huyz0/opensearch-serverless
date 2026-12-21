//! Task-owner-local rate changes. A remote task id never falls back to a
//! local task with the same number.
use super::{Target, Tasks, not_found, visible};
use crate::by_query::{ByQueryService, now_millis, pace};
use oss_doc::mapping::json::write_str;
use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router};
use std::fmt::Write as _;
use std::sync::{Arc, atomic::Ordering};

pub(in crate::by_query) fn routes(
    mut router: Router,
    service: &Arc<ByQueryService>,
) -> Result<Router, RouteError> {
    for (path, action) in [
        (
            "/_reindex/{task_id}/_rethrottle",
            "indices:data/write/reindex",
        ),
        (
            "/_update_by_query/{task_id}/_rethrottle",
            "indices:data/write/update/byquery",
        ),
        (
            "/_delete_by_query/{task_id}/_rethrottle",
            "indices:data/write/delete/byquery",
        ),
    ] {
        let tasks = Arc::clone(&service.tasks);
        router = router.route(
            Method::Post,
            path,
            &["requests_per_second"],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                crate::route_util::read_body(req, 0, "rethrottle takes no request body")?;
                req.body().reserve(super::ENTRY_BYTES)?;
                let rate = pace::rate(
                    req.param("requests_per_second")
                        .as_deref()
                        .unwrap_or_default(),
                )?;
                let id = req.path_param("task_id").unwrap_or_default();
                let Target::Local(number) = tasks.route(&id)? else {
                    return Err(RestError::simple(
                        409,
                        "send rethrottle to the task owner node",
                    ));
                };
                let result =
                    tasks.rethrottle(number, action, req.principal().unwrap_or_default(), rate)?;
                resp.send(200, JSON, result.as_bytes())
            },
        )?;
    }
    Ok(router)
}

impl Tasks {
    fn rethrottle(
        &self,
        id: u64,
        action: &str,
        user: &str,
        rate: u32,
    ) -> Result<String, RestError> {
        let state = self.lock();
        // ALLOC: one short refusal mentioning a numeric id.
        let missing = || not_found(format!("no matching running task [{id}]"));
        let entry = state
            .running
            .iter()
            .find(|e| {
                e.id == id
                    && e.action == action
                    && !e.scheduled
                    && visible(e, Some(user))
                    && !e.cancel.load(Ordering::Relaxed)
            })
            .ok_or_else(missing)?;
        let progress = entry.progress.as_ref().ok_or_else(missing)?;
        progress.pace.set(rate, false);
        // ALLOC: one bounded task status, covered by ENTRY_BYTES.
        let mut out = String::from(r#"{"nodes":{"#);
        write_str(&mut out, &self.node);
        out.push_str(":{");
        out.push_str(&self.node_fields());
        out.push_str(r#","tasks":{"#);
        write_str(&mut out, &format!("{}:{id}", self.node));
        let _ = write!(out, ":{}", self.task_json(entry, now_millis(), true));
        out.push_str("}}}}");
        Ok(out)
    }
}
