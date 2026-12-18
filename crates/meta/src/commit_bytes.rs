//! The bytes of a shard's live commit: the lengths its manifest records,
//! summed. Read for `_cat/indices`'s size columns, one register GET a shard
//! (a bucketed member's from its bucket's manifest), nothing else; the
//! live document count rides on the same read.

use oss_format::{CommitManifest, ShardRef, bucket_manifest_key, parse_bucket_member};

use crate::descriptors::DescriptorStore;
use crate::error::MetaError;

impl DescriptorStore {
    /// The bytes of the live commit of shard `shard` of index `name` (its
    /// `uuid`, in `bucket` when it is a bucket's member), read through `buf`: 0 for a shard that has published nothing,
    /// none when a file's length is not recorded or the member is not in the
    /// bucket the record names, so a sum is never short.
    ///
    /// # Errors
    ///
    /// [`MetaError::Blob`] when the register cannot be read (or does not fit
    /// `buf`), [`MetaError::Format`] for a manifest that does not parse.
    pub fn commit_bytes(
        &self,
        name: &str,
        uuid: &str,
        bucket: Option<&str>,
        shard: u32,
        buf: &mut [u8],
    ) -> Result<Option<u64>, MetaError> {
        Ok(self
            .commit_counts(name, uuid, bucket, shard, buf)?
            .and_then(|c| c.bytes))
    }

    /// The bytes and live documents of the live commit, read as
    /// [`Self::commit_bytes`] reads them: both 0 for a shard that has
    /// published nothing, none for a member not in its bucket; each count is
    /// none on its own when the manifest does not record it.
    ///
    /// # Errors
    ///
    /// As [`Self::commit_bytes`].
    pub fn commit_counts(
        &self,
        name: &str,
        uuid: &str,
        bucket: Option<&str>,
        shard: u32,
        buf: &mut [u8],
    ) -> Result<Option<CommitCounts>, MetaError> {
        let nothing = CommitCounts {
            bytes: Some(0),
            docs: Some(0),
        };
        let Some(bucket) = bucket else {
            let at = ShardRef {
                index: name,
                uuid,
                shard,
            };
            let key = at.manifest_key(&self.base)?;
            // Manifests and bucket manifests stay on the object store's registers,
            // not `state`: they move with the writer's commit register.
            let Some(read) = self.store.read_register(&key, buf)? else {
                return Ok(Some(nothing));
            };
            let manifest = CommitManifest::parse(buf.get(..read.len).unwrap_or_default())?;
            return Ok(Some(counted(&manifest)));
        };
        let key = bucket_manifest_key(&self.base, bucket)?;
        let Some(read) = self.store.read_register(&key, buf)? else {
            return Ok(Some(nothing));
        };
        // ALLOC: the member's commit, at most the register's size, one a read.
        let entry = parse_bucket_member(buf.get(..read.len).unwrap_or_default(), uuid)?;
        let Some(member) = entry.member.filter(|_| entry.bucket == bucket) else {
            return Ok(None);
        };
        let Some(commit) = member.commit else {
            return Ok(Some(nothing));
        };
        Ok(Some(counted(&CommitManifest::parse(&commit)?)))
    }
}

/// What a shard's live commit holds, each none when not recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommitCounts {
    /// The file lengths summed.
    pub bytes: Option<u64>,
    /// The live documents.
    pub docs: Option<u64>,
}

fn counted(manifest: &CommitManifest<'_>) -> CommitCounts {
    CommitCounts {
        bytes: summed(manifest),
        docs: u64::try_from(manifest.docs).ok(),
    }
}

/// The manifest's file lengths summed; none when one is not recorded.
pub(crate) fn summed(manifest: &CommitManifest<'_>) -> Option<u64> {
    manifest
        .files()
        .iter()
        .try_fold(0u64, |total, file| Some(total.saturating_add(file.length?)))
}
