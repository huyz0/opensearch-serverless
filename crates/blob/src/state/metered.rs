//! A [`StateStore`] that counts its calls by kind
//! ([spec](../../../../docs/specs/ebs-cost-meter/SPEC.md)): in EBS mode
//! state operations are part of the bill, as requests are on S3.
//!
//! Every call is counted once, before its answer is known, so a failed one
//! is counted too: an `Err` from a write may have applied, and is billed.
//! The counts carry the backend's name. Over [`crate::BlobState`] the same
//! call is also an object-store request the store's meter counts: two
//! views of one cost, never to be added together.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::StateStore;
use crate::error::BlobResult;
use crate::register::{RegisterRead, SwapOutcome};
use crate::store::ListPage;

/// A kind of state operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateOp {
    /// [`StateStore::read`].
    Read,
    /// [`StateStore::swap`].
    Swap,
    /// [`StateStore::create`].
    Create,
    /// [`StateStore::delete`].
    Delete,
    /// [`StateStore::list`].
    List,
    /// [`StateStore::watch`].
    Watch,
    /// [`StateStore::list_values`].
    ListValues,
}

impl StateOp {
    /// Every kind, in a fixed order.
    pub const ALL: [Self; 7] = [
        Self::Read,
        Self::Swap,
        Self::Create,
        Self::Delete,
        Self::List,
        Self::Watch,
        Self::ListValues,
    ];

    /// The kind's name in stats.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Swap => "swap",
            Self::Create => "create",
            Self::Delete => "delete",
            Self::List => "list",
            Self::Watch => "watch",
            Self::ListValues => "list_values",
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// State operations counted by kind, for one backend.
#[derive(Debug)]
pub struct StateCounts {
    backend: &'static str,
    counts: [AtomicU64; StateOp::ALL.len()],
}

impl StateCounts {
    /// Counters at zero for `backend`.
    #[must_use]
    pub fn new(backend: &'static str) -> Self {
        Self {
            backend,
            counts: Default::default(),
        }
    }

    /// The backend counted.
    #[must_use]
    pub fn backend(&self) -> &'static str {
        self.backend
    }

    /// Operations of `op` so far.
    #[must_use]
    pub fn count(&self, op: StateOp) -> u64 {
        self.counts[op.index()].load(Ordering::Relaxed)
    }

    /// Every operation so far.
    #[must_use]
    pub fn total(&self) -> u64 {
        StateOp::ALL
            .iter()
            .map(|op| self.count(*op))
            .fold(0, u64::saturating_add)
    }

    /// The counts as JSON: the backend and each kind.
    #[must_use]
    pub fn json(&self) -> String {
        // ALLOC: one short line a stats read.
        let mut out = format!("{{\"backend\":\"{}\"", self.backend);
        for op in StateOp::ALL {
            // ALLOC: one field a kind, six.
            out.push_str(&format!(",\"{}\":{}", op.name(), self.count(op)));
        }
        out.push('}');
        out
    }

    fn add(&self, op: StateOp) {
        self.counts[op.index()].fetch_add(1, Ordering::Relaxed);
    }
}

/// A [`StateStore`] counting each call to the store it wraps.
pub struct MeteredState {
    inner: Arc<dyn StateStore>,
    counts: Arc<StateCounts>,
}

impl MeteredState {
    /// Counts calls to `inner` into `counts`.
    #[must_use]
    pub fn new(inner: Arc<dyn StateStore>, counts: Arc<StateCounts>) -> Self {
        Self { inner, counts }
    }

    /// The counts this store adds to.
    #[must_use]
    pub fn counts(&self) -> &Arc<StateCounts> {
        &self.counts
    }
}

impl StateStore for MeteredState {
    fn max_value(&self) -> usize {
        self.inner.max_value()
    }

    fn read(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        self.counts.add(StateOp::Read);
        self.inner.read(key, buf)
    }

    fn swap(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.counts.add(StateOp::Swap);
        self.inner.swap(key, expected, value)
    }

    fn create(&self, key: &str, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.counts.add(StateOp::Create);
        self.inner.create(key, value)
    }

    fn delete(&self, key: &str, expected: u64) -> BlobResult<bool> {
        self.counts.add(StateOp::Delete);
        self.inner.delete(key, expected)
    }

    // LIST: passes on the caller's one bounded listing; counted, not added.
    fn list(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        self.counts.add(StateOp::List);
        // LIST: the caller's one bounded page, passed on.
        self.inner.list(prefix, start_after, max_keys, visit)
    }

    fn watch(
        &self,
        prefix: &str,
        after: Option<u64>,
        max: usize,
        hold: std::time::Duration,
    ) -> BlobResult<Option<super::Watched>> {
        self.counts.add(StateOp::Watch);
        self.inner.watch(prefix, after, max, hold)
    }

    // LIST: passes on the caller's one bounded page; counted, not added.
    fn list_values(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_bytes: usize,
        visit: &mut dyn FnMut(&str, u64, &[u8]),
    ) -> BlobResult<Option<ListPage>> {
        self.counts.add(StateOp::ListValues);
        // LIST: the caller's one bounded page, passed on.
        self.inner
            .list_values(prefix, start_after, max_bytes, visit)
    }

    /// Counted as one read.
    fn generation(&self, key: &str) -> BlobResult<u64> {
        self.counts.add(StateOp::Read);
        self.inner.generation(key)
    }

    fn shaped_writes_are_native(&self) -> bool {
        self.inner.shaped_writes_are_native()
    }

    /// One swap when the backend has its own PUT, else each register step.
    fn put(&self, key: &str, value: &[u8]) -> BlobResult<()> {
        if !self.inner.shaped_writes_are_native() {
            return super::shaped::put_by_registers(self, key, value);
        }
        self.counts.add(StateOp::Swap);
        self.inner.put(key, value)
    }

    /// One delete when the backend has its own DELETE, else each step.
    fn remove(&self, key: &str) -> BlobResult<()> {
        if !self.inner.shaped_writes_are_native() {
            return super::shaped::remove_by_registers(self, key);
        }
        self.counts.add(StateOp::Delete);
        self.inner.remove(key)
    }
}

#[cfg(test)]
#[path = "metered_tests.rs"]
mod tests;
