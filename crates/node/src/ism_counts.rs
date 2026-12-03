//! The whole-index document count the owner of a managed index verifies a
//! threshold request with: one commit-register read a shard, each manifest's
//! `docs` key (ADR 0111).

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_format::{CommitManifest, ShardRef};
use oss_meta::DescriptorStore;

use crate::ism_threshold::{Counts, Verified};

/// Reads an index's count from its shards' commit registers.
pub struct RegisterCounts {
    store: Arc<dyn BlobStore>,
    descriptors: DescriptorStore,
    base: String,
    buffer_bytes: usize,
}

impl RegisterCounts {
    /// Counts over `store` under `base`, shards' number from `descriptors`;
    /// `buffer_bytes` holds one register value or descriptor.
    #[must_use]
    pub fn new(
        store: Arc<dyn BlobStore>,
        descriptors: DescriptorStore,
        base: &str,
        buffer_bytes: usize,
    ) -> Self {
        Self {
            store,
            descriptors,
            // ALLOC: one prefix, once.
            base: base.to_owned(),
            buffer_bytes,
        }
    }
}

impl Counts for RegisterCounts {
    fn verify(&self, index: &str, uuid: &str) -> Result<Option<Verified>, String> {
        // ALLOC: one buffer a verification, buffer_bytes.
        let mut buf = vec![0u8; self.buffer_bytes];
        let shards = match self
            .descriptors
            .get(index, &mut buf)
            .map_err(|e| e.to_string())?
        {
            // A deleted and recreated name is another index; a bucketed
            // index's manifests are in its bucket's, which this does not read.
            Some(record) if record.uuid == uuid && record.bucket.is_none() => {
                record.number_of_shards
            }
            _ => return Ok(None),
        };
        let mut total = 0u64;
        // ALLOC: one count a shard of the index being verified.
        let mut per_shard = Vec::with_capacity(usize::try_from(shards).unwrap_or(0));
        for shard in 0..shards {
            let at = ShardRef { index, uuid, shard };
            let key = at.manifest_key(&self.base).map_err(|e| e.to_string())?;
            let Some(read) = self
                .store
                .read_register(&key, &mut buf)
                .map_err(|e| e.to_string())?
            else {
                return Ok(None);
            };
            let value = buf.get(..read.len).unwrap_or_default();
            let manifest = CommitManifest::parse(value).map_err(|e| e.to_string())?;
            let Ok(docs) = u64::try_from(manifest.docs) else {
                // A commit that does not say: unknown, never zero.
                return Ok(None);
            };
            total = total.saturating_add(docs);
            per_shard.push(docs);
        }
        Ok(Some(Verified {
            total,
            shards,
            per_shard,
        }))
    }
}

impl crate::ism_watch::Shapes for RegisterCounts {
    fn shape(&self, index: &str) -> Result<Option<(String, u32)>, String> {
        // ALLOC: one buffer a read of a descriptor, buffer_bytes.
        let mut buf = vec![0u8; self.buffer_bytes];
        Ok(self
            .descriptors
            .get(index, &mut buf)
            .map_err(|e| e.to_string())?
            // A bucketed index's manifests are in its bucket's: not watched.
            .filter(|record| record.bucket.is_none())
            .map(|record| (record.uuid.into_owned(), record.number_of_shards)))
    }
}

#[cfg(test)]
mod tests;
