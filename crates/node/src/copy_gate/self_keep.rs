//! The writer's own copy of an index on node disks (docs/specs/ebs-accept):
//! before any holder is asked, the writer keeps its commit through its own
//! holder path, read from its own directory, recorded in its holdings
//! record, and only then counts as a copy. A keep that fails refuses the
//! publish; the writer's copy is never left out of the count instead, since
//! holders copy from it.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use oss_blob::copy::RangeSource;
use oss_transport::actions::copy_confirm::{CopyConfirmRequest, CopyFile, Refusal};
use oss_writer::publish::GateCommit;

use super::plan::{Key, Remembered, Send as Sent, held_after, plan};
use super::{CopyGates, ShardGate, holder};

/// The process the writer's own copy is remembered under: always this one.
pub(super) const OWN: &str = "";
#[cfg(feature = "reader")]
use crate::copy_confirm::Holder;

/// Keeps the writer's own copy of a commit.
pub trait OwnKeep: Send + Sync {
    /// Copies, pins and records the files `ask` names, read from `source`,
    /// returning only once they are kept as a holder keeps them.
    ///
    /// # Errors
    ///
    /// Why they were not kept.
    fn keep_own(&self, ask: &CopyConfirmRequest, source: &dyn RangeSource) -> Result<(), Refusal>;

    /// Lets go of every set the shard `ask` names keeps below its
    /// generation, as a holder does on a release; whether it did.
    fn release_own(&self, ask: &CopyConfirmRequest) -> bool;

    /// Lets go of the one set kept for the commit `ask` names (its term and
    /// generation), which this node can no longer publish; whether it did.
    /// Kept by default (test fakes).
    fn drop_own(&self, _ask: &CopyConfirmRequest) -> bool {
        false
    }

    /// [`Self::keep_own`], and whether the copy may count towards the
    /// commit's copies (false once this node drains: kept as the source
    /// holders copy from, never counted). The default, always counted, is
    /// for keepers that never drain (test fakes); the node's holder
    /// overrides it and [`Self::draining`].
    ///
    /// # Errors
    ///
    /// Why they were not kept.
    fn keep_own_counted(
        &self,
        ask: &CopyConfirmRequest,
        source: &dyn RangeSource,
    ) -> Result<bool, Refusal> {
        self.keep_own(ask, source).map(|()| true)
    }

    /// Whether this node drains now, so its own copies count for nothing;
    /// never, by default (see [`Self::keep_own_counted`]).
    fn draining(&self) -> bool {
        false
    }

    /// Copies, pins and records the commit a successor writer opens an
    /// `ebs` shard from, read from the nodes `ask` names and never the
    /// object store, waiting no longer than `until`. A keeper that cannot
    /// reach them refuses [`Refusal::NoPeerCopy`].
    ///
    /// # Errors
    ///
    /// Why it was not kept.
    fn keep_taken(
        &self,
        _ask: &CopyConfirmRequest,
        _until: Option<std::time::Instant>,
    ) -> Result<(), Refusal> {
        Err(Refusal::NoPeerCopy)
    }
}

#[cfg(feature = "reader")]
impl OwnKeep for Holder {
    fn keep_own(&self, ask: &CopyConfirmRequest, source: &dyn RangeSource) -> Result<(), Refusal> {
        Holder::keep_own(self, ask, source)
    }

    fn release_own(&self, ask: &CopyConfirmRequest) -> bool {
        Holder::release_own(self, ask)
    }

    fn drop_own(&self, ask: &CopyConfirmRequest) -> bool {
        Holder::drop_own(self, ask)
    }

    fn keep_own_counted(
        &self,
        ask: &CopyConfirmRequest,
        source: &dyn RangeSource,
    ) -> Result<bool, Refusal> {
        Holder::keep_own_counted(self, ask, source)
    }

    fn draining(&self) -> bool {
        Holder::draining(self)
    }

    fn keep_taken(
        &self,
        ask: &CopyConfirmRequest,
        until: Option<std::time::Instant>,
    ) -> Result<(), Refusal> {
        Holder::keep_taken(self, ask, until)
    }
}

