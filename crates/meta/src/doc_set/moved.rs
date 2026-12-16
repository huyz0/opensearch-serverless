//! A flat set that has moved to shards: its marker holds one entry, `_moved`,
//! and every other operation on it answers [`MetaError::Moved`].

use oss_format::{DocSetMarker, MOVED_CONTENT, MOVED_ENTRY};

use super::DocSet;
use crate::error::MetaError;

impl DocSet {
    /// Whether the set has moved: one request.
    ///
    /// # Errors
    ///
    /// [`MetaError::Blob`]; [`MetaError::Format`].
    pub fn is_moved(&self, marker_buf: &mut [u8]) -> Result<bool, MetaError> {
        match self.read(marker_buf) {
            Ok(_) => Ok(false),
            Err(MetaError::Moved) => Ok(true),
            Err(e) => Err(e),
        }
    }

    /// Replaces the marker with the moved one, but only if the set is still
    /// at `version` (nothing was written since its documents were copied).
    /// Returns whether the set is now moved; `false` when it changed first.
    ///
    /// # Errors
    ///
    /// [`MetaError::Blob`]; [`MetaError::Format`].
    pub fn mark_moved(&self, version: i64, marker_buf: &mut [u8]) -> Result<bool, MetaError> {
        let super::Read { marker, generation } = match self.read(marker_buf) {
            Err(MetaError::Moved) => return Ok(true),
            read => read?,
        };
        if marker.version != version {
            return Ok(false);
        }
        let mut moved = DocSetMarker::new(version.saturating_add(1));
        moved.insert(MOVED_ENTRY, MOVED_CONTENT);
        self.swap(&moved, generation)
    }
}
