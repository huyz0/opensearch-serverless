//! The holder's answer to a confirmation: pin, then copy what is not on
//! disk with the publish class's or the bulk class's copier
//! (docs/specs/ebs-recopy-time), then check the set is still kept.

use std::sync::atomic::Ordering;

use oss_blob::copy::RelayCopier;
use oss_cluster::pins::{CommitKey, Files};
use oss_transport::actions::copy_confirm::CopyFile;

use super::{COPY_BUFFER, held_runs};
use crate::copy_confirm::{CopyFailure, CopyFiles};
use crate::local_copy::LocalCopies;

impl LocalCopies {
    /// Pins and copies a confirmation's files with `copier`, the publish
    /// class's or the bulk class's.
    fn answer(
        &self,
        copier: &RelayCopier,
        (shard, index): (&str, Option<&str>),
        key: CommitKey,
        shape: Files,
        files: &[CopyFile],
    ) -> Result<(), CopyFailure> {
        if self.past_flood() {
            // No GET and no pin changed (docs/specs/ebs-disk-weights).
            self.shared.refused.fetch_add(1, Ordering::Relaxed);
            return Err(CopyFailure::NoRoom);
        }
        // Every extent the commit's set holds: an increment's base too, so
        // a base whose copy never finished is copied now.
        let (set, pending) = self.pin((shard, index), key, shape, files)?;
        if let Some(pending) = pending
            && self.pin_files.sync(pending).is_err()
        {
            self.stale(shard);
            self.shared.failed.fetch_add(1, Ordering::Relaxed);
            return Err(CopyFailure::Failed);
        }
        // ALLOC: one copy buffer a confirmation in flight, bounded by the
        // threads that answer them.
        let mut buf = vec![0u8; COPY_BUFFER];
        // Touching files not on disk yet, one GET a run.
        for (run, files) in held_runs::runs(&self.not_on_disk(&set)) {
            self.copy_pinned(copier, (shard, key), (&run, &files), &mut buf)?;
        }
        if self.kept(shard, key, &set) {
            Ok(())
        } else {
            Err(CopyFailure::Busy)
        }
    }
}

impl CopyFiles for LocalCopies {
    fn copy(
        &self,
        shard: (&str, Option<&str>),
        key: CommitKey,
        shape: Files,
        files: &[CopyFile],
    ) -> Result<(), CopyFailure> {
        self.answer(&self.holders.publish, shard, key, shape, files)
    }

    fn copy_bulk(
        &self,
        shard: (&str, Option<&str>),
        key: CommitKey,
        shape: Files,
        files: &[CopyFile],
    ) -> Result<(), CopyFailure> {
        self.answer(&self.holders.bulk, shard, key, shape, files)
    }

    fn release(&self, shard: &str, generation: u64) -> Result<(), CopyFailure> {
        self.drop_below(shard, generation)
    }

    fn begin(&self, shard: &str) {
        self.begin_answer(shard);
    }

    fn end(&self, shard: &str) {
        self.end_answer(shard);
    }
}
