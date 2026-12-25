//! The answers to `shard/store[n]` and `shard/store/batch[n]`: the files of
//! a shard copy this node holds, which the manager compares across nodes to
//! place a replica where the most files already are.
//!
//! Ported from `index/store/StoreFileMetadata.java`, `Store.MetadataSnapshot`,
//! `index/seqno/RetentionLease.java`,
//! `TransportNodesListShardStoreMetadataHelper.StoreFilesMetadata`,
//! `TransportNodesListShardStoreMetadata.NodeStoreFilesMetadata` and
//! `TransportNodesListShardStoreMetadataBatch`'s `NodeStoreFilesMetadata`
//! and `NodeStoreFilesMetadataBatch`, at 3.10.0.

use oss_transport::node::DiscoveryNode;
use oss_transport::stream::{Input, Output};

use crate::Error;
use crate::common::preallocated;
use crate::exception::WireException;
use crate::gateway::{read_flagged, write_flagged};
use crate::shard::ShardId;

const WHAT: &str = "a shard store listing";

/// One file of a commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreFileMetadata {
    /// The file name.
    pub name: String,
    /// Its length in bytes.
    pub length: i64,
    /// Its checksum, as Lucene's footer writes it in base 36.
    pub checksum: String,
    /// The Lucene version that wrote it (`10.3.1`).
    pub written_by: String,
    /// The file's hash bytes; empty for most files.
    pub hash: Vec<u8>,
}

impl StoreFileMetadata {
    /// `StoreFileMetadata(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let name = input.string(WHAT)?;
        let length = input.vlong(WHAT)?;
        let checksum = input.string(WHAT)?;
        let written_by = input.string(WHAT)?;
        let hash_length = input.count(1, WHAT)?;
        // ALLOC: `hash_length` bytes, already present in the input.
        let hash = input.take(hash_length, WHAT)?.to_vec();
        Ok(Self {
            name,
            length,
            checksum,
            written_by,
            hash,
        })
    }

    /// `StoreFileMetadata.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit; a negative length.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.string(&self.name)?;
        out.vlong(self.length)?;
        out.string(&self.checksum)?;
        out.string(&self.written_by)?;
        out.count(self.hash.len())?;
        out.bytes(&self.hash)?;
        Ok(())
    }
}

/// `Store.MetadataSnapshot`: a commit's files, its user data and its
/// document count. Empty for a node holding no copy.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MetadataSnapshot {
    /// The files, in the order the sender's map iterated them.
    pub files: Vec<StoreFileMetadata>,
    /// The commit's user data (history uuid, max seq no, translog uuid...).
    pub commit_user_data: Vec<(String, String)>,
    /// The commit's document count.
    pub num_docs: i64,
}

impl MetadataSnapshot {
    /// `MetadataSnapshot(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        // A file is three strings, a vlong and a length: 5 bytes at least.
        let count = input.count(5, WHAT)?;
        let mut files = preallocated(count);
        for _ in 0..count {
            // ALLOC: one file per 5 bytes left at most, checked by `count`.
            files.push(StoreFileMetadata::read(input)?);
        }
        let count = input.count(2, WHAT)?;
        let mut commit_user_data = preallocated(count);
        for _ in 0..count {
            let key = input.string(WHAT)?;
            let value = input.string(WHAT)?;
            // ALLOC: one pair per 2 bytes left at most, checked by `count`.
            commit_user_data.push((key, value));
        }
        let num_docs = input.long(WHAT)?;
        Ok(Self {
            files,
            commit_user_data,
            num_docs,
        })
    }

    /// `MetadataSnapshot.writeTo`.
    ///
    /// # Errors
    ///
    /// As [`StoreFileMetadata::write`].
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.count(self.files.len())?;
        for file in &self.files {
            file.write(out)?;
        }
        out.count(self.commit_user_data.len())?;
        for (key, value) in &self.commit_user_data {
            out.string(key)?;
            out.string(value)?;
        }
        out.long(self.num_docs)?;
        Ok(())
    }
}

/// A peer-recovery retention lease of the copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetentionLease {
    /// The lease id (`peer_recovery/<node id>`).
    pub id: String,
    /// The sequence number it retains from.
    pub retaining_sequence_number: i64,
    /// When it was renewed, epoch milliseconds.
    pub timestamp: i64,
    /// Who holds it.
    pub source: String,
}

