//! A `MemState` wrapper for the holdings tests.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use oss_blob::{BlobError, BlobResult, ListPage, MemState, RegisterRead, StateStore, SwapOutcome};

/// A deleted key, and the registers written right after its delete.
pub type AfterDelete = (String, Vec<(String, Vec<u8>)>);

/// `MemState` counting reads, swaps, deletes and listings, with faults
/// armed one at a time: lose the answer of the next swap after applying
/// it, fail the next swap before applying it, answer every swap with a
/// conflict or one error, fail reads, rewrite one register right after it
/// is read, with its own value or another, and hold small values only.
pub struct Counted {
    pub inner: MemState,
    pub reads: AtomicUsize,
    pub swaps: AtomicUsize,
    pub deletes: AtomicUsize,
    pub lists: AtomicUsize,
    pub lose_next: AtomicBool,
    pub fail_next: AtomicBool,
    pub always_conflict: AtomicBool,
    pub swap_error: Mutex<Option<BlobError>>,
    pub read_error: Mutex<Option<BlobError>>,
    /// A key, and the value to write there right after it is next read
    /// (`None` for the value read).
    pub rewrite_after_read: Mutex<Option<(String, Option<Vec<u8>>)>>,
    /// A key, and the registers to write right after it is deleted.
    pub after_delete: Mutex<Option<AfterDelete>>,
    pub max_value: usize,
    /// How long each read takes.
    pub read_delay: Mutex<Option<std::time::Duration>>,
    /// Reads running now, and the most at once.
    pub reading: AtomicUsize,
    pub most_reading: AtomicUsize,
}

impl Counted {
    pub fn new() -> Arc<Self> {
        Self::with_max(1 << 20)
    }

    pub fn with_max(max_value: usize) -> Arc<Self> {
        Arc::new(Self {
            inner: MemState::new(64 << 20),
            reads: AtomicUsize::new(0),
            swaps: AtomicUsize::new(0),
            deletes: AtomicUsize::new(0),
            lists: AtomicUsize::new(0),
            lose_next: AtomicBool::new(false),
            fail_next: AtomicBool::new(false),
            always_conflict: AtomicBool::new(false),
            swap_error: Mutex::new(None),
            read_error: Mutex::new(None),
            rewrite_after_read: Mutex::new(None),
            after_delete: Mutex::new(None),
            max_value,
            read_delay: Mutex::new(None),
            reading: AtomicUsize::new(0),
            most_reading: AtomicUsize::new(0),
        })
    }

    /// Reads, swaps and listings so far.
    pub fn calls(&self) -> (usize, usize, usize) {
        (
            self.reads.load(Ordering::Relaxed),
            self.swaps.load(Ordering::Relaxed),
            self.lists.load(Ordering::Relaxed),
        )
    }
}

impl StateStore for Counted {
    fn max_value(&self) -> usize {
        self.max_value
    }

    fn read(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        let now = self
            .reading
            .fetch_add(1, Ordering::SeqCst)
            .saturating_add(1);
        self.most_reading.fetch_max(now, Ordering::SeqCst);
        let delay = *self.read_delay.lock().unwrap();
        if let Some(delay) = delay {
            std::thread::sleep(delay);
        }
        self.reading.fetch_sub(1, Ordering::SeqCst);
        if let Some(e) = self.read_error.lock().unwrap().clone() {
            return Err(e);
        }
        let read = self.inner.read(key, buf)?;
        let mut rewrite = self.rewrite_after_read.lock().unwrap();
        if let Some(found) = read
            && rewrite.as_ref().is_some_and(|(k, _)| k == key)
            && let Some((_, value)) = rewrite.take()
        {
            let value = value.unwrap_or_else(|| buf.get(..found.len).unwrap_or(&[]).to_vec());
            self.inner.swap(key, found.generation, &value)?;
        }
        Ok(read)
    }

    fn swap(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.swaps.fetch_add(1, Ordering::Relaxed);
        if let Some(e) = self.swap_error.lock().unwrap().clone() {
            return Err(e);
        }
        if self.always_conflict.load(Ordering::Relaxed) {
            return Ok(SwapOutcome::Conflict(None));
        }
        if self.fail_next.swap(false, Ordering::Relaxed) {
            return Err(BlobError::Unavailable);
        }
        let outcome = self.inner.swap(key, expected, value)?;
        if self.lose_next.swap(false, Ordering::Relaxed) {
            return Err(BlobError::Unavailable);
        }
        Ok(outcome)
    }

    fn create(&self, key: &str, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.inner.create(key, value)
    }

    fn delete(&self, key: &str, expected: u64) -> BlobResult<bool> {
        self.deletes.fetch_add(1, Ordering::Relaxed);
        let deleted = self.inner.delete(key, expected)?;
        let mut after = self.after_delete.lock().unwrap();
        if deleted && after.as_ref().is_some_and(|(k, _)| k == key) {
            for (k, value) in after.take().map(|(_, w)| w).unwrap_or_default() {
                let mut buf = vec![0u8; 1 << 16];
                let at = self
                    .inner
                    .read(&k, &mut buf)?
                    .map_or(oss_blob::register::ABSENT_GENERATION, |r| r.generation);
                self.inner.swap(&k, at, &value)?;
            }
        }
        Ok(deleted)
    }

    fn list(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        self.lists.fetch_add(1, Ordering::Relaxed);
        // LIST: counted so the tests can assert a read lists nothing.
        self.inner.list(prefix, start_after, max_keys, visit)
    }
}
