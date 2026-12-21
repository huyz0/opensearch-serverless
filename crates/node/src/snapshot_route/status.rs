//! `GET /_snapshot/.../_status`, backed by the serverless capture records.

mod render;
pub(super) use render::state;

use std::sync::Arc;

use oss_coordinator::snapshot_admin::{check_name, repository_missing};
use oss_format::MAX_SNAPSHOT_RECORD_BYTES;
use oss_meta::{MAX_SNAPSHOT_STATUS_CANDIDATES, SnapshotReadError, SnapshotStatusRecord};
use oss_rest::{Exception, JSON, Meta, Method, Request, Response, RestError, RouteError, Router};

use super::{SnapshotService, failed};
use crate::route_util::{refuse, refused};

const PATHS: &[&str] = &[
    "/_snapshot/_status",
    "/_snapshot/{repository}/_status",
    "/_snapshot/{repository}/{snapshot}/_status",
    "/_snapshot/{repository}/{snapshot}/{index}/_status",
];

const PARAMS: &[&str] = &[
    "repository",
    "snapshot",
    "index",
    "ignore_unavailable",
    "cluster_manager_timeout",
    "master_timeout",
];
const MAX_NAMES: usize = 256;

pub(super) fn routes(
    mut router: Router,
    service: &Arc<SnapshotService>,
) -> Result<Router, RouteError> {
    for &path in PATHS {
        let service = Arc::clone(service);
        router = router.route_with_deferred_query_params(
            Method::Get,
            path,
            PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| serve(&service, req, resp),
        )?;
    }
    Ok(router)
}

fn names(value: &str) -> Result<Vec<&str>, RestError> {
    // ALLOC: at most MAX_NAMES selectors borrowed from the bounded path or query string.
    let mut names = Vec::new();
    let value = value.trim_end_matches(',');
    if !value.is_empty() && !value.eq_ignore_ascii_case("_all") {
        for name in value.split(',') {
            if names.len() == MAX_NAMES {
                return Err(RestError::illegal_argument(
                    "too many snapshot status selectors",
                ));
            }
            names.push(name);
        }
    }
    Ok(names)
}

fn boolean(req: &Request<'_>, name: &str) -> Result<bool, RestError> {
    match req.param(name).as_deref() {
        None | Some("false") => Ok(false),
        Some("" | "true") => Ok(true),
        // ALLOC: error path, the invalid boolean is bounded by the query string.
        Some(value) => Err(RestError::illegal_argument(format!(
            "Failed to parse value [{value}] as only [true] or [false] are allowed."
        ))),
    }
}

pub(super) fn timed_hints(req: &Request<'_>) -> Result<(), RestError> {
    let manager = req.param("cluster_manager_timeout");
    let master = req.param("master_timeout");
    if let Some(value) = manager.as_deref() {
        check_time(value, "cluster_manager_timeout")?;
    }
    if let Some(value) = master.as_deref() {
        if manager.is_some() {
            return Err(refuse(
                400,
                "parse_exception",
                "Please only use one of the request parameters [master_timeout, cluster_manager_timeout].",
            ));
        }
        check_time(value, "master_timeout")?;
    }
    Ok(())
}

pub(super) fn check_time(value: &str, param: &str) -> Result<(), RestError> {
    oss_coordinator::indices::time_value::parse_with_cause(value, param)
        .map(|_| ())
        .map_err(|(reason, number)| {
            let Some(number) = number else {
                return RestError::illegal_argument(reason);
            };
            // ALLOC: error path, one bounded time parameter in the numeric cause.
            let cause = Exception::new(
                "number_format_exception",
                format!("For input string: \"{number}\""),
            );
            RestError::exception(
                400,
                Exception::new("illegal_argument_exception", reason).caused_by(cause),
            )
        })
}

fn validate_index_selection(
    repo: &str,
    snapshots: &[&str],
    indices: &[&str],
) -> Result<(), RestError> {
    if indices.is_empty() || (repo != "_all" && snapshots.len() == 1) {
        return Ok(());
    }
    // ALLOC: validation text up to the name selector bound and request target length.
    let mut reason = String::from("Validation Failed: ");
    if repo == "_all" {
        reason.push_str("1: index list filter is supported only when a single 'repository' is passed, but found 'repository' param = [_all];");
    }
    if snapshots.len() != 1 {
        use std::fmt::Write as _;
        let ordinal = if repo == "_all" { 2 } else { 1 };
        let _ = write!(
            reason,
            "{ordinal}: index list filter is supported only when a single 'snapshot' is passed, but found 'snapshot' param = ["
        );
        if snapshots.is_empty() {
            reason.push_str("_all");
        } else {
            reason.push('[');
            for (i, snapshot) in snapshots.iter().enumerate() {
                if i > 0 {
                    reason.push_str(", ");
                }
                reason.push_str(snapshot);
            }
            reason.push(']');
        }
        reason.push_str("];");
    }
    Err(refuse(400, "action_request_validation_exception", reason))
}

