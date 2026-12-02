//! The bounded, tenant-fair pool that runs due scheduled work.
//!
//! Items wait in one queue per tenant and workers take the next tenant in
//! round-robin order whose running count is under its cap, so a tenant with
//! many due items cannot hold every worker. The waiting count is bounded: an
//! item that finds the queue full is refused and counted, never queued.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;

/// What a worker runs.
pub type Work = Box<dyn FnOnce() + Send>;

/// Whether [`Pool::submit`] queued the item.
#[derive(Debug, PartialEq, Eq)]
pub enum Submitted {
    /// The item is queued.
    Queued,
    /// The queue was full; the item was counted and dropped.
    Skipped,
}

#[derive(Default)]
struct State {
    /// Waiting items by tenant.
    waiting: HashMap<String, VecDeque<Work>>,
    /// Tenants with waiting items, in the order workers visit them.
    order: VecDeque<String>,
    /// Running items by tenant.
    running: HashMap<String, usize>,
    /// The waiting items in all.
    queued: usize,
    stopped: bool,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    per_tenant: usize,
    max_queued: usize,
    skipped: AtomicU64,
}

/// A fixed set of worker threads over tenant queues.
pub struct Pool {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

impl Pool {
    /// A pool of `workers` threads, at most `per_tenant` running items for one
    /// tenant and at most `max_queued` waiting in all.
    #[must_use]
    pub fn new(workers: usize, per_tenant: usize, max_queued: usize) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State::default()),
            wake: Condvar::new(),
            per_tenant: per_tenant.max(1),
            max_queued,
            skipped: AtomicU64::new(0),
        });
        let threads = (0..workers.max(1))
            .filter_map(|n| {
                let shared = Arc::clone(&shared);
                std::thread::Builder::new()
                    .name(format!("job-worker-{n}"))
                    .spawn(move || worker(&shared))
                    .ok()
            })
            .collect();
        Self { shared, threads }
    }

    /// Queues `work` for `tenant`, or counts it skipped when the queue is full.
    pub fn submit(&self, tenant: &str, work: Work) -> Submitted {
        let mut st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if st.stopped || st.queued >= self.shared.max_queued {
            self.shared.skipped.fetch_add(1, Ordering::Relaxed);
            return Submitted::Skipped;
        }
        let queue = st.waiting.entry(tenant.to_owned()).or_default();
        let first = queue.is_empty();
        queue.push_back(work);
        if first {
            st.order.push_back(tenant.to_owned());
        }
        st.queued = st.queued.saturating_add(1);
        drop(st);
        self.shared.wake.notify_one();
        Submitted::Queued
    }

    /// The items refused because the queue was full, since the pool started.
    #[must_use]
    pub fn skipped(&self) -> u64 {
        self.shared.skipped.load(Ordering::Relaxed)
    }

    /// Items waiting plus items running.
    #[must_use]
    pub fn pending(&self) -> usize {
        let st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        st.queued.saturating_add(
            st.running
                .values()
                .fold(0, |a, n| usize::saturating_add(a, *n)),
        )
    }

    /// Stops accepting work, drops what waits, and joins the workers after the
    /// items already running finish.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        {
            let mut st = self
                .shared
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            st.stopped = true;
            st.waiting.clear();
            st.order.clear();
            st.queued = 0;
        }
        self.shared.wake.notify_all();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Takes the next item of the first tenant in order that is under its cap.
fn next(st: &mut State, per_tenant: usize) -> Option<(String, Work)> {
    let len = st.order.len();
    for _ in 0..len {
        let tenant = st.order.pop_front()?;
        let running = st.running.get(&tenant).copied().unwrap_or(0);
        if running >= per_tenant {
            st.order.push_back(tenant);
            continue;
        }
        let queue = st.waiting.get_mut(&tenant)?;
        let work = queue.pop_front()?;
        if queue.is_empty() {
            st.waiting.remove(&tenant);
        } else {
            st.order.push_back(tenant.clone());
        }
        st.queued = st.queued.saturating_sub(1);
        let n = st.running.entry(tenant.clone()).or_default();
        *n = n.saturating_add(1);
        return Some((tenant, work));
    }
    None
}

fn worker(shared: &Shared) {
    loop {
        let (tenant, work) = {
            let mut st = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if st.stopped {
                    return;
                }
                if let Some(item) = next(&mut st, shared.per_tenant) {
                    break item;
                }
                st = shared.wake.wait(st).unwrap_or_else(PoisonError::into_inner);
            }
        };
        // A panicking item must free its slot: the guard runs on unwind too.
        let _free = Free {
            shared,
            tenant: &tenant,
        };
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
    }
}

struct Free<'a> {
    shared: &'a Shared,
    tenant: &'a str,
}

impl Drop for Free<'_> {
    fn drop(&mut self) {
        let mut st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(n) = st.running.get_mut(self.tenant) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                st.running.remove(self.tenant);
            }
        }
        drop(st);
        // A tenant under its cap again may unblock a waiting item.
        self.shared.wake.notify_all();
    }
}
