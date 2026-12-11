//! [`LocalOnly`]: reads only the extents a node holds on its own disk.

use std::sync::Arc;

use super::{Extents, local_key};
use crate::chunk::{ChunkSink, ChunkSource};
use crate::error::{BlobError, BlobResult};
use crate::fs::FsStore;
use crate::meter::Meter;
use crate::register::{RegisterRead, SwapOutcome};
use crate::store::{BlobStore, ByteRange, CreateOutcome, GetOutcome, ListPage, ObjectMeta};

/// A store that serves ranged GETs from the extents [`Extents`] holds in a
/// local [`FsStore`], and nothing else: for an index kept on node disks,
/// where no object holds the bytes. A range runs across extents that touch,
/// so a read is not cut where two copies of one blob meet. A range whose
/// first byte no extent holds is [`BlobError::NotFound`] with nothing
/// read; one that reaches a byte no extent holds, or an extent whose copy
/// went away, after some were served fails [`BlobError::Stream`], and a
/// copy of another length than its extent fails too. A whole GET is
/// not found (no copy knows a blob's length); every write, delete, listing
/// and register call is [`BlobError::Denied`]. The meter is the local
/// store's: no request is ever made.
pub struct LocalOnly {
    local: Arc<FsStore>,
    extents: Arc<Extents>,
}

impl LocalOnly {
    /// Reads the extents `extents` holds from `local`.
    #[must_use]
    pub fn new(local: Arc<FsStore>, extents: Arc<Extents>) -> Self {
        Self { local, extents }
    }
}

const WHY: BlobError = BlobError::Denied;

impl BlobStore for LocalOnly {
    fn meter(&self) -> &Meter {
        self.local.meter()
    }

    fn get(
        &self,
        key: &str,
        range: ByteRange,
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome> {
        let ByteRange::From { start, len } = range else {
            return Err(BlobError::NotFound);
        };
        let end = start
            .checked_add(len)
            .ok_or(BlobError::InvalidArgument("a range past u64::MAX"))?;
        let mut at = start;
        let object_len = loop {
            // The extent holding the next byte, the one running furthest.
            let Some((offset, extent_len)) = self.extents.covering(key, at, 0) else {
                if at == start {
                    return Err(BlobError::NotFound);
                }
                return Err(BlobError::Stream("a local run ends inside the range"));
            };
            let extent_end = offset.saturating_add(extent_len);
            let want = end.min(extent_end).saturating_sub(at);
            if want == 0 {
                break extent_end;
            }
            let shifted = ByteRange::From {
                start: at.saturating_sub(offset),
                len: want,
            };
            let out = self
                .local
                .get(&local_key(key, offset, extent_len), shifted, buf, sink)
                .map_err(|e| match e {
                    // Gone (or cut) after some bytes were served: never
                    // read as absent, which would invite a retry elsewhere
                    // into a sink that already holds part of the range.
                    BlobError::NotFound | BlobError::InvalidRange if at > start => {
                        BlobError::Stream("a local extent went away inside the range")
                    }
                    other => other,
                })?;
            if out.object_len != extent_len || out.bytes != want {
                return Err(BlobError::Corrupt("a local extent of another length"));
            }
            at = at.saturating_add(want);
            if at >= end {
                break extent_end;
            }
        };
        Ok(GetOutcome {
            object_len,
            bytes: at.saturating_sub(start),
        })
    }

    fn put(&self, _key: &str, _body: &mut dyn ChunkSource, _buf: &mut [u8]) -> BlobResult<()> {
        Err(WHY)
    }

    fn create_if_absent(
        &self,
        _key: &str,
        _body: &mut dyn ChunkSource,
        _buf: &mut [u8],
    ) -> BlobResult<CreateOutcome> {
        Err(WHY)
    }

    fn head(&self, _key: &str) -> BlobResult<Option<ObjectMeta>> {
        Err(WHY)
    }

    fn delete(&self, _key: &str) -> BlobResult<()> {
        Err(WHY)
    }

    // LIST: refused, not issued: local extents are found by key.
    fn list_prefix(
        &self,
        _prefix: &str,
        _start_after: Option<&str>,
        _max_keys: usize,
        _visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        Err(WHY)
    }

    // LIST: refused, not issued.
    fn list_children(
        &self,
        _prefix: &str,
        _start_after: Option<&str>,
        _max_children: usize,
        _visit: &mut dyn FnMut(&str),
    ) -> BlobResult<ListPage> {
        Err(WHY)
    }

    fn read_register(&self, _key: &str, _buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        Err(WHY)
    }

    fn swap_register(&self, _key: &str, _expected: u64, _value: &[u8]) -> BlobResult<SwapOutcome> {
        Err(WHY)
    }

    fn create_register(&self, _key: &str, _value: &[u8]) -> BlobResult<SwapOutcome> {
        Err(WHY)
    }

    fn delete_register(&self, _key: &str, _expected: u64) -> BlobResult<bool> {
        Err(WHY)
    }
}

#[cfg(test)]
#[path = "local_only_tests.rs"]
mod tests;
