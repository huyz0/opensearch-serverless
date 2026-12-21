//! `POST /{index}/_delete_by_query` over the shards this node writes.
//!
//! The walk is [`oss_coordinator::docs::by_query`]; this module supplies its
//! two halves: the changes, each a delete conditional on the sequence number
//! and primary term the search saw, run through the `_bulk` machinery, and
//! the search, behind [`ShardMatches`], which `SearchMatches` answers from the
//! node's own reader.

mod change;
mod node_selectors;
mod pace;
mod params;
mod plan;
mod reindex;
pub mod reindex_settings;
mod response;
mod sliced;
mod task_cancel_route;
mod task_forward;
mod tasks;
mod tasks_all;
mod tasks_route;
mod tasks_wait;
mod uri_query;
pub use tasks_wait::set_wait_max_secs;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use oss_coordinator::docs::by_query::{Hit, Source};
use oss_rest::{Method, Request, Response, RestError, RouteError, Router};
use oss_writer::bulk::{BulkBudget, Grant};

#[cfg(feature = "reader")]
pub use crate::shard_matches::SearchMatches;
pub use crate::shard_matches::ShardMatches;
pub use change::DeleteChange;
pub use task_forward::{TASK_TIMEOUT, TaskForwarder, TaskHandler, TaskSend};
pub use tasks::Tasks;

use crate::writer::WriterRole;
pub use reindex_settings::ReindexSettings;

/// How long a page waits for the write budget.
const ADMIT_WAIT: Duration = Duration::from_secs(30);

/// The walk's [`Source`]: one query over one index.
struct QuerySource<'a> {
    matches: &'a dyn ShardMatches,
    budget: &'a BulkBudget,
    index: &'a str,
    query: &'a str,
    /// Set by a cancel: the walk then finds nothing more and ends.
    cancel: &'a AtomicBool,
    pace: &'a pace::Pace,
}

impl Source for QuerySource<'_> {
    type Error = RestError;
    type Permit<'a>
        = Grant
    where
        Self: 'a;

    fn newest(&self, shard: u32) -> Result<Option<i64>, RestError> {
        if self.cancel.load(Ordering::Relaxed) || self.pace.stopped.load(Ordering::Relaxed) {
            return Ok(None);
        }
        self.matches.newest(self.index, shard, self.query)
    }

    fn page(
        &self,
        shard: u32,
        up_to: i64,
        after: Option<i64>,
        size: usize,
    ) -> Result<Vec<Hit>, RestError> {
        if self.cancel.load(Ordering::Relaxed) || self.pace.stopped.load(Ordering::Relaxed) {
            return Ok(Vec::new());
        }
        self.pace.wait(self.cancel);
        if self.cancel.load(Ordering::Relaxed) || self.pace.stopped.load(Ordering::Relaxed) {
            return Ok(Vec::new());
        }
        let hits = self
            .matches
            .page(self.index, shard, self.query, up_to, after, size)?;
        self.pace.charge(hits.len());
        Ok(hits)
    }

    fn admit(&self, bytes: u64) -> Result<Grant, RestError> {
        self.budget
            .acquire(usize::try_from(bytes).unwrap_or(usize::MAX), ADMIT_WAIT)
    }
}

pub(crate) fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Reads the reindex settings as they stand.
pub type ReindexSettingsFn = Arc<dyn Fn() -> ReindexSettings + Send + Sync>;

/// Serves delete-by-query, update-by-query and reindex over a [`WriterRole`].
pub struct ByQueryService {
    role: Arc<WriterRole>,
    matches: Arc<dyn ShardMatches>,
    budget: BulkBudget,
    address: [u8; 6],
    tasks: Arc<Tasks>,
    scripts: Option<Arc<dyn oss_types::stored_scripts::StoredScripts>>,
    reindex_settings: ReindexSettingsFn,
}

impl ByQueryService {
    /// A service deleting from `role`'s shards the documents `matches`
    /// finds, each page admitted to `budget`; background requests are
    /// tracked in `tasks`.
    pub fn new(
        role: Arc<WriterRole>,
        matches: Arc<dyn ShardMatches>,
        budget: BulkBudget,
        address: [u8; 6],
        tasks: Arc<Tasks>,
    ) -> Self {
        Self {
            role,
            matches,
            budget,
            address,
            tasks,
            scripts: None,
            reindex_settings: Arc::new(ReindexSettings::default),
        }
    }

    /// The same, reading the reindex settings through `read` each time a
    /// reindex starts.
    #[must_use]
    pub fn with_reindex_settings(mut self, read: ReindexSettingsFn) -> Self {
        self.reindex_settings = read;
        self
    }

    /// The same, resolving a script named by `id` through `scripts`.
    #[must_use]
    pub fn with_scripts(
        mut self,
        scripts: Arc<dyn oss_types::stored_scripts::StoredScripts>,
    ) -> Self {
        self.scripts = Some(scripts);
        self
    }
}

fn missing(index: &str) -> RestError {
    RestError::exception(
        404,
        oss_rest::Exception::new(
            "index_not_found_exception",
            // ALLOC: error path; one message.
            format!("no such index [{index}]"),
        )
        .with_meta("index", oss_rest::Meta::Str(index.to_owned())),
    )
}

/// The by-query, reindex and task routes added to `router`.
///
/// # Errors
///
/// A route registered twice.
pub fn routes(router: Router, service: Arc<ByQueryService>) -> Result<Router, RouteError> {
    let router = tasks::rethrottle::routes(router, &service)?;
    let updates = Arc::clone(&service);
    let reindexes = Arc::clone(&service);
    let router = router
        .route(
            Method::Post,
            "/{index}/_delete_by_query",
            uri_query::PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                let plan = service.plan_delete(req)?;
                let owner = req.principal().unwrap_or_default().to_owned(); // ALLOC: one name a request.
                service.serve(plan, &owner, resp)
            },
        )?
        .route(
            Method::Post,
            "/{index}/_update_by_query",
            uri_query::PARAMS,
            {
                let service = Arc::clone(&updates);
                move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                    let plan = service.plan_update(req)?;
                    let owner = req.principal().unwrap_or_default().to_owned(); // ALLOC: one name a request.
                    service.serve(plan, &owner, resp)
                }
            },
        )?
        .route(Method::Post, "/_reindex", params::PARAMS, {
            let service = Arc::clone(&reindexes);
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                let plan = service.plan_reindex(req)?;
                let owner = req.principal().unwrap_or_default().to_owned(); // ALLOC: one name a request.
                service.serve(plan, &owner, resp)
            }
        })?;
    tasks_route::routes(router, updates)
}
