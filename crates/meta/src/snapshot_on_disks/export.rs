//! A take of an index on node disks into a stock repository
//! (docs/specs/ebs-snapshots S2): the commit's files are read from the
//! nodes that hold them, never the bucket, and copied to the target as any
//! export copies them, each file's length and footer checked as it passes.
//! Nothing is put in the bucket.

use oss_blob::BlobResult;
use oss_blob::copy::RangeSource;
use oss_format::{CommitManifest, ShardCapture, ShardRef};

use super::{OnDisksError, PeerRanges, holders_of};
use crate::error::MetaError;
use crate::snapshot_capture::{DescribedIndex, shard_capture};
use crate::snapshot_restore::CopyBuffers;
use crate::snapshot_take::SnapshotTaker;
use crate::stock_export::{ExportError, ExportTarget, ExportedFile, FileSources};

/// The nodes holding a commit, asked once a file.
struct Held<'a> {
    peers: &'a dyn PeerRanges,
    nodes: &'a [String],
}

impl FileSources for Held<'_> {
    fn with_source(
        &self,
        copy: &mut dyn FnMut(&dyn RangeSource) -> BlobResult<()>,
    ) -> BlobResult<bool> {
        self.peers.with_nodes(self.nodes, copy)
    }

    fn holders(&self) -> bool {
        true
    }
}

impl SnapshotTaker {
    /// Reads shard `shard`'s commit of an index on node disks: its capture,
    /// locations as the commit records them, and the nodes it names as
    /// holding its files. Cost: one GET.
    ///
    /// # Errors
    ///
    /// [`OnDisksError::NothingPublished`]; the register's and the record's.
    pub fn capture_shard_held(
        &self,
        index: &DescribedIndex,
        shard: u32,
        buf: &mut [u8],
    ) -> Result<(ShardCapture, Vec<String>), OnDisksError> {
        let at = ShardRef {
            index: &index.name,
            uuid: &index.uuid,
            shard,
        };
        let key = at.manifest_key(&self.base)?;
        let read = self
            .store
            .read_register(&key, buf)
            .map_err(|e| OnDisksError::Meta(MetaError::Blob(e)))?
            .ok_or(OnDisksError::NothingPublished(shard))?;
        let manifest = CommitManifest::parse(buf.get(..read.len).unwrap_or_default())?;
        Ok((shard_capture(shard, &manifest), holders_of(&manifest)))
    }

    /// Copies the files of `capture` into the target repository as
    /// [`SnapshotTaker::export_shard`] does, each read from `nodes` through
    /// `peers`, which are asked once a file, so a read's deadline is a
    /// file's. Cost: no bucket request; one conditional create per file in
    /// the target, and the holders' reads.
    ///
    /// # Errors
    ///
    /// [`ExportError::Unsupported`] when the commit names no node or this
    /// node reaches none; [`ExportError::Holders`] when no node serves a
    /// file (`NotFound`, `NoHolder`) or they stay busy; as
    /// [`SnapshotTaker::export_shard`] otherwise.
    #[allow(clippy::too_many_arguments)]
    pub fn export_shard_from_holders(
        &self,
        peers: &dyn PeerRanges,
        nodes: &[String],
        from: ShardRef<'_>,
        capture: &ShardCapture,
        target: &ExportTarget<'_>,
        index_id: &str,
        buffers: &mut CopyBuffers<'_>,
    ) -> Result<Vec<ExportedFile>, ExportError> {
        if nodes.is_empty() {
            return Err(ExportError::Unsupported(
                "the commit names no node holding its files",
            ));
        }
        let sources = Held { peers, nodes };
        self.export_shard_from(&sources, from, capture, target, index_id, buffers)
    }
}