/// Whether an index is on node disks, by name and uuid, read with no
/// request (the writer's index cache): `None` when it is not cached.
pub type IndexOnDisks = Box<dyn Fn(&str, &str) -> Option<bool> + Send + Sync>;

/// The node's own keeper and the per-index reading, both set once.
#[derive(Default)]
pub(super) struct Own {
    pub(super) keep: OnceLock<Arc<dyn OwnKeep>>,
    on_disks: OnceLock<IndexOnDisks>,
    /// What successors kept, until each shard's first own keep.
    pub(super) seeds: super::taken::Seeds,
    /// This node's local copies alone, a successor's restore source.
    local: OnceLock<Arc<dyn oss_blob::BlobStore>>,
}

/// Whether a shard's index is on node disks, as its gate last learnt, and
/// who a repair's or drain's look named as holding its commit.
pub(super) type KnownDisks = Mutex<Disks>;

/// What a shard's gate knows of its index on node disks.
#[derive(Debug, Default)]
pub(super) struct Disks {
    /// Whether the index is on node disks; `None` until named.
    pub(super) on: Option<bool>,
    /// The nodes the commit last asked about by a repair or drain names as
    /// holding it (its confirmed holders and its writer), and whether this
    /// node holds it too; `None` for the publisher's own asks.
    pub(super) named: Option<(Vec<String>, bool)>,
}

impl CopyGates {
    /// Keeps the writer's own copies through `keep` (the node's holder,
    /// once its record is reconciled); false when set already.
    pub fn set_own_keep(&self, keep: Arc<dyn OwnKeep>) -> bool {
        self.own.keep.set(keep).is_ok()
    }

    /// Restores a successor's shards on node disks from `local`, a store
    /// over this node's local copies alone (set with the keeper); false
    /// when set already.
    pub fn set_on_disks_store(&self, local: Arc<dyn oss_blob::BlobStore>) -> bool {
        self.own.local.set(local).is_ok()
    }

    /// This node's local copies alone, once set.
    #[must_use]
    pub fn on_disks_store(&self) -> Option<Arc<dyn oss_blob::BlobStore>> {
        self.own.local.get().map(Arc::clone)
    }

    /// Reads whether each index is on node disks from `on_disks`; false
    /// when set already.
    pub fn set_index_on_disks(&self, on_disks: IndexOnDisks) -> bool {
        self.own.on_disks.set(on_disks).is_ok()
    }
}

impl ShardGate {
    /// Tells the gate its shard opened on node disks, as the index's
    /// descriptor names it.
    pub fn opened_on_disks(&self) {
        self.disks.lock().unwrap_or_else(PoisonError::into_inner).on = Some(true);
    }

    /// Whether this shard's index is on node disks: once named so, by its
    /// open or its cache entry, always (an index's storage mode does not
    /// change); else as its cache entry names it; never, until named.
    pub(super) fn on_disks(&self) -> bool {
        let named = self
            .gates
            .own
            .on_disks
            .get()
            .and_then(|read| read(&self.index, &self.uuid));
        let mut known = self.disks.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(named) = named {
            known.on = Some(known.on.unwrap_or(false) || named);
        }
        known.on.unwrap_or(false)
    }

