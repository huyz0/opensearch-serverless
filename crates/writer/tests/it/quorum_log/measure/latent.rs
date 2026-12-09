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
    fn sleep(self) {
        let extra = super::super::rig::jitter_uniform(self.jitter);
        std::thread::sleep(self.base.saturating_add(extra));
    }
}

/// `inner` behind S3-like waits, counting reads and writes.
pub(super) struct Latent {
    inner: Arc<dyn StateStore>,
    read: Wait,
    write: Wait,
    reads: AtomicU64,
    writes: AtomicU64,
}

impl Latent {
    pub(super) fn new(inner: Arc<dyn StateStore>, read: Wait, write: Wait) -> Self {
        Self {
            inner,
            read,
            write,
            reads: AtomicU64::new(0),
            writes: AtomicU64::new(0),
        }
    }

    /// Reads and writes so far.
    pub(super) fn counts(&self) -> (u64, u64) {
        (
            self.reads.load(Ordering::Relaxed),
            self.writes.load(Ordering::Relaxed),
        )
    }

    fn wrote(&self) {
        self.writes.fetch_add(1, Ordering::Relaxed);
        self.write.sleep();
    }
}

impl StateStore for Latent {
    fn max_value(&self) -> usize {
        self.inner.max_value()
    }

    fn read(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.read.sleep();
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
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.read.sleep();
        // LIST: passed through for the trait; the takeover never lists.
        self.inner.list(prefix, start_after, max_keys, visit)
    }
}
