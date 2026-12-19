//! A writer's release (docs/specs/ebs-disk-weights): the commit over a
//! generation is published and this holder was not asked for it, so every
//! set below that generation goes, the newest kept one too, which no
//! request frees ([`ShardPins::release_below`] keeps it).
//!
//! [`ShardPins::release_below`]: oss_cluster::pins::ShardPins::release_below

use std::sync::PoisonError;
use std::sync::atomic::Ordering;

use super::super::named::held_name;
use super::super::pin_log::Op;
use super::super::{LocalCopies, evict};
use super::{borrowed, pinned_bytes};
use crate::copy_confirm::CopyFailure;
use oss_cluster::pins::CommitKey;

impl LocalCopies {
    /// Lets go of every set `shard` keeps below `generation`, its log
    /// rewritten (or removed) and fsynced before anything is deleted, then deletes what no shard
    /// names any more. A shard left with no set is no longer held. Nothing
    /// kept below `generation` is no change.
    ///
    /// # Errors
    ///
    /// [`CopyFailure::Failed`] when the change could not be logged: the
    /// pins stay as they were, and the log is rewritten at the next change.
    pub(in crate::local_copy) fn drop_below(
        &self,
        shard: &str,
        generation: u64,
    ) -> Result<(), CopyFailure> {
        self.let_go_where(shard, generation, |pins| {
            pins.drop_below(generation);
        })
    }

    /// Lets go of the one set `shard` keeps for commit `key`, as
    /// [`Self::drop_below`] does its sets: the writer's own set for a
    /// commit this node took the shard past at a newer term over the same
    /// generation. A set not kept is no change.
    ///
    /// # Errors
    ///
    /// As [`Self::drop_below`].
    pub(in crate::local_copy) fn drop_set(
        &self,
        shard: &str,
        key: CommitKey,
    ) -> Result<(), CopyFailure> {
        self.let_go_where(shard, key.generation, |pins| {
            pins.drop_set(key);
        })
    }

    /// Applies `change` to `shard`'s pins; when it let go of a set, logs
    /// the sets left as a snapshot (the op, over `generation`, is never
    /// appended) and deletes what no shard names any more.
    fn let_go_where(
        &self,
        shard: &str,
        generation: u64,
        change: impl FnOnce(&mut oss_cluster::pins::ShardPins<super::super::named::Run>),
    ) -> Result<(), CopyFailure> {
        let name = held_name(shard);
        let mut named = self
            .shared
            .named
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut pins = self
            .shared
            .pins
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let pins = &mut *pins;
        let Some(held) = pins.by_shard.get_mut(shard) else {
            return Ok(());
        };
        let mut next = held.pins.clone();
        change(&mut next);
        if next.sets() == held.pins.sets() {
            return Ok(());
        }
        // Written as a snapshot of the sets kept (frames every binary
        // reads), synced under the locks before any delete: a crash must
        // not find the sets on disk without their files. It holds every
        // copy on this node for one fsync, and releases are rare.
        let logged = if next.is_empty() {
            self.pin_files.remove(shard)
        } else {
            held.log.stale = true;
            self.pin_files
                .record(
                    (shard, held.index.as_deref(), held.on_disks),
                    &mut held.log,
                    &Op::Release(generation),
                    &next,
                )
                .map(|_| ())
        };
        if logged.is_err() {
            held.log.stale = true;
            self.shared.failed.fetch_add(1, Ordering::Relaxed);
            return Err(CopyFailure::Failed);
        }
        let others = pins.stored.saturating_sub(held.pins.stored());
        held.pins = next;
        pins.stored = others.saturating_add(held.pins.stored());
        let bytes = pinned_bytes(&held.pins);
        pins.bytes = pins.bytes.saturating_sub(held.bytes).saturating_add(bytes);
        held.bytes = bytes;
        let unnamed = named
            .pin(&name, &borrowed(&held.pins.pinned()), usize::MAX)
            .unwrap_or_default();
        if held.pins.is_empty() {
            // Its log is gone already.
            pins.by_shard.remove(shard);
        }
        let names = evict::let_go(&named, &unnamed, &self.extents);
        evict::delete_all(&self.local, &names, &self.shared);
        Ok(())
    }
}