    /// Keeps the commit at `key` through `keep`: only what it adds to the
    /// set the writer last kept in full, as a holder is sent (a pin log
    /// append of the new files, not the whole list), the whole list when
    /// that set is gone; remembered once kept. `Some` once kept, saying
    /// whether the copy counts.
    fn keep_own_from(
        &self,
        keep: &dyn OwnKeep,
        key: Key,
        all: &Arc<[CopyFile]>,
        source: &dyn RangeSource,
    ) -> Option<bool> {
        // A successor's first keep builds on the set it opened from.
        // A take's key holds the published commit (a retake's take may
        // join an own set at it): never dropped as a retaken set.
        if let Some(taken) = self.gates.own.seeds.key_of(&self.uuid, self.shard) {
            self.state().taken = Some(taken);
        }
        let own = self.state().own.clone();
        let mine = own.is_some();
        let last = own.or_else(|| {
            let (kept, sources) = self.gates.own.seeds.take(&self.uuid, self.shard)?;
            // Let go of after the first publish, unless it asks them.
            self.state().taken_from = sources;
            Some(kept)
        });
        let send = plan(last.as_ref(), OWN, key, all);
        let ask = |send: Sent| {
            let (base, files) = match send {
                Sent::Whole(files) => (None, files),
                Sent::Over(base, files) => (Some(base), files),
            };
            holder::request(self, key, base, files)
        };
        let resend = matches!(send, Sent::Over(..));
        let kept = match keep.keep_own_counted(&ask(send), source) {
            // The set it was over is gone (let go, shed): the whole list.
            // ALLOC: the commit's list, once a publish whose own set is gone.
            Err(Refusal::NeedWhole) if resend => keep
                .keep_own_counted(&ask(Sent::Whole(all.to_vec())), source)
                .ok(),
            answer => answer.ok(),
        };
        self.state().own = kept.is_some().then(|| Remembered {
            key,
            ephemeral: OWN.to_owned(),
            files: held_after(last.as_ref(), OWN, key, all),
        });
        // A claim's own set at a newer term over the same generation is
        // not yet swapped in: the earlier one may still publish until it is.
        if kept.is_some() && mine && !self.claims(key) {
            self.drop_retaken(keep, last.as_ref(), key);
        }
        kept
    }

    /// Lets go of the set this node last kept as its own when the commit at
    /// `key` was kept over the same generation at a newer term: the node
    /// took the shard again (its earlier writer let go first), so the
    /// earlier commit can never publish, and each retake that falls short
    /// would otherwise pin one more whole copy until the disk is full. Never
    /// a seed, nor the key a take kept the published commit at: that set
    /// holds the commit readers open now.
    fn drop_retaken(&self, keep: &dyn OwnKeep, last: Option<&Remembered>, key: Key) {
        let taken = self.state().taken;
        let Some(last) = last
            .filter(|l| l.key.1 == key.1 && l.key.0 < key.0 && taken.is_none_or(|t| t != l.key))
        else {
            return;
        };
        let ask = holder::request(self, last.key, None, Vec::new());
        if keep.drop_own(&ask) {
            self.gates
                .stats
                .own_released
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The commit at `key` was published with the writer's own copy kept:
    /// the writer lets go of its own sets below it, which it would
    /// otherwise keep until its next commit (an idle shard, forever).
    pub(super) fn release_own(&self, key: Key) {
        if self.state().own.as_ref().is_none_or(|own| own.key != key) {
            return;
        }
        if let Some(keep) = self.gates.own.keep.get() {
            let mut ask = holder::request(self, key, None, Vec::new());
            ask.release = true;
            keep.release_own(&ask);
            self.gates
                .stats
                .own_released
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Whether the node can keep its own copies: its holder is installed.
    pub(super) fn can_keep_own(&self) -> bool {
        self.gates.own.keep.get().is_some()
    }

    /// Keeps the writer's own copy of `commit`, whose extents are `all`,
    /// from the commit's source: `Some` once kept, saying whether it counts
    /// (not while this node drains); `None`, counted, when there is no
    /// keeper or source or the keep fails.
    pub(super) fn keep_own(&self, commit: &GateCommit<'_>, all: &Arc<[CopyFile]>) -> Option<bool> {
        let g = &self.gates;
        let kept = match (g.own.keep.get(), commit.source) {
            (Some(keep), Some(source)) => {
                self.keep_own_from(keep.as_ref(), (commit.term, commit.generation), all, source)
            }
            _ => None,
        };
        let counter = match kept {
            Some(true) => &g.stats.own_kept,
            Some(false) => {
                g.stats.own_kept.fetch_add(1, Ordering::Relaxed);
                &g.stats.own_uncounted
            }
            None => &g.stats.own_refused,
        };
        counter.fetch_add(1, Ordering::Relaxed);
        kept
    }

    /// Whether this node's own copies count for nothing now: it drains.
    pub(super) fn own_uncounted(&self) -> bool {
        self.gates
            .own
            .keep
            .get()
            .is_some_and(|keep| keep.draining())
    }
}
