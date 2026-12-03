//! What a scheduler offers the shared loop, and the loop that drives it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::pool::{Pool, Submitted};

/// A scheduler of due work: it lists what is due without claiming anything,
/// then runs each item on a worker, claiming it there.
pub trait JobKind: Send + Sync + 'static {
    /// One due slot.
    type Item: Clone + Send + 'static;

    /// The kind's name, for threads and counters.
    fn name(&self) -> &'static str;

    /// Refreshes when due and lists what this node should try at `now_ms`,
    /// with `live` the nodes it believes live (itself included). Makes no
    /// claim; marks what it lists so a later pass does not list it again.
    fn collect(&self, now_ms: i64, live: &[&str]) -> Vec<Self::Item>;

    /// The tenant an item is charged to, for fair queueing.
    fn tenant(&self, item: &Self::Item) -> String;

    /// Claims and runs one item. Runs on a worker.
    fn execute(&self, item: &Self::Item, now_ms: i64);

    /// An item that was listed and never executed (the queue was full): clear
    /// its mark so it is listed again.
    fn release(&self, item: &Self::Item);

    /// Called once when the loop stops, after the workers are done.
    fn close(&self) {}
}

/// Where a scheduled run is registered so the node lists and cancels it.
pub trait RunTasks: Send + Sync {
    /// Registers a run of `kind` described by `description`; `None` when the
    /// node cannot hold another (the run is then skipped and counted).
    fn begin(&self, kind: &str, description: &str) -> Option<RunTask>;

    /// Registers a task under the whole `action` name rather than a scheduled
    /// kind; `None` when the node cannot hold another, or when this registry
    /// takes only scheduled runs. A task with an `owner` is listed and
    /// cancelled only for that user.
    fn begin_action(
        &self,
        _action: &str,
        _description: &str,
        _owner: Option<&str>,
    ) -> Option<RunTask> {
        None
    }
}

/// A registered run. Dropping it ends the task.
pub struct RunTask {
    cancel: Arc<AtomicBool>,
    done: Option<Box<dyn FnOnce() + Send>>,
}

impl RunTask {
    /// A task cancelled by `cancel`, calling `done` when it ends.
    pub fn new(cancel: Arc<AtomicBool>, done: impl FnOnce() + Send + 'static) -> Self {
        Self {
            cancel,
            done: Some(Box::new(done)),
        }
    }

    /// The flag a cancel of this task sets, for the work to watch.
    #[must_use]
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancel)
    }

    /// Whether a client cancelled the run before it started.
    #[must_use]
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

impl Drop for RunTask {
    fn drop(&mut self) {
        if let Some(done) = self.done.take() {
            done();
        }
    }
}

/// One kind and the pool it queues onto. Several drivers share one pool, so
/// the tenant cap and the queue bound hold across kinds.
pub struct Driver<K: JobKind> {
    kind: Arc<K>,
    pool: Arc<Pool>,
    tasks: Option<Arc<dyn RunTasks>>,
}

impl<K: JobKind> Driver<K> {
    /// A driver queueing `kind`'s due items onto `pool`.
    #[must_use]
    pub fn new(kind: Arc<K>, pool: Arc<Pool>) -> Self {
        Self {
            kind,
            pool,
            tasks: None,
        }
    }

    /// Registers each queued run with `tasks`, so it can be listed and a
    /// queued one cancelled.
    #[must_use]
    pub fn with_tasks(mut self, tasks: Arc<dyn RunTasks>) -> Self {
        self.tasks = Some(tasks);
        self
    }

    /// As [`Self::with_tasks`], for a node that may hold no task registry.
    #[must_use]
    pub fn with_optional_tasks(mut self, tasks: Option<Arc<dyn RunTasks>>) -> Self {
        self.tasks = tasks;
        self
    }

    /// One pass: lists what is due and queues it. Returns the items the full
    /// queue refused; each was released, so a later pass lists it again.
    pub fn pass(&self, now_ms: i64, live: &[&str]) -> usize {
        let mut skipped = 0_usize;
        for item in self.kind.collect(now_ms, live) {
            let tenant = self.kind.tenant(&item);
            let task = match &self.tasks {
                Some(tasks) => {
                    let described = format!("{} {tenant}", self.kind.name());
                    match tasks.begin(self.kind.name(), &described) {
                        Some(task) => Some(task),
                        None => {
                            self.kind.release(&item);
                            skipped = skipped.saturating_add(1);
                            continue;
                        }
                    }
                }
                None => None,
            };
            let (kind, run) = (Arc::clone(&self.kind), item.clone());
            let work = Box::new(move || {
                // A run cancelled while queued is not claimed and its mark stays, so
                // this node does not list the same slot again; the next slot is
                // listed as usual.
                if !task.as_ref().is_some_and(RunTask::cancelled) {
                    kind.execute(&run, now_ms);
                }
                drop(task);
            });
            if self.pool.submit(&tenant, work) == Submitted::Skipped {
                self.kind.release(&item);
                skipped = skipped.saturating_add(1);
            }
        }
        skipped
    }

    /// The pool's refused count, since it started.
    #[must_use]
    pub fn skipped(&self) -> u64 {
        self.pool.skipped()
    }

    /// Calls the kind's `close`. The caller stops the pool first when it owns
    /// the last reference to it.
    pub fn close(&self) {
        self.kind.close();
    }
}
