//! [`BlobState`]: object-store registers behind the [`StateStore`] seam.

use std::sync::Arc;

use super::StateStore;
use crate::chunk::SliceSource;
use crate::error::BlobResult;
use crate::register::{RegisterRead, SwapOutcome};
use crate::store::{BlobStore, ListPage};

/// Registers on a [`BlobStore`]: each method is exactly one call of the
/// store's own, so the requests and the meter are those of the direct call.
#[derive(Clone)]
pub struct BlobState {
    store: Arc<dyn BlobStore>,
}

impl BlobState {
    /// Adapts `store`.
    pub fn new(store: Arc<dyn BlobStore>) -> Self {
        Self { store }
    }

    /// The store underneath, for its meter.
    pub fn store(&self) -> &Arc<dyn BlobStore> {
        &self.store
    }
}

impl std::fmt::Debug for BlobState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlobState").finish_non_exhaustive()
    }
}

impl StateStore for BlobState {
    fn read(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        self.store.read_register(key, buf)
    }

    fn swap(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.store.swap_register(key, expected, value)
    }

    fn create(&self, key: &str, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.store.create_register(key, value)
    }

    fn delete(&self, key: &str, expected: u64) -> BlobResult<bool> {
        self.store.delete_register(key, expected)
    }

    // LIST: forwards the caller's one page; the caller justifies it.
    fn list(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        // LIST: one page, forwarded.
        self.store.list_prefix(prefix, start_after, max_keys, visit)
    }

    fn shaped_writes_are_native(&self) -> bool {
        true
    }

    fn put(&self, key: &str, value: &[u8]) -> BlobResult<()> {
        self.store
            .put(key, &mut SliceSource::new(value), &mut [0u8; PUT_CHUNK])
    }

    fn remove(&self, key: &str) -> BlobResult<()> {
        self.store.delete(key)
    }
}

/// The copy buffer of [`BlobState`]'s PUT: values sent this way are small.
const PUT_CHUNK: usize = 4096;
