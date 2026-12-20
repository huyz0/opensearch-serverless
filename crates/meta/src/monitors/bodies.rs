//! A monitor's body as an immutable content blob: read into a caller's
//! buffer, written under a new key, and deleted once no index names it.

use oss_blob::{BlobError, ByteRange, SliceSource};
use oss_format::{MonitorEntry, monitor_content_key};

use super::Monitors;
use crate::error::MetaError;

impl Monitors {
    /// Reads the body `entry` names into the front of `body_buf`: one
    /// request. `None` when the body is gone, which means the monitor was
    /// replaced since the index was read.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`]; [`MetaError::Blob`] (a body that does not fit).
    pub fn body_of(
        &self,
        entry: &MonitorEntry,
        body_buf: &mut [u8],
    ) -> Result<Option<usize>, MetaError> {
        self.read_body(&entry.content, body_buf)
    }

    pub(super) fn read_body(
        &self,
        content: &str,
        body_buf: &mut [u8],
    ) -> Result<Option<usize>, MetaError> {
        let key = monitor_content_key(&self.base, &self.tenant, content)?;
        let mut scratch = [0u8; 4096];
        let mut filled = 0usize;
        let mut sink = |chunk: &[u8]| -> Result<(), BlobError> {
            let end = filled.saturating_add(chunk.len());
            let to = body_buf
                .get_mut(filled..end)
                .ok_or(BlobError::InvalidArgument(
                    "a monitor does not fit the buffer",
                ))?;
            to.copy_from_slice(chunk);
            filled = end;
            Ok(())
        };
        match self
            .store
            .get(&key, ByteRange::Full, &mut scratch, &mut sink)
        {
            Ok(_) => Ok(Some(filled)),
            Err(BlobError::NotFound) => Ok(None),
            Err(other) => Err(other.into()),
        }
    }

    pub(super) fn write_body(&self, content: &str, body: &[u8]) -> Result<(), MetaError> {
        let key = monitor_content_key(&self.base, &self.tenant, content)?;
        let mut scratch = [0u8; 4096];
        self.store
            .put(&key, &mut SliceSource::new(body), &mut scratch)?;
        Ok(())
    }

    /// Deletes bytes no index names. A failure costs storage and nothing
    /// else: an unnamed blob is never read.
    pub(super) fn drop_body(&self, content: &str) {
        if let Ok(key) = monitor_content_key(&self.base, &self.tenant, content) {
            let _ = self.store.delete(&key);
        }
    }
}
