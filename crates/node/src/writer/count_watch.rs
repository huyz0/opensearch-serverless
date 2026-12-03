//! The owner's count watch as the writer role carries it: told of each commit
//! a shard publishes and of each shard opened, so a managed index waiting on
//! a document count hears of it without a poll.

use std::sync::Arc;

use crate::ism_watch::CountWatch;

use super::WriterRole;

impl WriterRole {
    /// Sets the count watch; false when one was set.
    pub fn set_count_watch(&self, watch: Arc<CountWatch>) -> bool {
        self.count_watch.set(watch).is_ok()
    }

    /// A commit of the shard was staged with `manifest`.
    pub(super) fn count_committed(&self, uuid: &str, shard: u32, manifest: &[u8]) {
        if let (Some(watch), Ok(shard)) = (self.count_watch.get(), i32::try_from(shard)) {
            watch.committed(uuid, shard, manifest);
        }
    }

    /// The shard was opened here: asks the owner whether its index waits on
    /// a count, with the shard's live documents.
    pub(super) fn count_opened(&self, index: &str, uuid: &str, shard: u32) {
        let Some(watch) = self.count_watch.get() else {
            return;
        };
        let Some(slot) = self.slot(uuid, shard) else {
            return;
        };
        let docs = super::lock(&slot).live_docs();
        if let (Some(docs), Ok(shard)) = (docs, i32::try_from(shard)) {
            watch.opened(index, uuid, shard, docs);
        }
    }
}
