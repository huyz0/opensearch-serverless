//! Reclaim generation-specific discovery markers after their state is released.

use oss_format::{
    SnapshotState, looks_like_an_id, snapshot_marker_prefixes, snapshot_state_key_of_hash,
};

use super::{MAX_SNAPSHOT_MARKERS, RepositoryWriteError, RepositoryWriter};

/// The number of immutable marker keys and their bytes accepted for deletion.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RepositoryCleanup {
    /// Total bytes of the selected obsolete markers at inventory time.
    pub deleted_bytes: u64,
    /// Number of obsolete markers accepted by the object's delete operation.
    pub deleted_blobs: usize,
}

impl RepositoryWriter {
    /// Cleans a registered native repository's obsolete generation markers.
    /// A state that still names a marker protects it, even during capture.
    /// Generation names are never reused. A concurrently deleted marker is
    /// already clean, as in the store's idempotent batch delete.
    ///
    /// # Errors
    ///
    /// The listing is larger than the marker bound, or a store call fails.
    pub fn clean_markers(
        &self,
        repo: &str,
        buf: &mut [u8],
    ) -> Result<RepositoryCleanup, RepositoryWriteError> {
        let [_, prefix] = snapshot_marker_prefixes(&self.base, repo)?;
        let container = [self.base.as_str(), "snapshots/"].concat();
        // ALLOC: one immutable key and length per listed marker, up to MAX_SNAPSHOT_MARKERS.
        let mut listed = Vec::new();
        // LIST: explicit cleanup of one repository. One bounded inventory before any deletion.
        let page =
            self.store
                .list_prefix(&prefix, None, MAX_SNAPSHOT_MARKERS, &mut |key, bytes| {
                    // ALLOC: one object key, bounded by the store, per listed marker.
                    listed.push((key.to_owned(), bytes));
                })?;
        if page.truncated {
            return Err(RepositoryWriteError::TooManyMarkers);
        }
        // ALLOC: one borrowed key per obsolete marker, up to MAX_SNAPSHOT_MARKERS.
        let mut obsolete = Vec::new();
        let mut deleted_bytes = 0u64;
        for (key, bytes) in &listed {
            let Some(marker) = key.strip_prefix(container.as_str()) else {
                continue;
            };
            let Some((hash, id)) = key
                .strip_prefix(&prefix)
                .and_then(|name| name.split_once('#'))
            else {
                continue;
            };
            if !looks_like_an_id(id) {
                continue;
            }
            let Ok(state_key) = snapshot_state_key_of_hash(&self.base, hash) else {
                continue;
            };
            let Some(read) = self.store.read_register(&state_key, buf)? else {
                // A missing register gives no proof of a released generation.
                continue;
            };
            let Ok(state) = SnapshotState::parse(buf.get(..read.len).unwrap_or_default()) else {
                continue;
            };
            if matches!(state, SnapshotState::Held { marker: held, .. } if held == marker) {
                continue;
            }
            obsolete.push(key.as_str());
            deleted_bytes = deleted_bytes.saturating_add(*bytes);
        }
        if !obsolete.is_empty() {
            self.store.delete_many(&obsolete)?;
        }
        Ok(RepositoryCleanup {
            deleted_bytes,
            deleted_blobs: obsolete.len(),
        })
    }
}
