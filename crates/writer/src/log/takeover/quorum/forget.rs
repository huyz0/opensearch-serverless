//! A dead node's closed epochs forgotten in its register once a reaper
//! judged every shard they name published (docs/specs/ebs-quorum-upkeep U3).

use oss_cluster::log_ensemble::EnsembleError;
use oss_format::EnsembleState;

use super::super::TakeoverError;
use super::{QuorumSource, locked, quorum};

/// The register as a forget left it: its floor and the epochs it lists,
/// so a writer drops what it tracked of the rest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Forgot {
    /// The register's floor, its highest epoch ever opened.
    pub floor: u64,
    /// Every epoch it still lists, ascending.
    pub listed: Vec<u64>,
}

/// What a forget on a judged fence did.
pub(in crate::log) enum Judged {
    /// The closed epochs are gone but the highest.
    Forgotten(Forgot),
    /// The register moved since the fence: nothing written.
    Moved,
    /// The reader was fenced afresh since: nothing written, that fence kept.
    Refenced,
}

impl QuorumSource {
    /// The generation of the register read the last fence took, if one
    /// is held: what a judgment made on that fence is about.
    pub(in crate::log) fn fenced_generation(&self) -> Option<u64> {
        locked(&self.seen).as_ref().map(|read| read.generation)
    }

    /// Drops from the register every closed epoch of the read the fence
    /// at generation `judged` took, by one swap on that read: an epoch
    /// opened or closed since makes it conflict, and nothing is dropped.
    /// The register's highest epoch stays (`Ensembles::forget`). When the
    /// reader was fenced afresh since `judged` (the reader is shared with
    /// takes, which refresh it), nothing is written and the newer fence is
    /// left to its holder: the judgment was not about it. Whether the
    /// register now holds none of them but the highest; a fence at
    /// `judged` is spent either way, so the next judgment reads afresh.
    ///
    /// # Errors
    ///
    /// When nothing was fenced, or the swap failed with no answer.
    pub(in crate::log) fn forget_judged(&self, judged: u64) -> Result<Judged, TakeoverError> {
        let read = {
            let mut seen = locked(&self.seen);
            match seen.as_ref() {
                None => return Err(quorum("nothing fenced to forget")),
                Some(read) if read.generation != judged => return Ok(Judged::Refenced),
                Some(_) => seen.take(),
            }
        };
        let Some(read) = read else {
            return Err(quorum("nothing fenced to forget"));
        };
        let forget: Vec<(u64, [u8; 16])> = read
            .ensemble
            .epochs
            .iter()
            .filter(|e| matches!(e.state, EnsembleState::Closed(_)))
            .map(|e| (e.epoch, e.opener))
            // ALLOC: one pair an epoch the register keeps, at most 64.
            .collect();
        match self.register()?.forget(&read, &forget) {
            Ok(after) => Ok(Judged::Forgotten(Forgot {
                floor: after.ensemble.floor,
                // ALLOC: one number an epoch the register lists, at most 64.
                listed: after.ensemble.epochs.iter().map(|e| e.epoch).collect(),
            })),
            Err(EnsembleError::Conflict(_) | EnsembleError::NotSeen(_)) => Ok(Judged::Moved),
            Err(e) => Err(quorum(e)),
        }
    }

    /// Whether the register, read again, no longer lists `epoch`, an epoch
    /// it once opened (at or below its floor): forgotten, which a register
    /// does only to an epoch holding nothing unpublished. Asked once,
    /// before a read every replica failed is refused.
    ///
    /// # Errors
    ///
    /// When the register cannot be read.
    pub(super) fn forgotten(&self, epoch: u64) -> Result<bool, TakeoverError> {
        let read = self.register()?.read().map_err(quorum)?;
        Ok(epoch <= read.ensemble.floor && read.epoch(epoch).is_none())
    }
}
