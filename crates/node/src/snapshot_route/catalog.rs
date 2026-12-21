//! CAT snapshot projections over a bounded page of published markers.
use super::{SnapshotService, failed, status};
use crate::route_util::catalog_page::Cursor;
use crate::route_util::{flag, refused, send_table};
use oss_coordinator::cat::table::{Page, Table};
use oss_coordinator::snapshot_admin::{check_name, repository_missing};
use oss_format::MAX_SNAPSHOT_RECORD_BYTES;
use oss_meta::SnapshotStatusRecord;
use oss_rest::{Method, Request, Response, RestError, RouteError, Router};
use std::sync::Arc;

pub(super) fn routes(
    mut router: Router,
    service: &Arc<SnapshotService>,
) -> Result<Router, RouteError> {
    for path in ["/_cat/snapshots", "/_cat/snapshots/{repo}"] {
        let service = Arc::clone(service);
        router = router.route(
            Method::Get,
            path,
            &[
                "size",
                "next_token",
                "format",
                "v",
                "h",
                "s",
                "repository",
                "cluster_manager_timeout",
                "master_timeout",
            ],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| serve(&service, req, resp),
        )?;
    }
    Ok(router)
}

// ALLOC: each time cell has fixed width.
fn time(ms: i64) -> String {
    let seconds = ms.div_euclid(1000).rem_euclid(86400);
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

fn row(record: SnapshotStatusRecord<'_>, now: i64) -> [Option<String>; 13] {
    let state = if record.finished {
        status::state(&record)
    } else {
        "IN_PROGRESS"
    };
    let s = record.summary;
    let total = s.indices.iter().map(|i| u64::from(i.shards)).sum::<u64>();
    let success = s.indices.iter().map(|i| u64::from(i.captured)).sum::<u64>();
    let failed = if record.finished {
        total.saturating_sub(success)
    } else {
        s.indices.iter().map(|i| i.failed_shards.len() as u64).sum()
    };
    let end = if record.finished { s.end_millis } else { now };
    // ALLOC: thirteen bounded cells per candidate. No diagnostic is stored.
    [
        Some(s.name),
        Some(s.repo),
        Some(state.into()),
        Some((s.start_millis / 1000).to_string()),
        Some(time(s.start_millis)),
        Some((s.end_millis / 1000).to_string()),
        Some(time(s.end_millis)),
        Some(format!("{}ms", end.saturating_sub(s.start_millis).max(0))),
        Some(s.indices.len().to_string()),
        Some(success.to_string()),
        Some(failed.to_string()),
        Some(total.to_string()),
        None,
    ]
}

fn serve(
    service: &SnapshotService,
    req: &mut Request<'_>,
    resp: &mut Response<'_>,
) -> Result<(), RestError> {
    let page = Cursor::read(req)?;
    if req.path_param("repo").is_some() && req.param("repository").is_some() {
        return Err(RestError::illegal_argument("specify the repository once"));
    }
    let repo = req
        .path_param("repo")
        .or_else(|| req.param("repository"))
        .map(|s| s.into_owned());
    let repo = repo.as_deref().filter(|s| *s != "_all");
    if let Some(name) = repo {
        check_name(name, "repository").map_err(refused)?;
    }
    if let Some(after) = page.after.as_deref()
        && !(after.starts_with("0:")
            || (repo.is_some() && (after == "1" || after.starts_with("1:"))))
    {
        return Err(RestError::illegal_argument("invalid snapshot next_token"));
    }
    status::timed_hints(req)?;
    let mut table = Table::new([
        "id",
        "repository",
        "status",
        "start_epoch",
        "start_time",
        "end_epoch",
        "end_time",
        "duration",
        "indices",
        "successful_shards",
        "failed_shards",
        "total_shards",
        "reason",
    ])
    .with_defaults(&[
        "id",
        "repository",
        "status",
        "start_epoch",
        "start_time",
        "end_epoch",
        "end_time",
        "duration",
        "indices",
        "successful_shards",
        "failed_shards",
        "total_shards",
    ])
    .with_aliases(&[
        ("snapshot", "id"),
        ("s", "status"),
        ("ste", "start_epoch"),
        ("sti", "start_time"),
        ("ete", "end_epoch"),
        ("eti", "end_time"),
        ("dur", "duration"),
        ("i", "indices"),
        ("ss", "successful_shards"),
        ("fs", "failed_shards"),
        ("ts", "total_shards"),
        ("r", "reason"),
    ]);
    let columns = req.param("h").map(|v| v.into_owned());
    let sort = req.param("s").map(|v| v.into_owned());
    if columns
        .as_deref()
        .is_some_and(|v| v.split(',').count() > 16)
        || sort.as_deref().is_some_and(|v| v.split(',').count() > 16)
    {
        return Err(RestError::illegal_argument(
            "at most 16 CAT columns or sort keys",
        ));
    }
    // One reusable record plus the status decoder and bounded CAT output.
    req.body().reserve(
        MAX_SNAPSHOT_RECORD_BYTES
            .saturating_mul(3)
            .saturating_add(2 << 20),
    )?;
    // ALLOC: one admitted status buffer.
    let mut buf = vec![0; MAX_SNAPSHOT_RECORD_BYTES];
    if let Some(repo) = repo
        && service
            .reader
            .repository(repo, &mut buf)
            .map_err(|e| failed(&e))?
            .is_none()
    {
        return Err(refused(repository_missing(repo)));
    }
    let now = i64::try_from((service.clock)()).unwrap_or(i64::MAX);
    let mut invalid = false;
    let next = service
        .reader
        .snapshot_page(repo, page.after.as_deref(), page.size, &mut buf, |found| {
            // Snapshot records can be much larger than a CAT row. Apply
            // the repository and snapshot name bounds before retaining cells.
            // Cap diagnostic allocation before validating untrusted names.
            if found.summary.repo.len() > 255
                || found.summary.name.len() > 255
                || check_name(&found.summary.repo, "repository").is_err()
                || check_name(&found.summary.name, "snapshot").is_err()
            {
                invalid = true;
            } else {
                table.row_opt(row(found, now));
            }
        })
        .map_err(|e| failed(&e))?;
    if invalid {
        return Err(crate::route_util::refuse(
            500,
            "snapshot_unreadable",
            "invalid catalog record name",
        ));
    }
    table
        .shape(columns.as_deref(), sort.as_deref())
        .map_err(RestError::illegal_argument)?;
    let token = next.map(|after| page.token(&after));
    send_table(
        resp,
        &table.answer(
            req.param("format").as_deref(),
            flag(req, "v", false),
            Some(Page {
                entity: "snapshots",
                next_token: token.as_deref(),
            }),
        ),
    )
}
