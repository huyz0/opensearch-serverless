//! The running searches as tasks: what the task registry asks of the table
//! that tracks them, so a `_search` is listed, read and cancelled like any
//! other task (`docs/specs/search-tasks`).

/// A running search, as a task shows it.
#[derive(Clone, Debug)]
pub struct SearchTask {
    /// The task number on its node: above every by-query number.
    pub number: u64,
    /// `indices:data/read/search`, or `indices:data/read/msearch`.
    pub action: &'static str,
    /// When it started, ms since the epoch.
    pub start_millis: u64,
    /// How long it has run.
    pub running_nanos: u64,
    /// `indices[..], source[..]`, cut.
    pub description: String,
    /// Its `X-Opaque-Id`, empty when none.
    pub opaque_id: String,
    /// When it was first cancelled, ms since the epoch.
    pub cancelled_at: Option<u64>,
}

/// What the task registry reads and cancels of the node's running searches.
pub trait SearchTasks: Send + Sync {
    /// The searches `viewer` may see: those of no owner and its own.
    fn running(&self, viewer: Option<&str>) -> Vec<SearchTask>;

    /// The running search `number`, when `viewer` may see it.
    fn find(&self, number: u64, viewer: Option<&str>) -> Option<SearchTask>;

    /// Cancels the searches of `numbers` that `viewer` owns, at `now`; each
    /// keeps the time of its first cancellation.
    fn cancel(&self, numbers: &[u64], viewer: Option<&str>, now: u64);

    /// Whether any search of `numbers` is still running.
    fn any_running(&self, numbers: &[u64]) -> bool;
}

/// The action of a `_search` task.
pub const SEARCH_ACTION: &str = "indices:data/read/search";
/// The action of an `_msearch` task.
pub const MSEARCH_ACTION: &str = "indices:data/read/msearch";
