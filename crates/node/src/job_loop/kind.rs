//! What a scheduler offers the shared loop, and the loop that drives it.

use std::sync::Arc;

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

/// A kind with its item type hidden, so one loop holds kinds of any item.
trait Pass: Send + Sync {
    fn pass(&self, pool: &Pool, now_ms: i64, live: &[&str]) -> usize;
    fn close(&self);
}

impl<K: JobKind> Pass for Arc<K> {
    fn pass(&self, pool: &Pool, now_ms: i64, live: &[&str]) -> usize {
        let items = self.collect(now_ms, live);
        let mut skipped = 0_usize;
        for item in items {
            let tenant = self.tenant(&item);
            let (kind, run) = (Arc::clone(self), item.clone());
            let work = Box::new(move || kind.execute(&run, now_ms));
            if pool.submit(&tenant, work) == Submitted::Skipped {
                self.release(&item);
                skipped = skipped.saturating_add(1);
            }
        }
        skipped
    }

    fn close(&self) {
        JobKind::close(&**self);
    }
}

/// One loop body and one pool for every registered kind.
pub struct JobLoop {
    pool: Pool,
    kinds: Vec<Box<dyn Pass>>,
}

impl JobLoop {
    /// A loop over a pool of `workers`, `per_tenant` running for one tenant
    /// and `max_queued` waiting.
    #[must_use]
    pub fn new(workers: usize, per_tenant: usize, max_queued: usize) -> Self {
        Self {
            pool: Pool::new(workers, per_tenant, max_queued),
            kinds: Vec::new(),
        }
    }

    /// Adds a kind to the passes.
    pub fn register<K: JobKind>(&mut self, kind: Arc<K>) {
        self.kinds.push(Box::new(kind));
    }

    /// One pass over every kind: lists what is due and queues it. Returns the
    /// items the full queue refused.
    pub fn pass(&self, now_ms: i64, live: &[&str]) -> usize {
        self.kinds
            .iter()
            .map(|k| k.pass(&self.pool, now_ms, live))
            .fold(0, usize::saturating_add)
    }

    /// The items refused since the loop started.
    #[must_use]
    pub fn skipped(&self) -> u64 {
        self.pool.skipped()
    }

    /// Stops the pool, then closes each kind.
    pub fn stop(self) {
        let Self { pool, kinds } = self;
        pool.stop();
        for k in &kinds {
            k.close();
        }
    }
}
