//! The checkpoints a node writes when it stops: every model that has been
//! fed since its last checkpoint, so the node that takes the detector over
//! reads them instead of searching the history.

use std::time::{Duration, Instant};

use oss_meta::Written;

use super::Runner;
use super::checkpointing::pack;

/// What a flush did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Flushed {
    /// Checkpoints written.
    pub written: usize,
    /// Checkpoints another node's newer one beat, or a failed store.
    pub failed: usize,
    /// Dirty detectors left unwritten when the time ran out.
    pub dropped: usize,
}

impl Runner {
    /// Writes the checkpoint of every detector whose models were fed since
    /// its last one, stopping after `budget`: what is left is counted in
    /// `dropped` and the takeover searches the history for it.
    pub fn flush(&self, budget: Duration) -> Flushed {
        let mut report = Flushed::default();
        let Some(c) = &self.checkpoints else {
            return report;
        };
        let deadline = Instant::now().checked_add(budget);
        let late = || deadline.is_some_and(|d| Instant::now() >= d);
        for (id, state) in self.lock().iter_mut() {
            let Some(last) = state.model.last_fed_slot() else {
                continue;
            };
            if last <= state.checkpoint.1 {
                continue;
            }
            if late() {
                report.dropped = report.dropped.saturating_add(1);
                continue;
            }
            match c.save(id, &state.model, last, state.checkpoint.0) {
                Ok(Written::Applied(g)) => {
                    state.checkpoint = (g, last);
                    report.written = report.written.saturating_add(1);
                }
                Ok(Written::Lost) | Err(_) => report.failed = report.failed.saturating_add(1),
            }
        }
        let mut entities = self
            .entities
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (id, held) in entities.iter_mut() {
            let last = held
                .models
                .values()
                .filter_map(|(m, _)| m.last_fed_slot())
                .max();
            let Some(last) = last.filter(|l| *l > held.checkpoint.1) else {
                continue;
            };
            if late() {
                report.dropped = report.dropped.saturating_add(1);
                continue;
            }
            let chunks = pack(held.models.iter().map(|(k, (m, _))| (k.as_str(), m)));
            match c.save_entities(id, &chunks, last, held.checkpoint.0) {
                Ok(Written::Applied(g)) => {
                    held.checkpoint = (g, last);
                    report.written = report.written.saturating_add(1);
                }
                Ok(Written::Lost) | Err(_) => report.failed = report.failed.saturating_add(1),
            }
        }
        report
    }
}
