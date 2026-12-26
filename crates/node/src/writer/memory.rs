//! What a writer keeps resident for its open shards, charged to the
//! `writer_shards` pool (ADR 0219): each slot's directory, from the commit
//! it restores to the files it flushes and merges. A serverless node counts
//! it and refuses nothing; a stock member reserves it before a shard opens
//! and refuses an open, and writes, past what the pool holds.

use std::sync::OnceLock;

use lucene_store::{ByteBuffersDirectory, Directory};
use oss_format::CommitManifest;
use oss_mem::{MemoryBudget, Pool, Reservation};

use super::WriterRole;

/// The words every refusal for this pool starts with, which the opener
/// reads to give the head it took back.
pub(super) const REFUSED: &str = "[writer_shards] circuit breaker:";

/// How a role charges its shards.
pub(super) struct ShardMemory {
    budget: MemoryBudget,
    /// Whether an open is refused past the pool, and writes past its limit.
    reserve: bool,
    /// What the pool holds for merges from the start, out of the shards'
    /// reach: counted in its use already.
    merge_held: usize,
}

impl ShardMemory {
    /// The bytes open shards may hold before an open is refused.
    fn admission_limit(&self) -> usize {
        self.budget
            .limit(Pool::WriterShards)
            .saturating_sub(self.merge_held)
    }

    /// The reservation a shard opening with `expected` bytes takes before
    /// its files are read.
    fn before_open(&self, what: &str, expected: u64) -> Result<Reservation, String> {
        let wanted = usize::try_from(expected).unwrap_or(usize::MAX);
        // Never refused itself: a counting role's pool may already be past
        // its limit, and a reserving role's refusal is the grow's, named.
        let mut held = self.budget.empty(Pool::WriterShards);
        if !self.reserve {
            held.charge_past_limit(wanted);
            return Ok(held);
        }
        self.grow(what, &mut held, wanted)?;
        Ok(held)
    }

    /// Grows `held` by `extra`, refused by name past the pool: for good when
    /// the shard alone could never fit beside what merges hold.
    fn grow(&self, what: &str, held: &mut Reservation, extra: usize) -> Result<(), String> {
        let limit = self.admission_limit();
        let wanted = held.bytes().saturating_add(extra);
        if wanted > limit {
            // ALLOC: error path; one message.
            return Err(format!(
                "{REFUSED} {what} needs [{wanted}] bytes, more than the [{limit}] open shards may \
                 hold, durability PERMANENT"
            ));
        }
        held.try_grow(extra).map_err(|e| {
            // ALLOC: error path; one message.
            format!(
                "{REFUSED} {what} needs [{extra}] more bytes with [{}] in use of [{}], \
                     durability TRANSIENT",
                e.in_use, e.limit
            )
        })?;
        Ok(())
    }

    /// Sets `held` to what `dir` holds once its files are read: a stock
    /// member refuses what the pool cannot take.
    fn after_fill(
        &self,
        what: &str,
        held: &mut Reservation,
        dir: &ByteBuffersDirectory,
    ) -> Result<(), String> {
        let actual = usize::try_from(listed_bytes(dir)).unwrap_or(usize::MAX);
        if !self.reserve || actual <= held.bytes() {
            held.charge_past_limit(actual);
            return Ok(());
        }
        let extra = actual.saturating_sub(held.bytes());
        self.grow(what, held, extra)
    }

    /// Whether writes are refused: a stock member's shards holding more than
    /// its pool leaves them beside what merges hold.
    fn refuses_writes(&self) -> bool {
        self.reserve
            && self.budget.in_use(Pool::WriterShards) > self.budget.limit(Pool::WriterShards)
    }
}

/// The bytes the files of `dir` hold now. A local listing: no request.
pub(super) fn listed_bytes(dir: &ByteBuffersDirectory) -> u64 {
    let Ok(names) = dir.list_all() else {
        return 0;
    };
    names
        .iter()
        .filter_map(|name| dir.file_length(name).ok())
        .fold(0u64, u64::saturating_add)
}

/// The bytes of the files the commit `manifest` names whose length it
/// gives: what restoring it reads into memory, less files of unknown length.
pub(super) fn commit_bytes(manifest: &[u8]) -> u64 {
    CommitManifest::parse(manifest).map_or(0, |m| {
        m.files()
            .iter()
            .filter_map(|f| f.length)
            .fold(0u64, u64::saturating_add)
    })
}

/// A shard's charge, held by its slot.
pub(super) struct Charge {
    held: Reservation,
}

impl Charge {
    /// Sets the charge to what `dir` holds: after a flush or a merge, never
    /// refused.
    pub(super) fn recharge(&mut self, dir: &ByteBuffersDirectory) {
        let actual = usize::try_from(listed_bytes(dir)).unwrap_or(usize::MAX);
        self.held.charge_past_limit(actual);
    }
}

impl WriterRole {
    /// Charges this role's open shards to `budget`'s `writer_shards` pool,
    /// reserving before each open when `reserve`; `merge_held` is what the
    /// pool already holds for merges. Only the first call counts.
    pub fn set_shard_memory(&self, budget: &MemoryBudget, reserve: bool, merge_held: usize) {
        let _ = self.counters.memory.set(ShardMemory {
            budget: budget.clone(),
            reserve,
            merge_held,
        });
    }

    /// Whether this role refuses writes now: its shards hold more than its
    /// pool, on a role that reserves.
    pub fn shard_memory_full(&self) -> bool {
        self.counters
            .memory
            .get()
            .is_some_and(ShardMemory::refuses_writes)
    }

    /// The reservation a shard opening `expected` bytes takes before its
    /// files are read; none on a role that charges nothing.
    pub(super) fn reserve_open(
        &self,
        what: &str,
        expected: u64,
    ) -> Result<Option<Reservation>, String> {
        self.counters
            .memory
            .get()
            .map(|m| m.before_open(what, expected))
            .transpose()
    }

    /// The charge of a shard whose files `dir` now holds, from `held`.
    pub(super) fn charge_filled(
        &self,
        what: &str,
        held: Option<Reservation>,
        dir: &ByteBuffersDirectory,
    ) -> Result<Option<Charge>, String> {
        let (Some(memory), Some(mut held)) = (self.counters.memory.get(), held) else {
            return Ok(None);
        };
        memory.after_fill(what, &mut held, dir)?;
        Ok(Some(Charge { held }))
    }
}

/// The once-set slot for a role's [`ShardMemory`].
pub(super) type ShardMemorySlot = OnceLock<ShardMemory>;

#[cfg(test)]
#[path = "memory_tests.rs"]
mod tests;
