//! One write of a document, as an engine applies it: the document's id, its
//! source, whether it is a deletion, and the sequence identity the engine
//! gave it. A write log's record is one; so is a document a search indexes
//! in memory.

/// One write of a document.
pub trait DocWrite {
    /// The document's id.
    fn id(&self) -> &str;

    /// The document's source; empty for a deletion.
    fn source(&self) -> &str;

    /// Whether the write deletes the document.
    fn is_deletion(&self) -> bool;

    /// The write's sequence number.
    fn seq_no(&self) -> i64;

    /// The primary term the write was made in.
    fn primary_term(&self) -> i64;

    /// The document's version after the write.
    fn version(&self) -> i64;
}
