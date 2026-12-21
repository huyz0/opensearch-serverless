//! The other writers' quorum log epochs a draining node keeps
//! (docs/specs/ebs-drain-quorum): the node leaves the writers' candidates
//! at the drain's start, its replica answering `Off` to incarnation calls,
//! and the drain ends only once no epoch it keeps a replica of is still
//! open in its writer's register. Writers roll off it on their own: a peer
//! missing from the candidates for `roll_after` is rolled past.

use std::sync::Arc;

use oss_blob::StateStore;
use oss_blob::register::ABSENT_GENERATION;
use oss_cluster::log_ensemble::Ensembles;
use oss_format::{EnsembleState, LogEnsemble};

use super::{Evacuation, Phase, QuorumHeld, Waiting};
use crate::quorum_replica::ReplicaSlot;

impl Evacuation {
    /// Has the drain take this node out of other writers' quorum logs:
    /// left at its start, and drained only once none of their epochs held
    /// here is open; false when set already.
    pub fn set_quorum(&self, quorum: Arc<dyn QuorumHeld>) -> bool {
        self.quorum.set(quorum).is_ok()
    }

    /// First in a drain: writers roll off this node while it evacuates.
    pub(super) fn leave_quorum(&self) {
        if let Some(quorum) = self.quorum.get() {
            quorum.leave();
        }
    }

    /// Once nothing is held: whether other writers' epochs held here are
    /// still open, the status then waiting on them.
    pub(super) fn quorum_open(&self) -> bool {
        let open = self.quorum.get().map_or(0, |q| q.open_foreign());
        if open == 0 {
            return false;
        }
        let mut state = self.state();
        state.phase = Phase::Evacuating;
        state.held = 0;
        state.waiting.clear();
        state.waiting.insert(Waiting::Quorum, open);
        true
    }
}

/// A writer's register as the drain reads it: `Ok(None)` when absent,
/// `Err` when it cannot be read.
pub type ReadEnsemble = Box<dyn Fn(&str) -> Result<Option<LogEnsemble>, String> + Send + Sync>;

/// This node's replica of other writers' quorum logs, as its drain sees it.
pub struct ReplicaEpochs {
    slot: Arc<ReplicaSlot>,
    read: ReadEnsemble,
    own: String,
}

impl ReplicaEpochs {
    /// The epochs `slot`'s replica holds of writers other than `own`,
    /// their registers read by `read`.
    #[must_use]
    pub fn new(slot: Arc<ReplicaSlot>, read: ReadEnsemble, own: &str) -> Self {
        Self {
            slot,
            read,
            // ALLOC: one node id, once a node.
            own: own.to_owned(),
        }
    }

    /// As [`Self::new`], the registers read under `base` in `state`: one
    /// register read a writer with epochs held here, at each look while
    /// the drain waits on them, never otherwise.
    #[must_use]
    pub fn over_store(
        slot: Arc<ReplicaSlot>,
        state: Arc<dyn StateStore>,
        base: &str,
        own: &str,
    ) -> Self {
        // ALLOC: the base, once a node.
        let base = base.to_owned();
        // ALLOC: once a node.
        let read: ReadEnsemble = Box::new(move |writer| {
            let read = Ensembles::new(state.as_ref(), &base, writer)
                .and_then(|e| e.read())
                .map_err(|e| e.to_string())?;
            Ok((read.generation != ABSENT_GENERATION).then_some(read.ensemble))
        });
        Self::new(slot, read, own)
    }

    /// How many of `epochs` `register` lists open with this node in one of
    /// its fragments.
    fn open_here(&self, register: &LogEnsemble, epochs: &[u64]) -> usize {
        register
            .epochs
            .iter()
            .filter(|e| e.state == EnsembleState::Open && epochs.contains(&e.epoch))
            .filter(|e| {
                e.fragments
                    .iter()
                    .any(|f| f.replicas.iter().any(|r| r.node_id == self.own))
            })
            .count()
    }
}

impl QuorumHeld for ReplicaEpochs {
    fn leave(&self) {
        self.slot.leave();
    }

    fn open_foreign(&self) -> usize {
        let Some(replica) = self.slot.replica() else {
            // A journal still replaying may hold open epochs: wait for it.
            return usize::from(self.slot.starting());
        };
        let mut open = 0usize;
        for held in replica.held_epochs() {
            if *held.writer == *self.own {
                continue;
            }
            let here = match (self.read)(&held.writer) {
                Ok(Some(register)) => self.open_here(&register, &held.epochs),
                // No register: none of its epochs can be open.
                Ok(None) => 0,
                Err(why) => {
                    oss_obs::warn!(
                        "ebs drain: a quorum log register could not be read, its epochs wait",
                        writer = &*held.writer,
                        why = &why
                    );
                    held.epochs.len()
                }
            };
            open = open.saturating_add(here);
        }
        open
    }
}

#[cfg(test)]
mod tests;
