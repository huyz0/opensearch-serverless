//! Restoring the commit a taken shard opens from.

use lucene_store::ByteBuffersDirectory;
use oss_format::ShardRef;
use std::sync::Arc;

use oss_writer::takeover::fanout::ReadFanout;
use oss_writer::takeover::{restore_fanned, restore_value_fanned};

use super::HeadOpener;

impl HeadOpener {
    /// Restores read as `fanout` allows, shared by every opener of the node:
    /// `serverless.writer.restore.read_fanout`. Serial unless set.
    #[must_use]
    pub fn with_read_fanout(mut self, fanout: Arc<ReadFanout>) -> Self {
        self.fanout = fanout;
        self
    }

    /// Restores into `dir` the commit a taken shard opens from: the logged
    /// one `from`, a bucket member's, or the register's.
    pub(super) fn restore_into(
        &self,
        dir: &ByteBuffersDirectory,
        at: &ShardRef<'_>,
        bucketed: bool,
        member: &Option<(Vec<u8>, u64)>,
        from: Option<&crate::writer::open_logged::Adopting>,
    ) -> Result<(), String> {
        // ALLOC: one buffer a restore, buffer_bytes.
        let mut buf = vec![0u8; self.buffer_bytes];
        let store = self.store.as_ref();
        match (bucketed, member, from) {
            // The logged commit is the one restored, and the one the publish
            // then swaps in over the register read.
            (false, _, Some(a)) => restore_value_fanned(
                store,
                &self.base,
                at,
                (&a.candidate.manifest, a.candidate.generation),
                dir,
                &mut buf,
                &self.fanout,
            )
            .map(|_| ()),
            (true, Some((value, version)), _) => restore_value_fanned(
                store,
                &self.base,
                at,
                (value, *version),
                dir,
                &mut buf,
                &self.fanout,
            )
            .map(|_| ()),
            // A member with no commit yet restores nothing.
            (true, None, _) => Ok(()),
            (false, _, None) => restore_fanned(
                self.descriptors.shard_registers().as_ref(),
                store,
                &self.base,
                at,
                dir,
                &mut buf,
                &self.fanout,
            )
            .map(|_| ()),
        }
        .map_err(|e| e.to_string())
    }
}
