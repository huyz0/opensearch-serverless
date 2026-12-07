//! A change to a moved set: the shard's swap, then the root's.

use oss_blob::SwapOutcome;
use oss_format::{Root, SHARD_CAP, shard_of};

use super::Directory;
use crate::doc_set::Put;
use crate::error::MetaError;

/// Root swaps tried before the outcome is called uncertain.
const ATTEMPTS: u32 = 10;

impl Directory {
    pub(super) fn put_inner(
        &self,
        name: &str,
        source: &[u8],
        require_absent: bool,
        marker_buf: &mut [u8],
        body_buf: &mut [u8],
    ) -> Result<Put, MetaError> {
        for _ in 0..3 {
            if self.is_moved() {
                return self.sharded_put(name, source, require_absent, marker_buf);
            }
            match self
                .flat
                .put_counted(name, source, require_absent, marker_buf)
            {
                Err(MetaError::TooManyDocs) => self.migrate(marker_buf, body_buf)?,
                Err(MetaError::Moved) => self.note_moved(),
                done => return done,
            }
        }
        Err(MetaError::Contended)
    }

    pub(super) fn delete_inner(
        &self,
        name: &str,
        marker_buf: &mut [u8],
    ) -> Result<bool, MetaError> {
        if !self.is_moved() {
            match self.flat.delete(name, marker_buf) {
                Err(MetaError::Moved) => self.note_moved(),
                done => return done,
            }
        }
        let shard = shard_of(name);
        let deleted = self.shard_set(shard)?.delete(name, marker_buf)?;
        // Even a delete that found nothing advances the root, so a retry
        // repairs a writer that died between its two swaps.
        self.update_root(marker_buf, |root| {
            root.record(shard);
            true
        })?;
        Ok(deleted)
    }

    fn sharded_put(
        &self,
        name: &str,
        source: &[u8],
        require_absent: bool,
        marker_buf: &mut [u8],
    ) -> Result<Put, MetaError> {
        let shard = shard_of(name);
        let set = self.shard_set(shard)?;
        self.update_root(marker_buf, |root| root.mark(shard))?;
        let put = set.put_capped(name, source, require_absent, SHARD_CAP, marker_buf)?;
        self.update_root(marker_buf, |root| {
            root.mark(shard);
            root.record(shard);
            true
        })?;
        Ok(put)
    }

    /// Reads the root, lets `change` edit it, and swaps it back, again from a
    /// fresh read when another writer won. `change` answers whether it
    /// changed anything.
    pub(super) fn update_root(
        &self,
        buf: &mut [u8],
        mut change: impl FnMut(&mut Root) -> bool,
    ) -> Result<(), MetaError> {
        for _ in 0..ATTEMPTS {
            let (mut root, generation) = self.read_root(buf)?;
            if !change(&mut root) {
                return Ok(());
            }
            let outcome = self
                .store
                .swap_register(&self.root_key, generation, &root.write())?;
            if matches!(outcome, SwapOutcome::Applied(_)) {
                return Ok(());
            }
        }
        Err(MetaError::Contended)
    }
}
