//! Explicit repository cleanup for the native snapshot marker layout.

use std::sync::Arc;

use oss_coordinator::snapshot_admin::{check_name, repository_missing};
use oss_format::{MAX_REPOSITORY_RECORD_BYTES, MAX_SNAPSHOT_RECORD_BYTES};
use oss_meta::MAX_SNAPSHOT_MARKERS;
use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router};

use super::{SnapshotService, failed, status, write_failed};
use crate::route_util::{refuse, refused};

const PARAMS: &[&str] = &["timeout", "cluster_manager_timeout", "master_timeout"];
// One listed key can use the entire S3 key limit. Include the key's table
// entry, its borrowed candidate, and the small derived keys.
const MARKER_BYTES: usize = 2 << 10;

pub(super) fn route(router: Router, service: &Arc<SnapshotService>) -> Result<Router, RouteError> {
    let service = Arc::clone(service);
    router.route_with_deferred_query_params(
        Method::Post,
        "/_snapshot/{repo}/_cleanup",
        PARAMS,
        move |req: &mut Request<'_>, resp: &mut Response<'_>| cleanup(&service, req, resp),
    )
}

fn cleanup(
    service: &SnapshotService,
    req: &mut Request<'_>,
    resp: &mut Response<'_>,
) -> Result<(), RestError> {
    if let Some(timeout) = req.param("timeout") {
        status::check_time(&timeout, "timeout")?;
    }
    status::timed_hints(req)?;
    req.check_query_params(&[])?;
    let name = req.path_param("repo").unwrap_or_default();
    check_name(&name, "repository").map_err(refused)?;
    req.body().reserve(MAX_REPOSITORY_RECORD_BYTES)?;
    // ALLOC: one repository record buffer, reserved above.
    let mut buf = vec![0u8; MAX_REPOSITORY_RECORD_BYTES];
    let record = service
        .reader
        .repository(&name, &mut buf)
        .map_err(|error| failed(&error))?
        .ok_or_else(|| refused(repository_missing(&name)))?;
    if record
        .settings
        .iter()
        .any(|(key, value)| key == "readonly" && value == "true")
    {
        return Err(refuse(
            500,
            "repository_exception",
            // ALLOC: error path, one bounded repository name.
            format!("[{name}] cannot run cleanup on readonly repository"),
        ));
    }
    if record.is_stock() {
        return Err(refuse(
            501,
            "unsupported_snapshot_storage",
            "cleanup of a stock-format repository requires its repository generation",
        ));
    }
    drop(buf);
    req.body()
        .reserve(MAX_SNAPSHOT_RECORD_BYTES.saturating_add(MAX_SNAPSHOT_MARKERS * MARKER_BYTES))?;
    // ALLOC: one register buffer a request, MAX_SNAPSHOT_RECORD_BYTES, reserved above.
    let mut buf = vec![0u8; MAX_SNAPSHOT_RECORD_BYTES];
    let result = service
        .writer
        .clean_markers(&name, &mut buf)
        .map_err(|error| write_failed(&error))?;
    // ALLOC: two counters and fixed JSON, at most 100 bytes.
    let body = format!(
        "{{\"results\":{{\"deleted_bytes\":{},\"deleted_blobs\":{}}}}}",
        result.deleted_bytes, result.deleted_blobs
    );
    resp.send(200, JSON, body.as_bytes())
}
