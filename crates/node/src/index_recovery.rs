//! `GET [/{index}]/_recovery` and `GET [/{index}]/_shard_stores`, in the
//! shape of `RecoveryResponse` and `IndicesShardStoresResponse`
//! (server/src/main/java/org/opensearch/action/admin/indices/) at 3.10.0
//! (docs/specs/recovery-shard-stores).
//!
//! Any node reads any shard from the store, so no copy is ever recovered and
//! none is unassigned: both answer that there is nothing to report. A
//! literally named index is resolved, so a missing one is 404 as in stock; a
//! pattern is never expanded, since its matches would change nothing.

use std::sync::Arc;

use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router};

use crate::cat_route::{CatService, DESCRIPTOR_BUFFER};
use crate::route_util::flag;

#[path = "index_segments.rs"]
mod index_segments;

/// What the routes take: `ignore_unavailable`, and the hints stock reads
/// that change nothing here.
const PARAMS: &[&str] = &[
    "detailed",
    "active_only",
    "status",
    "expand_wildcards",
    "ignore_unavailable",
    "allow_no_indices",
];

impl CatService {
    /// Answers `body` once every index the path names literally is found, unless
    /// `ignore_unavailable`.
    fn nothing_to_report(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        body: &[u8],
    ) -> Result<(), RestError> {
        let tolerant = flag(req, "ignore_unavailable", false);
        let index = req.path_param("index").map(|i| i.into_owned());
        // Only a literal name can be missing: a pattern or `_all` that
        // matches nothing answers the same, so it is never resolved.
        // ALLOC: the path's literal names, bounded by the path.
        let literal: Vec<&str> = index
            .as_deref()
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|n| !n.is_empty() && !n.contains('*') && *n != "_all")
            .collect();
        if !tolerant && !literal.is_empty() {
            req.body().reserve(DESCRIPTOR_BUFFER)?;
            // ALLOC: one buffer a request, DESCRIPTOR_BUFFER, reserved above.
            let mut buf = vec![0u8; DESCRIPTOR_BUFFER];
            self.each_named(&literal.join(","), &mut buf, &mut |_| Ok(()))?;
        }
        resp.send(200, JSON, body)
    }
}

/// Registers the four paths, and the [`index_segments`] ones.
///
/// # Errors
///
/// A route registered twice.
pub(crate) fn routes(router: Router, service: &Arc<CatService>) -> Result<Router, RouteError> {
    let mut router = router;
    for (path, body) in [
        ("/_recovery", &b"{}"[..]),
        ("/{index}/_recovery", &b"{}"[..]),
        ("/_shard_stores", &b"{\"indices\":{}}"[..]),
        ("/{index}/_shard_stores", &b"{\"indices\":{}}"[..]),
    ] {
        let service = Arc::clone(service);
        router = router.route(
            Method::Get,
            path,
            PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                service.nothing_to_report(req, resp, body)
            },
        )?;
    }
    index_segments::routes(router, service)
}