impl RetentionLease {
    /// `RetentionLease(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        Ok(Self {
            id: input.string(WHAT)?,
            retaining_sequence_number: input.zlong(WHAT)?,
            timestamp: input.vlong(WHAT)?,
            source: input.string(WHAT)?,
        })
    }

    /// `RetentionLease.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit; a negative timestamp.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.string(&self.id)?;
        out.zlong(self.retaining_sequence_number)?;
        out.vlong(self.timestamp)?;
        out.string(&self.source)?;
        Ok(())
    }
}

/// `StoreFilesMetadata`: the shard, its commit's files and its leases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreFilesMetadata {
    /// The shard.
    pub shard: ShardId,
    /// The commit, empty when this node holds no copy.
    pub snapshot: MetadataSnapshot,
    /// The copy's peer-recovery retention leases.
    pub leases: Vec<RetentionLease>,
}

impl StoreFilesMetadata {
    /// `StoreFilesMetadata(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let shard = ShardId::read(input)?;
        let snapshot = MetadataSnapshot::read(input)?;
        // A lease is two strings and two varints: 4 bytes at least.
        let count = input.count(4, WHAT)?;
        let mut leases = preallocated(count);
        for _ in 0..count {
            // ALLOC: one lease per 4 bytes left at most, checked by `count`.
            leases.push(RetentionLease::read(input)?);
        }
        Ok(Self {
            shard,
            snapshot,
            leases,
        })
    }

    /// `StoreFilesMetadata.writeTo`.
    ///
    /// # Errors
    ///
    /// As the parts' writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.shard.write(out)?;
        self.snapshot.write(out)?;
        out.count(self.leases.len())?;
        for lease in &self.leases {
            lease.write(out)?;
        }
        Ok(())
    }
}

/// `shard/store[n]`'s response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeStoreFilesMetadata {
    /// The answering node.
    pub node: DiscoveryNode,
    /// Its answer.
    pub store: StoreFilesMetadata,
}

impl NodeStoreFilesMetadata {
    /// `NodeStoreFilesMetadata(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let node = DiscoveryNode::read(input)?;
        let store = StoreFilesMetadata::read(input)?;
        input.finish(WHAT)?;
        Ok(Self { node, store })
    }

    /// `NodeStoreFilesMetadata.writeTo`.
    ///
    /// # Errors
    ///
    /// As [`StoreFilesMetadata::write`].
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.node.write(out, true)?;
        self.store.write(out)
    }
}

/// One shard's answer in `shard/store/batch[n]`: the files and the
/// exception met listing them, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreFilesEntry {
    /// The files.
    pub store: StoreFilesMetadata,
    /// Why they could not be listed, when they could not.
    pub exception: Option<WireException>,
}

impl StoreFilesEntry {
    /// The batch `NodeStoreFilesMetadata(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; an exception whose fields are not ported.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let store = StoreFilesMetadata::read(input)?;
        let exception = read_flagged(input, WHAT, WireException::read)?;
        Ok(Self { store, exception })
    }

    /// Its `writeTo`.
    ///
    /// # Errors
    ///
    /// As the parts' writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.store.write(out)?;
        write_flagged(self.exception.as_ref(), out, WireException::write)
    }
}

/// `shard/store/batch[n]`'s response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeStoreFilesMetadataBatch {
    /// The answering node.
    pub node: DiscoveryNode,
    /// Each shard asked about and the answer, `None` for a null one, in the
    /// order the sender's map iterated them.
    pub shards: Vec<(ShardId, Option<StoreFilesEntry>)>,
}

impl NodeStoreFilesMetadataBatch {
    /// `NodeStoreFilesMetadataBatch(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let node = DiscoveryNode::read(input)?;
        let count = input.count(4, WHAT)?;
        let mut shards = preallocated(count);
        for _ in 0..count {
            let shard = ShardId::read(input)?;
            let answer = read_flagged(input, WHAT, StoreFilesEntry::read)?;
            // ALLOC: one entry per 4 bytes left at most, checked by `count`.
            shards.push((shard, answer));
        }
        input.finish(WHAT)?;
        Ok(Self { node, shards })
    }

    /// `NodeStoreFilesMetadataBatch.writeTo`.
    ///
    /// # Errors
    ///
    /// As [`StoreFilesEntry::write`].
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.node.write(out, true)?;
        out.count(self.shards.len())?;
        for (shard, answer) in &self.shards {
            shard.write(out)?;
            write_flagged(answer.as_ref(), out, StoreFilesEntry::write)?;
        }
        Ok(())
    }
}
