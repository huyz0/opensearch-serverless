//! The replica's upkeep (docs/specs/ebs-quorum-upkeep U2): a node thread
//! that reads the register of each writer whose epochs here may be stale
//! and has the replica forget the epochs it no longer lists. Requests are
//! made here, never under the replica's lock: the replica crate takes no
//! store. Also the hook for the node's own quorum log upkeep (U1).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_blob::StateStore;
use oss_blob::register::ABSENT_GENERATION;
use oss_cluster::log_ensemble::Ensembles;

use super::ReplicaSlot;

/// The first wait between register reads of one writer, and the wait
/// after one that dropped an epoch.
pub const FIRST_WAIT: Duration = Duration::from_secs(60);
/// The longest wait between register reads of one writer.
pub const MAX_WAIT: Duration = Duration::from_secs(3600);
/// How often the upkeep thread looks.
pub const TICK: Duration = Duration::from_secs(10);

/// A writer's register, as the upkeep needs it.
pub trait Registers: Send + Sync {
    /// The register floor and the epochs it lists; `None` when it cannot
    /// be read, is absent, or breaks the format: then nothing is dropped.
    fn listed(&self, writer: &str) -> Option<(u64, Vec<u64>)>;
}

/// Registers in the cluster's state store.
pub struct StoreRegisters {
    state: Arc<dyn StateStore>,
    base: String,
}

impl StoreRegisters {
    /// The registers under `base` in `state`.
    #[must_use]
    pub fn new(state: Arc<dyn StateStore>, base: &str) -> Self {
        Self {
            state,
            // ALLOC: the base, once a node.
            base: base.to_owned(),
        }
    }
}

impl Registers for StoreRegisters {
    fn listed(&self, writer: &str) -> Option<(u64, Vec<u64>)> {
        let read = Ensembles::new(self.state.as_ref(), &self.base, writer)
            .ok()?
            .read()
            .ok()?;
        if read.generation == ABSENT_GENERATION {
            return None;
        }
        // ALLOC: at most the register's epoch bound.
        let listed = read.ensemble.epochs.iter().map(|e| e.epoch).collect();
        Some((read.ensemble.floor, listed))
    }
}

/// When a writer's register is next read.
struct Next {
    /// `None` once a read showed the replica holds only the register's
    /// floor epoch: a register never drops its highest epoch, so nothing
    /// here can go until a newer epoch is held (a collected dead writer
    /// ends like this, and is never read again).
    at: Option<Instant>,
    wait: Duration,
    /// The highest epoch held when last looked at: a new one resets the wait.
    top: u64,
}

/// The node's own quorum log upkeep: epochs dropped from its register.
pub type OwnUpkeep = Box<dyn Fn() -> usize + Send + Sync>;

/// The upkeep of one node's replica.
pub struct Upkeep {
    slot: Arc<ReplicaSlot>,
    registers: Box<dyn Registers>,
    own: Option<OwnUpkeep>,
    next: Mutex<HashMap<Box<str>, Next>>,
    reads: AtomicU64,
    dropped: AtomicU64,
}

impl Upkeep {
    /// The upkeep of `slot`'s replica, reading `registers`, and running
    /// `own` (the node's quorum log upkeep) each tick when given.
    #[must_use]
    pub fn new(
        slot: Arc<ReplicaSlot>,
        registers: Box<dyn Registers>,
        own: Option<OwnUpkeep>,
    ) -> Self {
        Self {
            slot,
            registers,
            own,
            // ALLOC: one entry a writer with stale epochs here, at most MAX_WRITERS.
            next: Mutex::new(HashMap::new()),
            reads: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
        }
    }

    /// Register reads made, and epochs the replica dropped.
    #[must_use]
    pub fn counts(&self) -> (u64, u64) {
        (
            self.reads.load(Ordering::Relaxed),
            self.dropped.load(Ordering::Relaxed),
        )
    }

    /// One look at `now`: the own upkeep, then, for each writer whose
    /// epochs here may be stale and whose wait passed, one register read
    /// and a forget. A read that drops nothing doubles the writer's wait up
    /// to [`MAX_WAIT`]; one that drops an epoch, or a new epoch held,
    /// brings it back to [`FIRST_WAIT`]. Writers with nothing stale are
    /// never read, nor is one left holding only its register's floor epoch
    /// until it holds a newer one.
    pub fn tick(&self, now: Instant) {
        if let Some(own) = &self.own {
            own();
        }
        let Some(replica) = self.slot.replica() else {
            return;
        };
        let held: Vec<_> = replica
            .held_epochs()
            .into_iter()
            .filter(|h| h.stale())
            .collect();
        let mut next = self.next.lock().unwrap_or_else(PoisonError::into_inner);
        next.retain(|w, _| held.iter().any(|h| &h.writer == w));
        for h in held {
            let top = h.epochs.last().copied().unwrap_or(0);
            let entry = next.entry(h.writer.clone()).or_insert(Next {
                at: Some(now),
                wait: FIRST_WAIT,
                top,
            });
            if top > entry.top {
                *entry = Next {
                    at: Some(now),
                    wait: FIRST_WAIT,
                    top,
                };
            }
            if entry.at.is_none_or(|at| now < at) {
                continue;
            }
            self.reads.fetch_add(1, Ordering::Relaxed);
            let mut parked = false;
            let dropped = self
                .registers
                .listed(&h.writer)
                .and_then(|(floor, listed)| {
                    let dropped = replica.forget(&h.writer, floor, &listed).ok()?;
                    parked = replica
                        .held_epochs()
                        .iter()
                        .find(|now| now.writer == h.writer)
                        .is_none_or(|now| now.epochs == [floor]);
                    Some(dropped)
                })
                .unwrap_or(0);
            self.dropped.fetch_add(
                u64::try_from(dropped).unwrap_or(u64::MAX),
                Ordering::Relaxed,
            );
            entry.wait = if dropped > 0 {
                FIRST_WAIT
            } else {
                entry.wait.saturating_mul(2).min(MAX_WAIT)
            };
            entry.at = if parked {
                None
            } else {
                Some(now.checked_add(entry.wait).unwrap_or(now))
            };
        }
    }
}

#[cfg(test)]
mod tests;
