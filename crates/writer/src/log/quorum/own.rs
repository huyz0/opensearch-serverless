//! The node's own earlier epochs, closed before the next one opens
//! (docs/specs/ebs-quorum-takeover T4, D4, D5, D9).
//!
//! Before an open, every epoch the register keeps open is closed by the
//! opening process: an unseen attempt of its own closed empty with one
//! register write, and an epoch it ended, or a previous process's (a
//! restart in place), with [`close_epoch`]. The process's live epoch is
//! never among them: there is none while it opens. A process that finds
//! an epoch above the first it opened that another process of its node
//! id opened is deposed: its log ends and it seals nothing.

use std::sync::atomic::Ordering;

use oss_cluster::log_ensemble::{EnsembleRead, Ensembles};
use oss_format::{EnsembleState, MAX_ENSEMBLE_EPOCHS};

use super::close::{CloseConfig, close_epoch};
use super::stats::bump;
use super::{Live, OpenRefusal, QuorumLog};

impl QuorumLog {
    /// Closes every epoch `read` keeps open, oldest first, and notes the
    /// ends of the epochs this process ended: the register as it then
    /// stands.
    pub(super) fn close_earlier(
        &self,
        live: &mut Live,
        ensembles: &Ensembles<'_>,
        mut read: EnsembleRead,
    ) -> Result<EnsembleRead, OpenRefusal> {
        // Each pass closes one epoch, and the register keeps at most
        // MAX_ENSEMBLE_EPOCHS.
        for _ in 0..=MAX_ENSEMBLE_EPOCHS {
            if self.depose_if_found(live, &read) {
                let why = live.terminal.clone().unwrap_or_default();
                live.register = Some(read);
                return Err(OpenRefusal::Terminal(why));
            }
            let open = read
                .ensemble
                .epochs
                .iter()
                .find(|e| e.state == EnsembleState::Open)
                .map(|e| (e.epoch, e.opener));
            let Some((epoch, opener)) = open else {
                self.note_closed(live, &read);
                super::open::keep_held(&mut live.mine, &read);
                return Ok(read);
            };
            if live.unseen.contains(&opener) {
                // Never written: closed empty, with no seal.
                read = match ensembles.close(&read, epoch, &opener, None) {
                    Ok(closed) => closed,
                    Err(e) => return Err(self.register_failed(live, e, None)),
                };
                live.unseen.retain(|n| n != &opener);
                // Its own still: a later epoch above it is no other process's.
                // ALLOC: one nonce an epoch the register holds, at most its bound.
                live.mine.push(opener);
                continue;
            }
            let config = CloseConfig {
                seal_timeout: self.config().seal_timeout,
            };
            if let Err(e) = close_epoch(ensembles, &self.link, &self.node, epoch, config) {
                live.register = None;
                return Err(OpenRefusal::NotClosed {
                    epoch,
                    // ALLOC: one error message, on a refusal only.
                    why: e.to_string(),
                });
            }
            bump(&self.counters.closed);
            read = ensembles
                .read()
                // ALLOC: one error message, on a refusal only.
                .map_err(|e| OpenRefusal::Register(e.to_string()))?;
        }
        live.register = None;
        Err(OpenRefusal::Register("epochs kept opening".into()))
    }

    /// Ends the log when `read` shows this process deposed: whether it is.
    pub(super) fn depose_if_found(&self, live: &mut Live, read: &EnsembleRead) -> bool {
        let Some(epoch) = self.deposed_by(live, read) else {
            return false;
        };
        // ALLOC: one reason string, when the log ends.
        live.terminal = Some(format!(
            "deposed: epoch {epoch} was opened by another process"
        ));
        self.counters.terminal.store(true, Ordering::Relaxed);
        true
    }

    /// An epoch above the first this process opened that another process
    /// of this node id opened, in any state.
    fn deposed_by(&self, live: &Live, read: &EnsembleRead) -> Option<u64> {
        let first = live.first_opened?;
        read.ensemble
            .epochs
            .iter()
            .find(|e| {
                e.epoch > first
                    && !live.mine.contains(&e.opener)
                    && !live.unseen.contains(&e.opener)
            })
            .map(|e| e.epoch)
    }

    /// Notes where each epoch this process ended was closed, by it or by a
    /// successor: `None` for one closed empty or pruned since.
    fn note_closed(&self, live: &mut Live, read: &EnsembleRead) {
        for epoch in std::mem::take(&mut live.ended) {
            let last = match read.epoch(epoch).map(|e| e.state) {
                Some(EnsembleState::Closed(last)) => last,
                // Still open cannot be: every open epoch was closed above.
                Some(EnsembleState::Open) => continue,
                None => None,
            };
            // ALLOC: one entry an epoch this process ended, until the committer takes it.
            live.closed.push((epoch, last));
        }
    }

    /// Whether this process opened, or may have opened, the epoch whose
    /// opener nonce is `nonce`: a takeover by this node of one of its own
    /// shards never closes such an epoch (D4). Waits for an open in
    /// progress (it holds the log's lock through the closes before it),
    /// which is what makes a nonce seen in the register already known here.
    #[must_use]
    pub fn wrote(&self, nonce: &[u8; 16]) -> bool {
        let live = self.live();
        live.mine.contains(nonce) || live.unseen.contains(nonce)
    }

    /// The epochs this process ended that are closed since, with their last
    /// entries: the committer stops tracking what it sent above them.
    #[must_use]
    pub fn take_closed(&self) -> Vec<(u64, Option<u64>)> {
        std::mem::take(&mut self.live().closed)
    }
}
