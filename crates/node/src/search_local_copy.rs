//! The search service's side of local copies (docs/specs/local-copy-wiring):
//! each shard open hands its commit's file ranges to the copier.

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_reader::ShardFiles;

use super::SearchService;
use crate::local_copy::LocalCopies;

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
    /// copies.
    pub(super) fn opening(&self, index: &str, shard: u32, files: &ShardFiles) {
        if let Some(copies) = self.copies.get() {
            // ALLOC: one shard name an open.
            let name = format!("{index}/{shard}");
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

#[cfg(test)]
#[path = "search_local_copy_tests.rs"]
mod tests;
