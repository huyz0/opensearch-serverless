//! How a running search is told to give up: a question asked between shards,
//! and the limits of one request (its cancel flag, `cancel_after_time_interval`
//! and `timeout`) that answer it.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use oss_reader::failure::{Failure, SearchError};
use oss_types::settings::{IntSetting, Scope, Setting};

/// Asks whether a running search should give up: its job was cancelled or its
/// running time is spent. It is read between the shards of a search.
pub type Stop<'a> = &'a (dyn Fn() -> bool + Sync);

/// The error of a search that stopped at a shard boundary.
pub(super) fn cancelled() -> Box<SearchError> {
    // ALLOC: error path; one box.
    Box::new(SearchError::request(
        400,
        Failure::plain("task_cancelled_exception", "the search was cancelled"),
    ))
}

/// `serverless.search.default_timeout_millis`: the `timeout` of a search that
/// names none. Dynamic.
pub const DEFAULT_TIMEOUT_MILLIS: IntSetting = IntSetting::new(
    "serverless.search.default_timeout_millis",
    0,
    0,
    86_400_000,
    Scope::Node,
    "The time, in milliseconds, after which a _search that sets no timeout stops asking further \
     shards and answers what it has with timed_out true; 0 sets no limit.",
)
.dynamic();

/// `serverless.search.cancel_after_millis`: the `cancel_after_time_interval` of
/// a search that names none. Dynamic.
pub const CANCEL_AFTER_MILLIS: IntSetting = IntSetting::new(
    "serverless.search.cancel_after_millis",
    0,
    0,
    86_400_000,
    Scope::Node,
    "The time, in milliseconds, after which a running _search that sets no \
     cancel_after_time_interval is cancelled and answers task_cancelled_exception; 0 sets no limit.",
)
.dynamic();

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    DEFAULT_TIMEOUT_MILLIS.setting(),
    CANCEL_AFTER_MILLIS.setting(),
];

/// What bounds one running search. Shared by the thread that serves it and the
/// shard threads it fans out to, which only read it.
pub struct Control {
    started: Instant,
    cancelled: AtomicBool,
    /// Milliseconds after `started` the search is cancelled at; 0 is never.
    cancel_after: AtomicU64,
    /// Milliseconds after `started` the search stops asking shards at; 0 is never.
    timeout: AtomicU64,
}

impl Control {
    /// A search that starts now with no limit.
    #[must_use]
    pub fn new() -> Arc<Self> {
        // ALLOC: one small block a search.
        Arc::new(Self {
            started: Instant::now(),
            cancelled: AtomicBool::new(false),
            cancel_after: AtomicU64::new(0),
            timeout: AtomicU64::new(0),
        })
    }

    /// Cancels the search at its next check.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    /// Cancels the search once it has run `millis` (0: never).
    pub fn set_cancel_after(&self, millis: u64) {
        self.cancel_after.store(millis, Ordering::Relaxed);
    }

    /// Stops asking further shards once the search has run `millis` (0: never).
    pub fn set_timeout(&self, millis: u64) {
        self.timeout.store(millis, Ordering::Relaxed);
    }

    /// Whether the search was cancelled, by [`Self::cancel`] or by its time.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed) || self.spent(&self.cancel_after)
    }

    /// Whether the search's `timeout` is spent.
    #[must_use]
    pub fn is_timed_out(&self) -> bool {
        self.spent(&self.timeout)
    }

    fn spent(&self, limit: &AtomicU64) -> bool {
        let millis = limit.load(Ordering::Relaxed);
        millis > 0 && self.started.elapsed().as_millis() >= u128::from(millis)
    }
}

/// The `(cancel_after, timeout)` milliseconds a search runs under: the URL's
/// `cancel_after_time_interval` when it is a limit, else the node's default;
/// and the node's default `timeout`, which the body's or URL's replaces when
/// it is a limit. 0 is none. A request's `-1` or `0` does not lift a default.
#[must_use]
pub fn limits_of(
    url_cancel_after: Option<&str>,
    default_cancel_after: u64,
    default_timeout: u64,
) -> (u64, u64) {
    let cancel_after = url_cancel_after
        .and_then(oss_reader::dsl::values::time_millis)
        .unwrap_or(default_cancel_after);
    (cancel_after, default_timeout)
}

thread_local! {
    static CURRENT: RefCell<Option<Arc<Control>>> = const { RefCell::new(None) };
}

/// The control of the search this thread serves, if any.
#[must_use]
pub fn current() -> Option<Arc<Control>> {
    CURRENT.with(|c| c.borrow().clone())
}

/// Makes `control` the one of this thread's search until dropped.
pub struct Installed {
    previous: Option<Arc<Control>>,
}

/// Installs `control` for the search this thread serves.
#[must_use]
pub fn install(control: &Arc<Control>) -> Installed {
    let previous = CURRENT.with(|c| c.borrow_mut().replace(Arc::clone(control)));
    Installed { previous }
}

impl Drop for Installed {
    fn drop(&mut self) {
        CURRENT.with(|c| *c.borrow_mut() = self.previous.take());
    }
}

#[cfg(test)]
#[path = "search_stop_tests.rs"]
mod tests;
