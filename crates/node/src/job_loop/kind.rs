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

/// One kind and the pool it queues onto. Several drivers share one pool, so
/// the tenant cap and the queue bound hold across kinds.
pub struct Driver<K: JobKind> {
    kind: Arc<K>,
    pool: Arc<Pool>,
}

impl<K: JobKind> Driver<K> {
    /// A driver queueing `kind`'s due items onto `pool`.
    #[must_use]
    pub fn new(kind: Arc<K>, pool: Arc<Pool>) -> Self {
        Self { kind, pool }
    }

    /// One pass: lists what is due and queues it. Returns the items the full
    /// queue refused; each was released, so a later pass lists it again.
    pub fn pass(&self, now_ms: i64, live: &[&str]) -> usize {
        let mut skipped = 0_usize;
        for item in self.kind.collect(now_ms, live) {
            let tenant = self.kind.tenant(&item);
            let (kind, run) = (Arc::clone(&self.kind), item.clone());
            let work = Box::new(move || kind.execute(&run, now_ms));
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
