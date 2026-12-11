//! The search service's side of local copies (docs/specs/local-copy-wiring):
//! each shard open hands its commit's file ranges to the copier.

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_reader::{IndexMeta, ShardFiles};

use super::SearchService;
use crate::local_copy::{LocalCopies, OpenedOnDisks};

impl<S: BlobStore + 'static> SearchService<S> {
    /// Copies each open's files to local disk through `copies`; once only.
    /// Returns whether this call set them.
    pub fn set_local_copies(&self, copies: Arc<LocalCopies>) -> bool {
        self.copies.set(copies).is_ok()
    }

    /// The local copies, when this node keeps them.
    #[must_use]
    pub fn local_copies(&self) -> Option<&Arc<LocalCopies>> {
        self.copies.get()
    }

    /// Notes the open of shard `shard` of `index` at `files`, once it is
    /// charged: queues their extents for a local copy when this node keeps
    /// copies, and notes whether the shard is on node disks and which
    /// writer published the commit (`meta`, `files`' manifest), so its
    /// reads go to holders.
    pub(super) fn opening(&self, index: &str, shard: u32, files: &ShardFiles, meta: &IndexMeta) {
        if let Some(copies) = self.copies.get() {
            // ALLOC: one shard name an open.
            let name = format!("{index}/{shard}");
            copies.opened_on_disks(&name, on_disks(files, meta));
            copies.opened(
                &name,
                &mut files.names().filter_map(|name| {
                    files
                        .get(name)
                        .map(|f| (f.key.as_str(), f.offset, f.length))
                }),
            );
        }
    }
}

/// What an open of `files` of an index described by `meta` tells of a
/// shard on node disks; `None` for one in the object store.
fn on_disks(files: &ShardFiles, meta: &IndexMeta) -> Option<OpenedOnDisks> {
    meta.on_disks.then(|| OpenedOnDisks {
        // ALLOC: one uuid, one writer id and at most MAX_HOLDERS holder ids a
        // shard open on node disks.
        uuid: meta.uuid.as_str().into(),
        writer: files.stage().writer().map(Into::into),
        holders: files.holders().iter().map(|h| h.as_str().into()).collect(),
    })
}

#[cfg(test)]
#[path = "search_local_copy_tests.rs"]
mod tests;
