//! docs/specs/metadata-on-state AC-46: a node whose registers are held in a
//! register store that answers every call 50 ms late (a slow state group)
//! acknowledges writes as fast as over one that answers at once: a write's
//! acknowledgement waits on its log, never on a commit register swap, while
//! publishes run beside the writes. Times are provisional (one sandbox).

#![cfg(all(feature = "reader", feature = "writer"))]
// ARITH: test counts and durations; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use oss_blob::register::RegisterRead;
use oss_blob::state::{MemState, StateStore};
use oss_blob::{BlobResult, ListPage, SwapOutcome};
use oss_node::meta_registers::MetaRegisters;

use crate::assemble::{call, config, start_with};

/// A register store answering each call `delay` late, counting its swaps.
struct Slow {
    inner: MemState,
    delay: Duration,
    swaps: AtomicU64,
}

impl Slow {
    fn wait(&self) {
        std::thread::sleep(self.delay);
    }
}

impl StateStore for Slow {
    fn read(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        self.wait();
        self.inner.read(key, buf)
    }

    fn swap(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.wait();
        self.swaps.fetch_add(1, Ordering::Relaxed);
        self.inner.swap(key, expected, value)
    }

    fn create(&self, key: &str, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.wait();
        self.inner.create(key, value)
    }

    fn delete(&self, key: &str, expected: u64) -> BlobResult<bool> {
        self.wait();
        self.inner.delete(key, expected)
    }

    // LIST: the in-memory register store, no object store.
    fn list(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        self.wait();
        // LIST: as above.
        self.inner.list(prefix, start_after, max_keys, visit)
    }
}

/// What writing documents one after another for `secs` measured: each
/// acknowledgement's time, sorted, and the commit swaps made meanwhile.
fn write(delay: Duration, secs: u64) -> (Vec<Duration>, u64) {
    let slow = Arc::new(Slow {
        inner: MemState::new(64 << 20),
        delay,
        swaps: AtomicU64::new(0),
    });
    let mut node = config();
    node.registers = MetaRegisters::held_in(Arc::clone(&slow) as Arc<dyn StateStore>);
    let (r, _store) = start_with(node, 256 << 20);
    // The first write opens the shard's register; not measured.
    assert_eq!(
        call(&r, "PUT", "/docs/_doc/0", Some(r#"{"n":0}"#)).status,
        201
    );
    let before = slow.swaps.load(Ordering::Relaxed);
    let mut took = Vec::new();
    let run = Instant::now();
    let mut i = 0u32;
    while run.elapsed() < Duration::from_secs(secs) {
        i += 1;
        let started = Instant::now();
        let put = call(&r, "PUT", &format!("/docs/_doc/{i}"), Some(r#"{"n":1}"#));
        took.push(started.elapsed());
        assert_eq!(put.status, 201, "{}", put.text());
    }
    took.sort_unstable();
    (took, slow.swaps.load(Ordering::Relaxed) - before)
}

fn at(sorted: &[Duration], percent: usize) -> Duration {
    sorted[(sorted.len() * percent / 100).min(sorted.len() - 1)]
}

#[test]
fn a_slow_register_store_never_holds_up_a_writes_acknowledgement() {
    let (fast, _) = write(Duration::ZERO, 3);
    let (slow, swaps) = write(Duration::from_millis(50), 3);
    eprintln!(
        "{} and {} acks p50/p99/max: at once {:?}/{:?}/{:?}, 50 ms late {:?}/{:?}/{:?}; {swaps} swaps",
        fast.len(),
        slow.len(),
        at(&fast, 50),
        at(&fast, 99),
        fast[fast.len() - 1],
        at(&slow, 50),
        at(&slow, 99),
        slow[slow.len() - 1],
    );
    // Publishes ran beside the writes, each at least 50 ms.
    assert!(swaps >= 5, "{swaps} commit swaps during the writes");
    assert!(
        at(&slow, 50) < at(&fast, 50) + Duration::from_millis(5),
        "the median acknowledgement waited on the register store"
    );
    assert!(
        at(&slow, 99) < Duration::from_millis(50),
        "an acknowledgement waited on a register call"
    );
}
