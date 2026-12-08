//! Moving a flat set to shards: copy, create the root, then one swap of the
//! flat marker.

use oss_blob::SwapOutcome;
use oss_format::{Root, SHARD_CAP, shard_of};

use super::Directory;
use crate::error::MetaError;

/// Copies tried before a set that keeps changing is given up on.
const ATTEMPTS: u32 = 3;

/// Room for one shard's marker while copying.
const SHARD_BUF: usize = 64 * 1024;

impl Directory {
    /// Copies the flat set's documents into their shards (a copy of a copy is
    /// a replace, so a crash or a second mover is harmless), creates the root
    /// naming them, and swaps the flat marker once, only if no write reached
    /// the flat set meanwhile. Nothing is deleted: the flat blobs stay.
    pub(super) fn migrate(
        &self,
        marker_buf: &mut [u8],
        body_buf: &mut [u8],
    ) -> Result<(), MetaError> {
        for _ in 0..ATTEMPTS {
            let version = match self.flat.version(marker_buf) {
                Err(MetaError::Moved) => {
                    self.note_moved();
                    return Ok(());
                }
                other => other?,
            };
            let mut used = Vec::new(); // ALLOC: one shard each, at most the flat set's names.
            let mut failure = None;
            // ALLOC: one shard marker's buffer, once a move.
            let mut shard_buf = vec![0u8; SHARD_BUF];
            self.flat
                .for_each(marker_buf, body_buf, &mut |name, bytes| {
                    if failure.is_some() {
                        return;
                    }
                    let shard = shard_of(name);
                    match self.shard_set(shard).and_then(|set| {
                        set.put_capped(name, bytes, false, SHARD_CAP, &mut shard_buf)
                    }) {
                        Ok(_) => used.push(shard),
                        Err(e) => failure = Some(e),
                    }
                })?;
            if let Some(e) = failure {
                return Err(e);
            }
            let mut root = Root::new();
            for shard in &used {
                root.mark(*shard);
            }
            match self.store.create_register(&self.root_key, &root.write())? {
                SwapOutcome::Applied(_) => {}
                // Another mover made it first: add what this copy used.
                _ => self.update_root(marker_buf, |root| {
                    let mut changed = false;
                    for shard in &used {
                        changed |= root.mark(*shard);
                    }
                    changed
                })?,
            }
            if self.flat.mark_moved(version, marker_buf)? {
                self.note_moved();
                return Ok(());
            }
        }
        Err(MetaError::Contended)
    }
}