fn missing_indices(record: &SnapshotStatusRecord<'_>, requested: &[&str]) -> Result<(), RestError> {
    // ALLOC: names of at most MAX_NAMES unavailable indices, borrowed from the request.
    let missing: Vec<_> = requested
        .iter()
        .copied()
        .filter(|name| {
            !record
                .summary
                .indices
                .iter()
                .any(|index| index.name == *name)
        })
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    // ALLOC: the missing index names from the request, with one optional stock suffix.
    let mut joined = missing.join(", ");
    if record.finished && missing.len() == requested.len() {
        joined.push_str(" and possibly more indices");
    }
    // ALLOC: the bounded diagnostic plus one repository and snapshot name.
    let cause = format!(
        "indices [{joined}] missing in snapshot [{}] of repository [{}]",
        record.summary.name, record.summary.repo
    );
    // ALLOC: error path, the same bounded names embedded in the stock reason.
    let missing = Exception::new(
        "index_not_found_exception",
        format!("no such index [{joined}]"),
    )
    .with_meta("index", Meta::Str(joined))
    .with_meta("index_uuid", Meta::Str("_na_".to_owned()))
    .caused_by(Exception::new("illegal_argument_exception", cause));
    Err(RestError::exception(404, missing))
}

fn status_failed(error: &SnapshotReadError) -> RestError {
    if matches!(error, SnapshotReadError::TooManyStatusCandidates) {
        // ALLOC: error path, one fixed diagnostic.
        refuse(
            429,
            "circuit_breaking_exception",
            format!(
                "snapshot status exceeds the scan limit of {MAX_SNAPSHOT_STATUS_CANDIDATES} published markers; select a snapshot"
            ),
        )
    } else {
        failed(error)
    }
}

fn serve(
    service: &SnapshotService,
    req: &mut Request<'_>,
    resp: &mut Response<'_>,
) -> Result<(), RestError> {
    let selector_bytes = req
        .raw_path()
        .len()
        .saturating_add(req.raw_query().len())
        .saturating_mul(4)
        .saturating_add(32 << 10);
    // Cover decoded option strings, selector vectors, deduplication and diagnostics.
    req.body().reserve(selector_bytes)?;
    let repo = req
        .path_param("repository")
        .or_else(|| req.param("repository"));
    let repo = repo.as_deref().unwrap_or("_all");
    let snapshots = req.path_param("snapshot").or_else(|| req.param("snapshot"));
    let snapshots = names(snapshots.as_deref().unwrap_or(""))?;
    let indices = req.path_param("index").or_else(|| req.param("index"));
    let mut indices = names(indices.as_deref().unwrap_or(""))?;
    indices.sort_unstable();
    indices.dedup();
    let ignore_unavailable = boolean(req, "ignore_unavailable")?;
    timed_hints(req)?;
    let human = boolean(req, "human")?;
    req.check_query_params(&[])?;
    validate_index_selection(repo, &snapshots, &indices)?;
    if repo.trim().is_empty()
        || (snapshots.is_empty() && repo != "_all" && check_name(repo, "repository").is_err())
    {
        return resp.send(200, JSON, br#"{"snapshots":[]}"#);
    }
    // The record buffer, two record-sized bounds for decoding, and the response scratch.
    req.body().reserve(
        MAX_SNAPSHOT_RECORD_BYTES
            .saturating_mul(3)
            .saturating_add(render::SCRATCH_BYTES),
    )?;
    // ALLOC: one MAX_SNAPSHOT_RECORD_BYTES buffer, reserved above and reused for each candidate.
    let mut record = vec![0; MAX_SNAPSHOT_RECORD_BYTES];
    let now = i64::try_from((service.clock)()).unwrap_or(i64::MAX);
    let mut answer = render::Answer::new(human);
    if snapshots.is_empty() {
        let mut projected = Ok(());
        service
            .reader
            .running_snapshot_status((repo != "_all").then_some(repo), &mut record, |found| {
                projected = answer.push(found, &[], now);
                projected.is_ok()
            })
            .map_err(|error| status_failed(&error))?;
        projected?;
    } else {
        if repo == "_all"
            || check_name(repo, "repository").is_err()
            || service
                .reader
                .repository(repo, &mut record)
                .map_err(|error| status_failed(&error))?
                .is_none()
        {
            return Err(refused(repository_missing(repo)));
        }
        // ALLOC: at most MAX_NAMES distinct borrowed snapshot names.
        let mut seen = std::collections::HashSet::new();
        for name in snapshots {
            if !seen.insert(name) {
                continue;
            }
            let found = if check_name(name, "snapshot").is_ok() {
                service
                    .reader
                    .snapshot_status(repo, name, &mut record)
                    .map_err(|error| status_failed(&error))?
            } else {
                None
            };
            if let Some(found) = found {
                if !ignore_unavailable {
                    missing_indices(&found, &indices)?;
                }
                answer.push(found, &indices, now)?;
            } else if !ignore_unavailable {
                // ALLOC: error path, the bounded repository and snapshot selectors.
                return Err(refuse(
                    404,
                    "snapshot_missing_exception",
                    format!("[{repo}:{name}] is missing"),
                ));
            }
        }
    }
    resp.send(200, JSON, &answer.finish())
}
