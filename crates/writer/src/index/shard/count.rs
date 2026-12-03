//! The live document count of a shard's last commit (ADR 0111).

use super::Shard;

impl Shard<'_> {
    /// The live documents of the commit the last [`Shard::refresh`] made: the
    /// sum over the segments of the reader it opened, nested child documents
    /// included. None when the shard has no commit.
    #[must_use]
    pub fn live_docs(&self) -> Option<u64> {
        let reader = self.reader.as_ref()?;
        Some(
            reader
                .segment_readers()
                .iter()
                .map(|segment| u64::try_from(segment.num_docs()).unwrap_or(0))
                .fold(0u64, u64::saturating_add),
        )
    }
}
