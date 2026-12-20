//! Forgetting: a writer's epochs that its register no longer lists are
//! dropped with their entries, durably, and remembered (the register's
//! floor and the epochs it still listed at or below it), so a late append
//! or recover to any unlisted epoch at or below that floor, held here or
//! not, is refused `Fenced` and never re-creates it. The caller reads the register; this replica makes no request.

use super::QuorumReplica;
use crate::codec::Record;
use crate::decide;
use crate::error::Refusal;

/// The epochs one writer holds at this replica, for an upkeep pass
/// deciding whose register to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldEpochs {
    /// The writer node.
    pub writer: Box<str>,
    /// The highest epoch it appended at here.
    pub highest: Option<u64>,
    /// Its seal floor here.
    pub floor: Option<u64>,
    /// Every epoch held here, ascending; never empty.
    pub epochs: Vec<u64>,
}

impl HeldEpochs {
    /// Whether some epoch held may be one the register dropped: more than
    /// one is held, or the one held is sealed. A lone unsealed epoch is
    /// the writer's live one, as far as this replica knows.
    pub fn stale(&self) -> bool {
        self.epochs.len() > 1
            || self
                .epochs
                .last()
                .is_some_and(|&e| self.floor.is_some_and(|f| e <= f))
    }
}

impl QuorumReplica {
    /// Drops every epoch of `writer` held at or below `floor` that
    /// `listed` does not name, and refuses any such epoch from now on,
    /// where `floor` and `listed` are the writer's register floor and
    /// listed epochs, read after the register dropped them. A read with a
    /// floor below the last forget's changes nothing. Answers the number
    /// of epochs dropped, once durable.
    ///
    /// # Errors
    /// See [`Refusal`]: `Invalid` for an empty or overlong name, a floor
    /// past the wire's numbers or more than [`crate::MAX_LISTED`] listed
    /// epochs; `Broken` once the journal failed.
    pub fn forget(&self, writer: &str, floor: u64, listed: &[u64]) -> Result<usize, Refusal> {
        let mut g = self.lock();
        loop {
            if g.broken {
                return Err(Refusal::Broken);
            }
            let plan = match decide::forget(&g.state, writer, floor, listed) {
                Ok(Some(plan)) => plan,
                Ok(None) => return self.answer(g, Ok(0)),
                Err(refusal) => return self.answer(g, Err(refusal)),
            };
            let need = writer
                .len()
                .saturating_add(plan.epochs.len().saturating_mul(8))
                .saturating_add(plan.forgot.kept.len().saturating_mul(8))
                .saturating_add(64);
            match self.room(g, need) {
                Ok((next, true)) => g = next,
                Ok((next, false)) => {
                    g = next;
                    continue;
                }
                Err(refusal) => return Err(refusal),
            }
            let dropped = plan.epochs.len();
            g.state
                .forget(writer, Some(plan.forgot.clone()), &plan.epochs);
            g.journal.stage(&Record::Forget {
                writer,
                forgot: plan.forgot,
                epochs: plan.epochs,
            });
            self.staged(&mut g);
            return self.answer(g, Ok(dropped));
        }
    }

    /// Every writer holding an epoch here, by name.
    pub fn held_epochs(&self) -> Vec<HeldEpochs> {
        let g = self.lock();
        // ALLOC: one entry a writer holding epochs, at most MAX_WRITERS
        // (appends refused past it), each at most MAX_EPOCHS epochs.
        let mut out: Vec<HeldEpochs> = g
            .state
            .writers
            .iter()
            .filter(|(_, w)| !w.epochs.is_empty())
            .map(|(name, w)| HeldEpochs {
                writer: name.clone(),
                highest: w.meta.highest,
                floor: w.meta.floor,
                epochs: w.epochs.keys().copied().collect(),
            })
            .collect();
        out.sort_by(|a, b| a.writer.cmp(&b.writer));
        out
    }
}
