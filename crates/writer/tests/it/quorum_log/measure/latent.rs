//! A register with S3-like latency and call counts, for the takeover
//! measurement (docs/specs/ebs-quorum-measure): reads sleep like a GET,
//! writes like a PUT, each a fixed base plus a uniform draw up to a jitter.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use oss_blob::{BlobResult, ListPage, RegisterRead, StateStore, SwapOutcome};

/// A base wait plus up to `jitter` more, drawn uniformly.
#[derive(Clone, Copy)]
pub(super) struct Wait {
    pub(super) base: Duration,
    pub(super) jitter: Duration,
}

impl Wait {
    /// Sleeps the wait; answers the microseconds it took.
    fn sleep(self) -> u64 {
        let extra = super::super::rig::jitter_uniform(self.jitter);
        let at = std::time::Instant::now();
        std::thread::sleep(self.base.saturating_add(extra));
        u64::try_from(at.elapsed().as_micros()).unwrap_or(u64::MAX)
    }
}

/// `inner` behind S3-like waits, counting reads and writes.
pub(super) struct Latent {
    inner: Arc<dyn StateStore>,
    read: Wait,
    write: Wait,
    reads: AtomicU64,
    writes: AtomicU64,
    waited: AtomicU64,
}

impl Latent {
    pub(super) fn new(inner: Arc<dyn StateStore>, read: Wait, write: Wait) -> Self {
        Self {
            inner,
            read,
            write,
            reads: AtomicU64::new(0),
            writes: AtomicU64::new(0),
            waited: AtomicU64::new(0),
        }
    }

    /// Reads and writes so far.
    pub(super) fn counts(&self) -> (u64, u64) {
        (
            self.reads.load(Ordering::Relaxed),
            self.writes.load(Ordering::Relaxed),
        )
    }

    /// Time spent waiting on the register so far, summed over calls
    /// (more than wall time where calls overlap).
    pub(super) fn waited(&self) -> Duration {
        Duration::from_micros(self.waited.load(Ordering::Relaxed))
    }

    fn wrote(&self) {
        self.writes.fetch_add(1, Ordering::Relaxed);
        self.waited.fetch_add(self.write.sleep(), Ordering::Relaxed);
    }

    fn was_read(&self) {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.waited.fetch_add(self.read.sleep(), Ordering::Relaxed);
    }
}

impl StateStore for Latent {
    fn max_value(&self) -> usize {
        self.inner.max_value()
    }

    fn read(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        self.was_read();
        self.inner.read(key, buf)
    }

    fn swap(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.wrote();
        self.inner.swap(key, expected, value)
    }

    fn create(&self, key: &str, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.wrote();
        self.inner.create(key, value)
    }

    fn delete(&self, key: &str, expected: u64) -> BlobResult<bool> {
        self.wrote();
        self.inner.delete(key, expected)
    }

    fn list(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        self.was_read();
        // LIST: passed through for the trait; the takeover never lists.
        self.inner.list(prefix, start_after, max_keys, visit)
    }
}
