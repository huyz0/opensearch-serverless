//! What bounds one running search: its cancel flag, `cancel_after_time_interval`
//! and `timeout`, read between shards by the coordinator and inside a shard by
//! the engine's collecting loops (`serverless.search.check_interval_docs`).

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lucene_util::memory::{Entered, Scope};
use oss_types::settings::{IntSetting, Scope as SettingScope};

/// `serverless.search.check_interval_docs`: the documents a collecting loop of
/// a shard scores between two looks at the search's cancel flag and time
/// limits. 0 keeps the engine's own windows (4,096 documents, doubling to a
/// million). Dynamic.
pub const CHECK_INTERVAL_DOCS: IntSetting = IntSetting::new(
    "serverless.search.check_interval_docs",
    0,
    0,
    1_048_576,
    SettingScope::Node,
    "The documents a shard scores between two checks of the search's cancel \
     flag, cancel_after_time_interval and timeout; 0 keeps the engine's \
     windows of 4,096 documents doubling to a million. A smaller window stops \
     a cancelled search sooner and costs a clock read a window.",
)
.dynamic();

/// The window the node's setting gave, 0 for the engine's own.
static CHECK_DOCS: AtomicI32 = AtomicI32::new(0);

/// Sets the documents between two checks of a search inside a shard; 0 keeps
/// the engine's windows. Process-wide: a node sets it from its setting before
/// each search.
pub fn set_check_docs(docs: i32) {
    CHECK_DOCS.store(docs.max(0), Ordering::Relaxed);
}

/// What bounds one running search. Shared by the thread that serves it and the
/// shard threads it fans out to, which only read it.
pub struct Control {
    started: Instant,
    cancelled: AtomicBool,
    /// Milliseconds after `started` the search is cancelled at; 0 is never.
    cancel_after: AtomicU64,
    /// Milliseconds after `started` the search stops asking shards at; 0 is never.
    timeout: AtomicU64,
    /// The engine scopes of the shards entered so far, so that a cancel reaches
    /// a shard that is already collecting.
    scopes: Mutex<Vec<Arc<Scope>>>,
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
            // ALLOC: empty; one entry a shard the search enters, bounded by its shards.
            scopes: Mutex::new(Vec::new()),
        })
    }

    /// Cancels the search at its next check, inside the shards that are
    /// collecting as well as between shards.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
        for scope in self.scopes().iter() {
            scope.cancel();
        }
    }

    fn scopes(&self) -> std::sync::MutexGuard<'_, Vec<Arc<Scope>>> {
        self.scopes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Puts this search's limits on the thread that searches one shard until
    /// the guard drops: the engine's collecting loops check the cancel flag,
    /// `cancel_after_time_interval` and `timeout` every window of documents
    /// ([`set_check_docs`]) and stop. `None` when the search has no limit and
    /// was not cancelled, so a search with none pays nothing.
    #[must_use]
    pub fn enter_shard(&self) -> Option<ShardGuard> {
        let cancel_after = self.cancel_after.load(Ordering::Relaxed);
        let timeout = self.timeout.load(Ordering::Relaxed);
        if cancel_after == 0 && timeout == 0 && !self.cancelled.load(Ordering::Relaxed) {
            return None;
        }
        // ALLOC: one scope a shard of a limited search.
        let scope = Scope::new("search", 0, None);
        scope.set_check_docs(CHECK_DOCS.load(Ordering::Relaxed));
        let left = |limit: u64| Duration::from_millis(limit).saturating_sub(self.started.elapsed());
        if cancel_after > 0 {
            scope.set_cancel_after(left(cancel_after));
        }
        if timeout > 0 {
            scope.set_deadline(left(timeout));
        }
        if self.cancelled.load(Ordering::Relaxed) {
            scope.cancel();
        }
        self.scopes().push(Arc::clone(&scope));
        Some(ShardGuard {
            entered: lucene_util::memory::enter(Arc::clone(&scope)),
        })
    }

    /// Whether a shard of this search stopped collecting at its `timeout`.
    #[must_use]
    pub fn collection_cut(&self) -> bool {
        self.scopes().iter().any(|s| s.timed_out())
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
        .and_then(crate::dsl::values::time_millis)
        .unwrap_or(default_cancel_after);
    (cancel_after, default_timeout)
}

/// A shard's search running under its request's limits: the engine scope is
/// entered on this thread until the guard drops.
pub struct ShardGuard {
    entered: Entered,
}

impl ShardGuard {
    /// Whether the shard's collection stopped at the search's `timeout`.
    #[must_use]
    pub fn timed_out(&self) -> bool {
        self.entered.scope().timed_out()
    }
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
