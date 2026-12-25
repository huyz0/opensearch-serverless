//! `ReplicationCheckpoint`: the segment state a started shard copy reports,
//! which the manager uses to pick the freshest copy as primary under
//! segment replication.
//!
//! Ported from `server/src/main/java/org/opensearch/indices/replication/checkpoint/ReplicationCheckpoint.java`
//! at 3.10.0, the fields every version past 3.0 writes.

use oss_transport::stream::{Input, Output};

use crate::Error;
use crate::common::preallocated;
use crate::gateway::store::StoreFileMetadata;
use crate::shard::ShardId;

/// A shard copy's replication checkpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplicationCheckpoint {
    /// The shard.
    pub shard: ShardId,
    /// The primary term of the commit.
    pub primary_term: i64,
    /// The segments generation.
    pub segments_gen: i64,
    /// The segment infos version.
    pub segment_infos_version: i64,
    /// The total length of the commit's files.
    pub length: i64,
    /// The codec name.
    pub codec: String,
    /// The files, by name, in the order the sender's map iterated them.
    pub metadata: Vec<(String, StoreFileMetadata)>,
    /// When the checkpoint was made, epoch milliseconds.
    pub created_timestamp: i64,
}

impl ReplicationCheckpoint {
    const WHAT: &'static str = "a replication checkpoint";

    /// `ReplicationCheckpoint(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let shard = ShardId::read(input)?;
        let primary_term = input.long(Self::WHAT)?;
        let segments_gen = input.long(Self::WHAT)?;
        let segment_infos_version = input.long(Self::WHAT)?;
        let length = input.long(Self::WHAT)?;
        let codec = input.string(Self::WHAT)?;
        // A key (1 byte) and a file (5 bytes) are at least six bytes.
        let count = input.count(6, Self::WHAT)?;
        let mut metadata = preallocated(count);
        for _ in 0..count {
            let name = input.string(Self::WHAT)?;
            let file = StoreFileMetadata::read(input)?;
            // ALLOC: one file per 6 bytes left at most, checked by `count`.
            metadata.push((name, file));
        }
        let created_timestamp = input.long(Self::WHAT)?;
        Ok(Self {
            shard,
            primary_term,
            segments_gen,
            segment_infos_version,
            length,
            codec,
            metadata,
            created_timestamp,
        })
    }

    /// `ReplicationCheckpoint.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.shard.write(out)?;
        out.long(self.primary_term)?;
        out.long(self.segments_gen)?;
        out.long(self.segment_infos_version)?;
        out.long(self.length)?;
        out.string(&self.codec)?;
        out.count(self.metadata.len())?;
        for (name, file) in &self.metadata {
            out.string(name)?;
            file.write(out)?;
        }
        out.long(self.created_timestamp)?;
        Ok(())
    }
}
