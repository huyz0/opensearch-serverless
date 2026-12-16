//! Listing a moved set: shards in order, each whole.

use oss_format::SHARD_COUNT;

use super::Directory;
use crate::error::MetaError;

/// Where the next page starts: the shard to read first.
pub type Page = u32;

impl Directory {
    /// Visits the documents of whole shards, from shard `from`, until at
    /// least `size` have been visited; returns the shard the next page starts
    /// at, or `None` at the end. One request for the root, then for each
    /// non-empty shard its marker and a GET a document. A page may exceed
    /// `size` by up to one shard ([`oss_format::SHARD_CAP`] names).
    ///
    /// # Errors
    ///
    /// As [`Directory::refresh`] and [`crate::DocSet::for_each`];
    /// [`MetaError::InvalidArgument`] for a `from` past the last shard.
    pub fn page(
        &self,
        from: Page,
        size: usize,
        marker_buf: &mut [u8],
        body_buf: &mut [u8],
        visit: &mut dyn FnMut(&str, &[u8]),
    ) -> Result<Option<Page>, MetaError> {
        if from as usize >= SHARD_COUNT {
            return Err(MetaError::InvalidArgument(
                "the page cursor is out of range",
            ));
        }
        let (root, _) = self.read_root(marker_buf)?;
        let mut seen = 0usize;
        let mut shard = from;
        while (shard as usize) < SHARD_COUNT {
            if root.is_nonempty(shard) {
                self.shard_set(shard)?
                    .for_each(marker_buf, body_buf, &mut |name, bytes| {
                        seen = seen.saturating_add(1);
                        visit(name, bytes);
                    })?;
                if seen >= size {
                    break;
                }
            }
            shard = shard.saturating_add(1);
        }
        let next = shard.saturating_add(1);
        Ok((((next) as usize) < SHARD_COUNT
            && (next..SHARD_COUNT as u32).any(|s| root.is_nonempty(s)))
        .then_some(next))
    }
}
