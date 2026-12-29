//! What the log still holds of each shard, for publishes, the lease and
//! cleanup.

use std::collections::BTreeMap;

use oss_format::{NodeLogEpoch, OrdinalRange, ShardKey, trim_below};

use super::{Inner, NodeLogCommitter, Position, epoch_entry};

impl NodeLogCommitter {
    /// Records that a shard published everything up to `up_to`, a position
    /// [`NodeLogCommitter::commit`] returned for it or
    /// [`NodeLogCommitter::last_position`], so the log no longer needs it;
    /// a pinned shard's covered runs stay readable until the pin goes.
    pub fn on_published(&self, shard: &ShardKey, up_to: Position) {
        let mut inner = self.lock();
        let pinned = self.pinned_locked(&mut inner, shard);
        for (epoch, state) in inner.epochs.range_mut(..=up_to.epoch) {
            let Some(runs) = state.unpublished.get(shard) else {
                continue;
            };
            let below = if *epoch < up_to.epoch {
                u64::MAX
            } else {
                up_to.ordinal.saturating_add(1)
            };
            let kept = trim_below(runs, below);
            if let Some(read) = pinned {
                // Published, but pinned: kept readable, and the trim point
                // stays below it, until the pin goes, but for what its
                // holder read already.
                let dropped = super::pin::unread(super::pin::kept_below(runs, below), *epoch, read);
                if !dropped.is_empty() {
                    // ALLOC: one entry a pinned shard, its runs a handful.
                    state
                        .retained
                        .entry(shard.clone())
                        .or_default()
                        .extend(dropped);
                }
            }
            if kept.is_empty() {
                state.unpublished.remove(shard);
            } else {
                state.unpublished.insert(shard.clone(), kept);
            }
        }
    }

    /// Where a shard's last records landed, across every epoch this node
    /// tracks; `None` when the log holds nothing unpublished of it.
    pub fn last_position(&self, shard: &ShardKey) -> Option<Position> {
        let inner = self.lock();
        inner.epochs.iter().rev().find_map(|(epoch, state)| {
            state.unpublished.get(shard)?.last().map(|run| Position {
                epoch: *epoch,
                ordinal: run.to,
            })
        })
    }

    /// For every epoch this node tracks, the runs holding a shard's
    /// unpublished records, oldest first: what this node reads to reopen
    /// one of its own shards from the log.
    pub fn unpublished_runs(&self, shard: &ShardKey) -> BTreeMap<u64, Vec<OrdinalRange>> {
        let inner = self.lock();
        inner
            .epochs
            .iter()
            .filter_map(|(epoch, state)| {
                let runs = state.unpublished.get(shard).filter(|r| !r.is_empty())?;
                Some((*epoch, runs.clone()))
            })
            // ALLOC: one entry an epoch holding the shard, a handful.
            .collect()
    }

    /// The newest term a shard was admitted at in any epoch this node
    /// tracks: the term its records were written under; `None` when never
    /// admitted.
    pub fn admitted_term(&self, shard: &ShardKey) -> Option<i64> {
        let inner = self.lock();
        inner
            .epochs
            .values()
            .filter_map(|state| state.admitted.get(shard).copied())
            .max()
    }

    /// Forgets that a shard was admitted, so its next records in any epoch
    /// are checked again: for a shard this node let go of.
    pub fn forget(&self, shard: &ShardKey) {
        let mut inner = self.lock();
        for state in inner.epochs.values_mut() {
            state.admitted.remove(shard);
        }
    }

    /// Every epoch a successor would have to fence and replay, for the
    /// lease: the one being written, and every earlier one still holding
    /// unpublished records, oldest first.
    /// Empty on the quorum log: its epochs are in its own register, never
    /// in the lease.
    pub fn positions(&self) -> Vec<NodeLogEpoch> {
        if self.backend.is_quorum() {
            // ALLOC: none; an empty list.
            return Vec::new();
        }
        Self::positions_locked(&self.lock())
    }

    pub(super) fn positions_locked(inner: &Inner) -> Vec<NodeLogEpoch> {
        // ALLOC: one entry an open epoch, a handful.
        let mut out: Vec<NodeLogEpoch> = inner
            .epochs
            .iter()
            .filter(|(_, state)| !state.complete())
            .map(|(epoch, state)| epoch_entry(*epoch, state.trim_point(), state.next))
            // ALLOC: one entry an open epoch, a handful.
            .collect();
        if let Some(opening) = inner.opening {
            out.push(epoch_entry(opening, 0, 0));
        }
        out
    }

    /// Removes and returns the epochs no longer written and holding nothing
    /// unpublished, for deletion (none on the quorum log, whose committer
    /// hands them to the log with `take_complete_quorum` instead: a quorum
    /// epoch taken here is never forgotten in the register): every slot up to and including each one's
    /// `landed`, since that slot is the one an append of unknown outcome
    /// may have taken.
    pub fn take_complete(&self) -> Vec<NodeLogEpoch> {
        let mut inner = self.lock();
        let complete: Vec<u64> = inner
            .epochs
            .iter()
            .filter(|(_, state)| state.complete())
            .map(|(epoch, _)| *epoch)
            // ALLOC: the complete epochs, a handful.
            .collect();
        let taken = complete.into_iter().filter_map(|epoch| {
            let state = inner.epochs.remove(&epoch)?;
            Some(epoch_entry(epoch, state.next, state.next))
        });
        if self.backend.is_quorum() {
            // Forgotten here, never deleted from S3: the quorum log trims
            // through its replicas.
            taken.for_each(drop);
            // ALLOC: none; an empty list.
            return Vec::new();
        }
        // ALLOC: as above.
        taken.collect()
    }

    /// The trim point of the epoch being written, the lowest slot it may
    /// still need; `None` when no epoch is being written.
    pub fn trim_point(&self) -> Option<u64> {
        let inner = self.lock();
        inner
            .current
            .and_then(|c| inner.epochs.get(&c))
            .map(crate::log::epochs::EpochState::trim_point)
    }
}
