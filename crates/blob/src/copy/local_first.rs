//! [`LocalFirst`]: serves GETs inside held extents from local disk, and
//! sends everything else to the remote store.

use std::sync::Arc;

use super::{Extents, local_key};
use crate::chunk::{ChunkSink, ChunkSource};
use crate::error::{BlobError, BlobResult};
use crate::fs::FsStore;
use crate::meter::Meter;
use crate::register::{RegisterRead, SwapOutcome};
use crate::store::{BlobStore, ByteRange, CreateOutcome, GetOutcome, ListPage, ObjectMeta};

/// A store over a local [`FsStore`] and a remote one, for the hybrid mode
/// only, where the remote stays the durable copy (ADR 0900). A ranged GET
/// that falls inside an extent [`Extents`] holds is served from the local
/// copy under its [`local_key`], at the shifted offset; its outcome reports
/// the end of the extent as the object's length, the most the copy knows.
/// Everything else goes to the remote: a whole GET, a range that crosses an
/// extent's edge or lies outside every extent, and a local read that fails
/// before its first byte (a truncated copy included). A delete of a key
/// removes its local extents after the remote object, so a read after a
/// delete never finds them. The writer's own new blobs are not written
/// through.
///
/// Only immutable blobs are ever held: extents come from commit manifests,
/// whose blob keys are never reused. [`BlobStore::meter`] is the remote's,
/// so request budgets count only remote requests; the local store's meter
/// counts local reads.
pub struct LocalFirst {
    local: Arc<FsStore>,
    remote: Arc<dyn BlobStore>,
    extents: Arc<Extents>,
}

impl LocalFirst {
    /// Serves the extents `extents` holds from `local` first.
    #[must_use]
    pub fn new(local: Arc<FsStore>, remote: Arc<dyn BlobStore>, extents: Arc<Extents>) -> Self {
        Self {
            local,
            remote,
            extents,
        }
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

    /// The held extents.
    #[must_use]
    pub fn extents(&self) -> &Arc<Extents> {
        &self.extents
    }

    /// Forgets `key`'s extents and deletes their local copies, every one
    /// even after a failure; the first error is returned.
    fn drop_local(&self, key: &str) -> BlobResult<()> {
        let mut first = Ok(());
        for (offset, len) in self.extents.drop_key(key) {
            let deleted = self.local.delete(&local_key(key, offset, len));
            if first.is_ok() {
                first = deleted;
            }
        }
        first
    }

    /// Whether the local copy of an extent holds exactly its bytes. One of
    /// another length is forgotten and deleted, so it is never served.
    fn whole(&self, key: &str, local: &str, offset: u64, len: u64) -> bool {
        match self.local.head(local) {
            Ok(Some(meta)) if meta.len == len => true,
            Ok(Some(_)) => {
                self.extents.release(key, offset, len);
                let _ = self.local.delete(local);
                false
            }
            Ok(None) | Err(_) => false,
        }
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
        let held = match range {
            ByteRange::From { start, len } => self
                .extents
                .covering(key, start, len)
                .map(|extent| (extent, start, len)),
            ByteRange::Full => None,
        };
        let Some(((offset, extent_len), start, len)) = held else {
            return self.remote.get(key, range, buf, sink);
        };
        let mut counted = Counted {
            inner: sink,
            bytes: 0,
        };
        let shifted = ByteRange::From {
            start: start.saturating_sub(offset),
            len,
        };
        let local = local_key(key, offset, extent_len);
        // The length is checked before a byte is served: a copy of the
        // wrong length is dropped and the remote answers.
        if !self.whole(key, &local, offset, extent_len) {
            return self.remote.get(key, range, buf, counted.inner);
        }
        match self.local.get(&local, shifted, buf, &mut counted) {
            Ok(out) if out.object_len == extent_len => {
                return Ok(GetOutcome {
                    object_len: offset.saturating_add(extent_len),
                    bytes: out.bytes,
                });
            }
            // Changed between the check and the read: its answer cannot
            // be taken back.
            Ok(_) => return Err(BlobError::Protocol("local extent changed while read")),
            Err(e) if counted.bytes > 0 => return Err(e),
            Err(_) => {}
        }
        self.remote.get(key, range, buf, counted.inner)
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
        self.drop_local(key)
    }

    fn delete_many(&self, keys: &[&str]) -> BlobResult<()> {
        self.remote.delete_many(keys)?;
        let mut first = Ok(());
        for key in keys {
            let dropped = self.drop_local(key);
            if first.is_ok() {
                first = dropped;
            }
        }
        first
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
