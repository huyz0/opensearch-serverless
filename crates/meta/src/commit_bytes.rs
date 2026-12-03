//! The bytes of a shard's live commit: the lengths its manifest records,
//! summed. Read for `_cat/indices`'s size columns, one register GET a shard
//! (a bucketed member's from its bucket's manifest), nothing else.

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
        let Some(bucket) = bucket else {
            let at = ShardRef {
                index: name,
                uuid,
                shard,
            };
            let key = at.manifest_key(&self.base)?;
            let Some(read) = self.store.read_register(&key, buf)? else {
                return Ok(Some(0));
            };
            let manifest = CommitManifest::parse(buf.get(..read.len).unwrap_or_default())?;
            return Ok(summed(&manifest));
        };
        let key = bucket_manifest_key(&self.base, bucket)?;
        let Some(read) = self.store.read_register(&key, buf)? else {
            return Ok(Some(0));
        };
        // ALLOC: the member's commit, at most the register's size, one a read.
        let entry = parse_bucket_member(buf.get(..read.len).unwrap_or_default(), uuid)?;
        let Some(member) = entry.member.filter(|_| entry.bucket == bucket) else {
            return Ok(None);
        };
        let Some(commit) = member.commit else {
            return Ok(Some(0));
        };
        Ok(summed(&CommitManifest::parse(&commit)?))
    }
}

/// The manifest's file lengths summed; none when one is not recorded.
pub(crate) fn summed(manifest: &CommitManifest<'_>) -> Option<u64> {
    manifest
        .files()
        .iter()
        .try_fold(0u64, |total, file| Some(total.saturating_add(file.length?)))
}
