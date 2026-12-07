//! [`LocalFirst`]: serves GETs of copied blobs from local disk, and sends
//! everything else to the remote store.

use std::sync::Arc;

use crate::chunk::{ChunkSink, ChunkSource};
use crate::error::{BlobError, BlobResult};
use crate::fs::FsStore;
use crate::meter::Meter;
use crate::register::{RegisterRead, SwapOutcome};
use crate::store::{BlobStore, ByteRange, CreateOutcome, GetOutcome, ListPage, ObjectMeta};

/// A store over a local [`FsStore`] and a remote one, for the hybrid mode
/// only, where the remote stays the durable copy (ADR 0900). A GET of a key
/// under one of the copied prefixes is served locally when the local store
/// holds it, and from the remote when it does not, or when the local read
/// fails before its first byte (a range past the end of a truncated copy
/// included). A delete of such a key removes the local copy after the
/// remote one, so a read after a delete never finds it. Every other call
/// goes to the remote only: the writer's own new blobs are not written
/// through, and the prefix set is fixed when the store is made.
///
/// Only immutable blobs may sit under a copied prefix: segment blobs, whose
/// keys are never reused. A key that is overwritten (a manifest, a
/// register) must not be under one, or a stale local copy would be served.
/// [`BlobStore::meter`] is the remote's, so request budgets count only
/// remote requests; the local store's meter counts local reads.
pub struct LocalFirst {
    local: Arc<FsStore>,
    remote: Arc<dyn BlobStore>,
    prefixes: Vec<String>,
}

impl LocalFirst {
    /// Serves keys starting with any of `prefixes` from `local` first.
    ///
    /// # Errors
    ///
    /// [`BlobError::InvalidArgument`] for an empty prefix, which would
    /// serve manifests and registers from the cache.
    pub fn new(
        local: Arc<FsStore>,
        remote: Arc<dyn BlobStore>,
        prefixes: Vec<String>,
    ) -> BlobResult<Self> {
        if prefixes.iter().any(String::is_empty) {
            return Err(BlobError::InvalidArgument("empty copied prefix"));
        }
        Ok(Self {
            local,
            remote,
            prefixes,
        })
    }

    /// The local store.
    #[must_use]
    pub fn local(&self) -> &FsStore {
        &self.local
    }

    /// The remote store.
    #[must_use]
    pub fn remote(&self) -> &dyn BlobStore {
        &*self.remote
    }

    fn copied(&self, key: &str) -> bool {
        self.prefixes.iter().any(|p| key.starts_with(p.as_str()))
    }
}

/// Counts the bytes a sink took, so a failed local read can fall back to
/// the remote only while the caller has seen nothing.
struct Counted<'a> {
    inner: &'a mut dyn ChunkSink,
    bytes: u64,
}

impl ChunkSink for Counted<'_> {
    fn accept(&mut self, chunk: &[u8]) -> BlobResult<()> {
        self.bytes = self.bytes.saturating_add(chunk.len() as u64);
        self.inner.accept(chunk)
    }
}

impl BlobStore for LocalFirst {
    fn meter(&self) -> &Meter {
        self.remote.meter()
    }

    fn get(
        &self,
        key: &str,
        range: ByteRange,
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome> {
        if self.copied(key) {
            let mut counted = Counted {
                inner: sink,
                bytes: 0,
            };
            match self.local.get(key, range, buf, &mut counted) {
                Ok(out) => return Ok(out),
                Err(e) if counted.bytes > 0 => return Err(e),
                Err(_) => {}
            }
            return self.remote.get(key, range, buf, counted.inner);
        }
        self.remote.get(key, range, buf, sink)
    }

    fn put(&self, key: &str, body: &mut dyn ChunkSource, buf: &mut [u8]) -> BlobResult<()> {
        self.remote.put(key, body, buf)
    }

    fn create_if_absent(
        &self,
        key: &str,
        body: &mut dyn ChunkSource,
        buf: &mut [u8],
    ) -> BlobResult<CreateOutcome> {
        self.remote.create_if_absent(key, body, buf)
    }

    fn head(&self, key: &str) -> BlobResult<Option<ObjectMeta>> {
        self.remote.head(key)
    }

    fn age_millis(&self, key: &str) -> BlobResult<Option<u64>> {
        self.remote.age_millis(key)
    }

    fn delete(&self, key: &str) -> BlobResult<()> {
        self.remote.delete(key)?;
        if self.copied(key) {
            self.local.delete(key)?;
        }
        Ok(())
    }

    fn delete_many(&self, keys: &[&str]) -> BlobResult<()> {
        self.remote.delete_many(keys)?;
        for key in keys.iter().filter(|k| self.copied(k)) {
            self.local.delete(key)?;
        }
        Ok(())
    }

    // LIST: forwarded to the remote, one page per call, as the caller asked.
    fn list_prefix(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        // LIST: the caller's one page, sent to the remote.
        self.remote
            .list_prefix(prefix, start_after, max_keys, visit)
    }

    // LIST: forwarded to the remote, one page per call, as the caller asked.
    fn list_children(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_children: usize,
        visit: &mut dyn FnMut(&str),
    ) -> BlobResult<ListPage> {
        // LIST: the caller's one page, sent to the remote.
        self.remote
            .list_children(prefix, start_after, max_children, visit)
    }

    fn read_register(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        self.remote.read_register(key, buf)
    }

    fn swap_register(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.remote.swap_register(key, expected, value)
    }

    fn create_register(&self, key: &str, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.remote.create_register(key, value)
    }

    fn delete_register(&self, key: &str, expected: u64) -> BlobResult<bool> {
        self.remote.delete_register(key, expected)
    }

    fn validate_key(&self, key: &str) -> BlobResult<()> {
        self.remote.validate_key(key)
    }
}
