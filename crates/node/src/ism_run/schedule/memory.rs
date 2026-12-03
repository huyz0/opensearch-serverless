//! The memory a step holds: reserved from the open-indexes pool before the
//! step claims its slot, and counted when it does not fit.

use std::sync::atomic::{AtomicU64, Ordering};

use oss_mem::{MemoryBudget, Pool, Reservation};

/// A step that did not fit.
#[derive(Debug)]
pub(super) struct Skipped;

/// The pool a scheduler draws from, when it has one.
#[derive(Default)]
pub(super) struct StepMemory {
    budget: Option<MemoryBudget>,
    skipped: AtomicU64,
}

impl StepMemory {
    pub(super) fn over(budget: MemoryBudget) -> Self {
        Self {
            budget: Some(budget),
            skipped: AtomicU64::new(0),
        }
    }

    /// Reserves `bytes`: `Ok(None)` with no pool, and ``Err(Skipped)` (counted) when
    /// the pool cannot hold them.
    pub(super) fn reserve(&self, bytes: usize) -> Result<Option<Reservation>, Skipped> {
        let Some(budget) = &self.budget else {
            return Ok(None);
        };
        budget
            .try_reserve(Pool::OpenIndexes, bytes)
            .map(Some)
            .map_err(|_| {
                self.skipped.fetch_add(1, Ordering::Relaxed);
                Skipped
            })
    }

    /// The steps skipped since the last call.
    pub(super) fn skipped(&self) -> u64 {
        self.skipped.swap(0, Ordering::Relaxed)
    }
}
