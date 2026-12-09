//! Where a successor reads a predecessor's entries from
//! (docs/specs/ebs-quorum-takeover D7): the S3 log, ranged reads as
//! before, or the quorum log's replicas, whole entries.

use oss_format::{NodeLogEntry, NodeLogHeader, OrdinalRange, Slice};

use super::TakeoverError;
use crate::log::NodeLogStore;

/// Reads of a predecessor's entries: a header, a body, a slice.
pub(crate) trait Entries {
    /// The entry at `ordinal` of `epoch`, or `None` when it is not there
    /// to read (a blob that never landed, or a published entry trimmed
    /// away).
    fn read_entry(
        &self,
        epoch: u64,
        ordinal: u64,
    ) -> Result<Option<NodeLogEntry<'static>>, TakeoverError>;

    /// The whole body of a blob of records.
    fn read_body(&self, epoch: u64, header: &NodeLogHeader<'_>) -> Result<Vec<u8>, TakeoverError>;

    /// One slice of a blob of records.
    fn read_slice(
        &self,
        epoch: u64,
        header: &NodeLogHeader<'_>,
        slice: &Slice,
    ) -> Result<Vec<u8>, TakeoverError>;

    /// Notes that `run` of `epoch` is read next, for a source that sizes
    /// its reads to it.
    fn reading_run(&self, _epoch: u64, _run: OrdinalRange) {}
}

impl Entries for NodeLogStore {
    fn read_entry(
        &self,
        epoch: u64,
        ordinal: u64,
    ) -> Result<Option<NodeLogEntry<'static>>, TakeoverError> {
        Ok(NodeLogStore::read_entry(self, epoch, ordinal)?)
    }

    fn read_body(&self, epoch: u64, header: &NodeLogHeader<'_>) -> Result<Vec<u8>, TakeoverError> {
        Ok(NodeLogStore::read_body(self, epoch, header)?)
    }

    fn read_slice(
        &self,
        epoch: u64,
        header: &NodeLogHeader<'_>,
        slice: &Slice,
    ) -> Result<Vec<u8>, TakeoverError> {
        Ok(NodeLogStore::read_slice(self, epoch, header, slice)?)
    }
}
