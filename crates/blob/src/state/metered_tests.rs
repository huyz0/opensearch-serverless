//! docs/specs/ebs-cost-meter: MeteredState counts every call by kind
//! (`#[cfg(test)]` only).
// ARITH: test counts are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{MeteredState, StateCounts, StateOp};
use crate::error::{BlobError, BlobResult};
use crate::register::{ABSENT_GENERATION, RegisterRead, SwapOutcome};
use crate::state::{MemState, StateStore};
use crate::store::ListPage;

/// A store whose every third call fails, after which it answers as the
/// store it wraps.
struct Flaky {
    inner: MemState,
    calls: AtomicU64,
}

impl Flaky {
    fn fail(&self) -> BlobResult<()> {
        if self.calls.fetch_add(1, Ordering::Relaxed) % 3 == 2 {
            Err(BlobError::Unavailable)
        } else {
            Ok(())
        }
    }
}

impl StateStore for Flaky {
    fn read(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        self.fail()?;
        self.inner.read(key, buf)
    }

    fn swap(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.fail()?;
        self.inner.swap(key, expected, value)
    }

    fn create(&self, key: &str, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.fail()?;
        self.inner.create(key, value)
    }

    fn delete(&self, key: &str, expected: u64) -> BlobResult<bool> {
        self.fail()?;
        self.inner.delete(key, expected)
    }

    // LIST: a test store's bounded page.
    fn list(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        self.fail()?;
        // LIST: a test store's bounded page, passed on.
        self.inner.list(prefix, start_after, max_keys, visit)
    }

    // LIST: a test store's bounded page with values.
    fn list_values(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_bytes: usize,
        visit: &mut dyn FnMut(&str, u64, &[u8]),
    ) -> BlobResult<Option<ListPage>> {
        self.fail()?;
        // LIST: a test store's bounded page, passed on.
        self.inner
            .list_values(prefix, start_after, max_bytes, visit)
    }
}

/// The generation `store` holds at `key`, or the absent one.
fn generation(store: &dyn StateStore, key: &str) -> u64 {
    match store.read(key, &mut [0u8; 64]) {
        Ok(Some(read)) => read.generation,
        _ => ABSENT_GENERATION,
    }
}

/// The answers of one call, comparable across two stores: swaps and
/// deletes go from the generation the store holds, read first.
fn call(store: &dyn StateStore, op: StateOp, key: &str, value: &[u8]) -> String {
    let mut buf = [0u8; 64];
    let applied = |o: SwapOutcome| matches!(o, SwapOutcome::Applied(_));
    match op {
        StateOp::Read => format!("{:?}", store.read(key, &mut buf).map(|r| r.map(|r| r.len))),
        StateOp::Swap => {
            let at = generation(store, key);
            format!("{:?}", store.swap(key, at, value).map(applied))
        }
        StateOp::Create => format!("{:?}", store.create(key, value).map(applied)),
        StateOp::Delete => {
            let at = generation(store, key);
            format!("{:?}", store.delete(key, at))
        }
        StateOp::List => {
            let mut keys = Vec::new();
            // LIST: one page of at most ten test keys.
            let page = store.list("k", None, 10, &mut |k, _| keys.push(k.to_owned()));
            format!("{:?} {keys:?}", page.is_ok())
        }
        StateOp::ListValues => {
            let mut seen = Vec::new();
            // LIST: one page of at most ten test values.
            let page = store.list_values("k", None, 1 << 10, &mut |k, _, v| {
                seen.push((k.to_owned(), v.to_vec()));
            });
            format!("{:?} {seen:?}", page.map(|p| p.map(|p| p.keys)))
        }
        StateOp::Watch => format!(
            "{:?}",
            store.watch("k", Some(0), 10, std::time::Duration::ZERO)
        ),
    }
}

// docs/specs/ebs-cost-meter AC-1
#[test]
fn every_call_is_counted_once_by_kind_failures_too_and_answered_unchanged() {
    let flaky = || {
        Arc::new(Flaky {
            inner: MemState::new(1 << 20),
            calls: AtomicU64::new(0),
        })
    };
    let (plain, wrapped) = (flaky(), flaky());
    let counts = Arc::new(StateCounts::new("memory"));
    let metered = MeteredState::new(wrapped, Arc::clone(&counts));
    let mut issued = [0u64; 7];
    let mut seed = 0x9e37_79b9_u64;
    for i in 0..500 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let op = StateOp::ALL[(seed % 7) as usize];
        let key = format!("k{}", seed % 7);
        let value = format!("v{i}");
        assert_eq!(
            call(&metered, op, &key, value.as_bytes()),
            call(&*plain, op, &key, value.as_bytes()),
            "{op:?} {key}"
        );
        issued[op.index()] += 1;
        if matches!(op, StateOp::Swap | StateOp::Delete) {
            issued[StateOp::Read.index()] += 1;
        }
    }
    for op in StateOp::ALL {
        assert_eq!(counts.count(op), issued[op.index()], "{op:?}");
    }
    assert_eq!(counts.total(), issued.iter().sum::<u64>());
    assert_eq!(metered.max_value(), plain.max_value());
    let json = counts.json();
    assert!(
        json.starts_with("{\"backend\":\"memory\",\"read\":"),
        "{json}"
    );
    assert!(
        json.contains(&format!("\"list\":{},", issued[4]))
            && json.contains(&format!("\"watch\":{},", issued[5]))
            && json.ends_with(&format!("\"list_values\":{}}}", issued[6])),
        "{json}"
    );
}
