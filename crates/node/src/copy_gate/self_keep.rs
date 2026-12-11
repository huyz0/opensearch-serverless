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

use super::{CopyGates, ShardGate, holder};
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
}

#[cfg(feature = "reader")]
impl OwnKeep for Holder {
    fn keep_own(&self, ask: &CopyConfirmRequest, source: &dyn RangeSource) -> Result<(), Refusal> {
        Holder::keep_own(self, ask, source)
    }
}

/// Whether an index is on node disks, by name and uuid, read with no
/// request (the writer's index cache): `None` when it is not cached.
pub type IndexOnDisks = Box<dyn Fn(&str, &str) -> Option<bool> + Send + Sync>;

/// The node's own keeper and the per-index reading, both set once.
#[derive(Default)]
pub(super) struct Own {
    keep: OnceLock<Arc<dyn OwnKeep>>,
    on_disks: OnceLock<IndexOnDisks>,
}

/// Whether a shard's index is on node disks, as its gate last learnt.
pub(super) type KnownDisks = Mutex<Option<bool>>;

impl CopyGates {
    /// Keeps the writer's own copies through `keep` (the node's holder,
    /// once its record is reconciled); false when set already.
    pub fn set_own_keep(&self, keep: Arc<dyn OwnKeep>) -> bool {
        self.own.keep.set(keep).is_ok()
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
        *self.disks.lock().unwrap_or_else(PoisonError::into_inner) = Some(true);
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
            *known = Some(known.unwrap_or(false) || named);
        }
        known.unwrap_or(false)
    }

    /// Whether the node can keep its own copies: its holder is installed.
    pub(super) fn can_keep_own(&self) -> bool {
        self.gates.own.keep.get().is_some()
    }

    /// Keeps the writer's own copy of `commit`, whose extents are `all`,
    /// from the commit's source; false, counted, when there is no keeper
    /// or source or the keep fails.
    pub(super) fn keep_own(&self, commit: &GateCommit<'_>, all: &Arc<[CopyFile]>) -> bool {
        let g = &self.gates;
        let kept = match (g.own.keep.get(), commit.source) {
            (Some(keep), Some(source)) => {
                // ALLOC: the commit's list, once a publish of a shard on
                // node disks, at most manifest::MAX_FILES entries.
                let files = all.to_vec();
                let ask = holder::request(self, (commit.term, commit.generation), None, files);
                keep.keep_own(&ask, source).is_ok()
            }
            _ => false,
        };
        let counter = if kept {
            &g.stats.own_kept
        } else {
            &g.stats.own_refused
        };
        counter.fetch_add(1, Ordering::Relaxed);
        kept
    }
}
