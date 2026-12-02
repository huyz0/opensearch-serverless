//! `_flush`, `_forcemerge` and `_cache/clear`: stock's index maintenance
//! calls, answered with stock's `_shards` body and nothing done.
//!
//! Follows `RestFlushAction`, `RestForceMergeAction` and
//! `RestClearIndicesCacheAction` (server/src/main/java/org/opensearch/rest/
//! action/admin/indices/) at huyz0/OpenSearch@49f238ed for their paths,
//! parameters and answer. Each has nothing to do here, so each is free:
//! - a flush makes acknowledged writes durable, and they already are, in the
//!   node's write log;
//! - the writer already runs its bounded merge after every commit, and a
//!   merge down to `max_num_segments` would rewrite the whole shard, its
//!   bytes put again, at one call's request;
//! - every cache is keyed by an immutable blob, so none is stale, and
//!   dropping one only buys re-reads.
//!
//! None makes a store request; an index is looked up as `_refresh` looks it
//! up, so an unknown one is 404. The index-less `/_flush` and `/_forcemerge`
//! are refused with 501: their `_shards` count would need every index, and
//! `/_refresh` has no index-less form either. `/_cache/clear` needs no count
//! of its own and is answered.

use std::sync::Arc;

use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router};

use crate::get_route::index_not_found;
use crate::route_util::refuse;
use crate::writer::WriterRole;

/// What every one of these takes about the indices it names.
const INDICES_PARAMS: [&str; 3] = ["ignore_unavailable", "allow_no_indices", "expand_wildcards"];

/// What `_flush` takes.
const FLUSH_PARAMS: &[&str] = &[
    INDICES_PARAMS[0],
    INDICES_PARAMS[1],
    INDICES_PARAMS[2],
    "force",
    "wait_if_ongoing",
];

/// What `_forcemerge` takes.
const MERGE_PARAMS: &[&str] = &[
    INDICES_PARAMS[0],
    INDICES_PARAMS[1],
    INDICES_PARAMS[2],
    "max_num_segments",
    "only_expunge_deletes",
    "flush",
    "primary_only",
    "wait_for_completion",
];

/// What `_cache/clear` takes.
const CACHE_PARAMS: &[&str] = &[
    INDICES_PARAMS[0],
    INDICES_PARAMS[1],
    INDICES_PARAMS[2],
    "query",
    "fielddata",
    "request",
    "fields",
    "file",
    "index",
];

/// The maintenance call a route answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Call {
    Flush,
    ForceMerge,
    ClearCache,
}

/// Serves the maintenance calls over a [`WriterRole`]'s index lookup.
pub struct MaintenanceService {
    role: Arc<WriterRole>,
}

impl MaintenanceService {
    /// A service looking indices up through `role`.
    #[must_use]
    pub fn new(role: Arc<WriterRole>) -> Self {
        Self { role }
    }

    fn handle(
        &self,
        call: Call,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        if call == Call::ForceMerge {
            check_merge(req)?;
        }
        let shards = match req.path_param("index") {
            Some(name) => {
                self.role
                    .index_info(&name)
                    .ok_or_else(|| index_not_found(&name))?
                    .shards
            }
            None => 0,
        };
        let body =
            format!(r#"{{"_shards":{{"total":{shards},"successful":{shards},"failed":0}}}}"#);
        resp.send(200, JSON, body.as_bytes())
    }
}

/// Refuses what stock's `ForceMergeRequest` refuses: a segment count that is
/// not a number, below -1 or 0, or one asked for beside
/// `only_expunge_deletes`.
fn check_merge(req: &Request<'_>) -> Result<(), RestError> {
    let Some(text) = req.param("max_num_segments") else {
        return Ok(());
    };
    let n: i64 = text.parse().map_err(|_| {
        RestError::illegal_argument(format!(
            "failed to parse [max_num_segments] with value [{text}] as a number"
        ))
    })?;
    if n == 0 || n < -1 {
        return Err(RestError::illegal_argument(format!(
            "max_num_segments must be -1 or at least 1, got [{n}]"
        )));
    }
    let expunge = req
        .param("only_expunge_deletes")
        .is_some_and(|v| !matches!(&*v, "false" | "0" | "off" | "no"));
    if expunge && n != -1 {
        return Err(refuse(
            400,
            "action_request_validation_exception",
            "Validation Failed: 1: cannot set only_expunge_deletes and max_num_segments at the same time;",
        ));
    }
    Ok(())
}

/// Registers `POST|GET /{index}/_flush`, `POST /{index}/_forcemerge`,
/// `POST /{index}/_cache/clear` and `POST /_cache/clear`, and refuses the
/// index-less `/_flush` and `/_forcemerge`.
///
/// # Errors
///
/// A route registered twice.
pub fn routes(router: Router, service: Arc<MaintenanceService>) -> Result<Router, RouteError> {
    let mut router = router;
    let table: [(Method, &str, &[&str], Call); 5] = [
        (Method::Post, "/{index}/_flush", FLUSH_PARAMS, Call::Flush),
        (Method::Get, "/{index}/_flush", FLUSH_PARAMS, Call::Flush),
        (
            Method::Post,
            "/{index}/_forcemerge",
            MERGE_PARAMS,
            Call::ForceMerge,
        ),
        (
            Method::Post,
            "/{index}/_cache/clear",
            CACHE_PARAMS,
            Call::ClearCache,
        ),
        (
            Method::Post,
            "/_cache/clear",
            CACHE_PARAMS,
            Call::ClearCache,
        ),
    ];
    for (method, path, params, call) in table {
        let service = Arc::clone(&service);
        router = router.route(
            method,
            path,
            params,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.handle(call, req, resp),
        )?;
    }
    let bare: [(Method, &str, &[&str]); 3] = [
        (Method::Post, "/_flush", FLUSH_PARAMS),
        (Method::Get, "/_flush", FLUSH_PARAMS),
        (Method::Post, "/_forcemerge", MERGE_PARAMS),
    ];
    for (method, path, params) in bare {
        router = router.route(
            method,
            path,
            params,
            move |_: &mut Request<'_>, _: &mut Response<'_>| -> Result<(), RestError> {
                Err(refuse(
                    501,
                    "not_implemented",
                    format!("{path} without an index is not served: name the index"),
                ))
            },
        )?;
    }
    Ok(router)
}
