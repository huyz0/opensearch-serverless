//! The opens of one planned state, run at once: a restored or taken-over
//! primary's writer reads its whole commit from the bucket as it opens
//! (seconds a GiB), so opening the copies of a state one after the other
//! adds those reads up while the manager waits for each to start.
//!
//! The copies stay resident once open whether they open one at a time or
//! at once, so a batch reaches the same memory as the serial opens, only
//! sooner: at most [`MOST_AT_ONCE`] commits read at a time.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Mutex, PoisonError};

use oss_stock_cluster_state::ClusterState;

use super::engine::Engine;
use super::plan::Assigned;
use super::stop::MOST_AT_ONCE;

/// How one copy's open ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Opened {
    /// Open and held by the engine.
    Open,
    /// Refused, with the engine's reason.
    Refused(String),
    /// The open panicked: whatever it took may still be held.
    Panicked,
    /// Not tried: the member was stopping before its turn.
    NotRun,
}

/// Opens each of `copies` on `engine`, as many at once as the engine
/// allows, starting none once `stopping` answers true: the outcomes, in
/// the order of `copies`, and how many ran at once.
pub(crate) fn open_all(
    engine: &dyn Engine,
    state: &ClusterState,
    copies: &[Assigned],
    stopping: &(dyn Fn() -> bool + Sync),
) -> (Vec<Opened>, usize) {
    let open = |assigned: &Assigned| {
        if stopping() {
            return Opened::NotRun;
        }
        match catch_unwind(AssertUnwindSafe(|| engine.open(state, assigned))) {
            Ok(Ok(())) => Opened::Open,
            Ok(Err(why)) => Opened::Refused(why),
            Err(_) => Opened::Panicked,
        }
    };
    let workers = engine
        .opens_at_once()
        .clamp(1, MOST_AT_ONCE)
        .min(copies.len());
    if workers <= 1 {
        // ALLOC: one outcome a copy of the state.
        return (copies.iter().map(open).collect(), 1);
    }
    let next = Mutex::new(copies.iter().enumerate());
    // ALLOC: one outcome a copy of the state.
    let outcomes = Mutex::new(vec![Opened::NotRun; copies.len()]);
    let worker = || {
        loop {
            let taken = next.lock().unwrap_or_else(PoisonError::into_inner).next();
            let Some((at, assigned)) = taken else { return };
            let outcome = open(assigned);
            if let Some(slot) = outcomes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_mut(at)
            {
                *slot = outcome;
            }
        }
    };
    let mut started: usize = 1;
    std::thread::scope(|scope| {
        for _ in 1..workers {
            // A thread that does not start leaves its opens to the others.
            if std::thread::Builder::new()
                .name("stock-open".into())
                .spawn_scoped(scope, worker)
                .is_ok()
            {
                started = started.saturating_add(1);
            }
        }
        worker();
    });
    let outcomes = outcomes
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner);
    (outcomes, started)
}

#[cfg(test)]
#[path = "opens_tests.rs"]
mod tests;
