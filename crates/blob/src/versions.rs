//! Optional version-addressed storage for conditional journal heads.
use crate::{BlobError, BlobResult, ByteRange, ChunkSink, ChunkSource, GetOutcome};

/// A write condition and the immutable address returned by the same request.
#[derive(Clone, Debug)]
pub struct Version {
    /// Quoted ETag for the next conditional write.
    pub tag: String,
    /// Opaque version ID for historical reads and deletes.
    pub id: String,
}
pub(crate) fn valid(id: &str) -> bool {
    !id.is_empty()
        && id != "null"
        && id.len() <= 1024
        && id
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'<' | b'>' | b'&'))
}
pub(crate) const UNSUPPORTED: BlobError = BlobError::Protocol(
    "versioned journal requires enabled bucket versioning and exact version IDs",
);
/// Operations used only by versioned journal storage.
pub trait Versions: Send + Sync {
    /// Confirm versioning before opening a writer.
    /// # Errors
    /// Disabled, suspended or inaccessible versioning.
    fn enabled(&self) -> BlobResult<()>;
    /// Read the current or a specified immutable version and return its identity.
    /// # Errors
    /// Missing version, malformed response, IO or sink failure.
    fn read(
        &self,
        key: &str,
        id: Option<&str>,
        range: ByteRange,
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<(GetOutcome, Version)>;
    /// Append if the ETag matches, or create if absent. None indicates refusal.
    /// # Errors
    /// Upload or protocol failure. A lost acknowledgement can be ambiguous.
    fn append(
        &self,
        key: &str,
        expected: Option<&str>,
        body: &mut dyn ChunkSource,
        buf: &mut [u8],
    ) -> BlobResult<Option<Version>>;
    /// Read at most 128 exact version identifiers in descending order.
    /// # Errors
    /// Invalid marker, unexpected key, delete marker or IO failure.
    fn history(&self, key: &str, after: Option<&str>) -> BlobResult<Vec<String>>;
    /// Return the age of the exact leaf using the server clock.
    /// # Errors
    /// Invalid ID, malformed response or IO failure.
    fn age(&self, key: &str, id: &str) -> BlobResult<Option<u64>>;
    /// Delete only the specified historical version.
    /// # Errors
    /// Invalid ID or IO failure.
    fn remove(&self, key: &str, id: &str) -> BlobResult<()>;
}
