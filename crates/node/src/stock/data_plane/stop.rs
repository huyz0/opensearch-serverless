//! The closes of a stopping member: every copy held, as many at once as
//! the engine allows, none started past the stop's deadline. A copy left
//! open stays held, as after a kill: a successor replays this member's
//! write log once its lease is revoked or lapses.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use oss_stock_wire::shard::ShardId;

use super::engine::Engine;
use super::plan::Ledger;

/// The most closes a stop runs at once, whatever the engine says.
pub(crate) const MOST_AT_ONCE: usize = 16;

/// What a stop's closes did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Closes {
    /// Copies closed.
    pub(crate) closed: usize,
    /// Copies left held: their close would have started past the deadline.
    pub(crate) left: usize,
}

/// Closes every copy `ledger` holds on `engine`, starting none at or past
/// `by`. A close that panics counts as closed: it is not tried again.
pub(crate) fn close_all(
    ledger: &Mutex<Ledger>,
    engine: &dyn Engine,
    by: Option<Instant>,
) -> Closes {
    let lock = || ledger.lock().unwrap_or_else(PoisonError::into_inner);
    // ALLOC: the shards held, once at stop.
    let held: Vec<ShardId> = lock().held().map(|a| a.shard.clone()).collect();
    let total = held.len();
    let queue = Mutex::new(held.into_iter());
    let closed = AtomicUsize::new(0);
    let worker = || {
        loop {
            if by.is_some_and(|by| Instant::now() >= by) {
                return;
            }
            let next = queue.lock().unwrap_or_else(PoisonError::into_inner).next();
            let Some(shard) = next else { return };
            lock().closed(&shard);
            if catch_unwind(AssertUnwindSafe(|| engine.close(&shard))).is_err() {
                oss_obs::error!(
                    "stock copy close panicked at stop",
                    index = shard.index.name.as_str(),
                    shard = shard.id
                );
            }
            closed.fetch_add(1, Ordering::Relaxed);
        }
    };
    let workers = engine.closes_at_once().clamp(1, MOST_AT_ONCE).min(total);
    let mut started: usize = 1;
    std::thread::scope(|scope| {
        for _ in 1..workers {
            // A thread that does not start leaves its closes to the others.
            if std::thread::Builder::new()
                .name("stock-stop-close".into())
                .spawn_scoped(scope, worker)
                .is_ok()
            {
                started = started.saturating_add(1);
            }
        }
        worker();
    });
    let closed = closed.into_inner();
    let done = Closes {
        closed,
        left: total.saturating_sub(closed),
    };
    oss_obs::info!(
        "stock copies closed at stop",
        closed = done.closed,
        left_held = done.left,
        at_once = started.min(workers.max(1))
    );
    done
}

#[cfg(test)]
#[path = "stop_tests.rs"]
mod tests;
