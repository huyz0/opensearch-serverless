//! Writing one window: the epoch, admissions, the blob, its outcome.

use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};
use std::time::Instant;

use oss_format::ShardBatch;
use oss_format::node_log_format::{encode, encode_quorum};

use super::backend::Backend;
use super::outcome::{Outcome, settle, track};
use super::timings::add_nanos;
use super::{CommitError, Flushing, NodeLogCommitter, Position};
use crate::log::quorum::{Appended, QuorumLog};
use crate::log::window::Window;
use crate::log::{HedgeOutcome, LogError};

impl NodeLogCommitter {
    /// Writes one window. Called with the lock released, by the one
    /// flusher, which owns the window meanwhile.
    pub(super) fn write(&self, head: &mut Flushing) {
        let window = &mut head.window;
        // The window's store requests are its writers', not the thread's
        // that drives it.
        let _scope = oss_blob::cost::enter_scope(window.scope());
        let opening = Instant::now();
        let opened = match &self.backend {
            Backend::S3 => self.open_epoch(),
            Backend::Quorum(log) => self.open_quorum_epoch(log),
        };
        add_nanos(&self.timings.epoch_nanos, opening.elapsed());
        let epoch = match opened {
            Ok(epoch) => epoch,
            Err(e) => {
                window.fail_all(&CommitError::Lease(e));
                return;
            }
        };
        let admitting = Instant::now();
        // A shard's first records in this epoch wait for a check that this
        // node still owns it; under one hold of the lock for the window.
        // ALLOC: one entry a (shard, term) new to the epoch, bounded by the window.
        let mut to_admit = Vec::new();
        {
            let inner = self.lock();
            if let Some(state) = inner.epochs.get(&epoch) {
                for ((shard, term), _) in &window.batches {
                    if !window.failures.contains_key(shard)
                        && state.admitted.get(shard) != Some(term)
                    {
                        to_admit.push((shard.clone(), *term));
                    }
                }
            }
        }
        self.timings.admission_checks.fetch_add(
            u64::try_from(to_admit.len()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
        for (shard, term) in to_admit {
            match self.admission.admit(&shard, term, epoch) {
                Ok(()) => {
                    if let Some(state) = self.lock().epochs.get_mut(&epoch) {
                        state.admitted.insert(shard, term);
                    }
                }
                Err(e) => {
                    window.failures.insert(shard, CommitError::Refused(e));
                }
            }
        }
        // ALLOC: one batch a (shard, term) in the window, borrowing its records.
        let batches: Vec<ShardBatch<'_>> = window
            .batches
            .iter()
            .filter(|((shard, _), _)| !window.failures.contains_key(shard))
            .map(|((shard, term), records)| ShardBatch {
                shard,
                term: *term,
                records,
            })
            // ALLOC: one batch a (shard, term) in the window, borrowing its records.
            .collect();
        add_nanos(&self.timings.admission_nanos, admitting.elapsed());
        if batches.is_empty() {
            return;
        }
        let quorum = self.backend.is_quorum();
        let state = {
            let mut inner = self.lock();
            match inner.epochs.get(&epoch) {
                Some(state) => Some((
                    state.next,
                    state.trim_point(),
                    // A quorum entry carries no running index.
                    if quorum {
                        // ALLOC: none: an empty vector.
                        Vec::new()
                    } else {
                        // ALLOC: the epoch's index, one entry a shard with unpublished records.
                        state
                            .unpublished
                            .iter()
                            .map(|(k, runs)| (k.clone(), runs.clone()))
                            .collect::<Vec<_>>()
                    },
                )),
                None => {
                    // The epoch's state is gone (nothing in the committer
                    // removes one it is writing): close it so the next
                    // window opens a new one, not this again.
                    inner.current = None;
                    None
                }
            }
        };
        let Some((ordinal, trim_point, prior)) = state else {
            drop(batches);
            window.fail_all(&CommitError::Lost);
            return;
        };
        let encoded = match if quorum {
            encode_quorum(self.store.node_id(), epoch, ordinal, trim_point, &batches)
        } else {
            encode(
                self.store.node_id(),
                epoch,
                ordinal,
                trim_point,
                &batches,
                &prior,
            )
        } {
            Ok(encoded) => encoded,
            Err(e) => {
                // Nothing was written, so the epoch is still good.
                let failure = CommitError::Encode(e);
                drop(batches);
                window.fail_all(&failure);
                return;
            }
        };
        let landed_records: u64 = batches
            .iter()
            .map(|b| u64::try_from(b.records.len()).unwrap_or(u64::MAX))
            .fold(0, u64::saturating_add);
        // ALLOC: the shards the blob carried, for the index below.
        let shards: Vec<_> = batches.iter().map(|b| b.shard.clone()).collect();
        drop(batches);
        let mut rolled = false;
        let len = u64::try_from(encoded.bytes.len()).unwrap_or(u64::MAX);
        let (outcome, failure) = match &self.backend {
            Backend::S3 => self.append_s3(epoch, ordinal, encoded.bytes),
            Backend::Quorum(log) => {
                let appended = self.append_quorum(log, epoch, ordinal, trim_point, &encoded.bytes);
                rolled = matches!(appended, Appended::Rolled);
                match appended {
                    Appended::Landed | Appended::Rolled => (Some(Outcome::Landed), None),
                    Appended::Unknown { end, reason } => (
                        Some(Outcome::Unknown { end }),
                        Some(CommitError::Quorum(reason)),
                    ),
                    // Nothing was sent: the slot stays free for the next window.
                    Appended::TooLarge => (
                        None,
                        // ALLOC: error path; one message.
                        Some(CommitError::Quorum(
                            "the entry is past the replica bound".into(),
                        )),
                    ),
                    Appended::NotSent { reason } => (None, Some(CommitError::Quorum(reason))),
                }
            }
        };
        // The window's fate follows the outcome alone: only a landed one is
        // reported landed.
        if let Some(outcome) = outcome {
            let mut inner = self.lock();
            settle(&mut inner, epoch, ordinal, shards, outcome);
            if outcome != Outcome::NotLanded
                && let Some(state) = inner.epochs.get_mut(&epoch)
            {
                let trim = state.trim_point();
                state.span.note(ordinal, len, trim);
            }
            if rolled {
                // Landed, and the log rolled the epoch after it: the next
                // window opens the new one.
                if let Some(state) = inner.epochs.get_mut(&epoch) {
                    state.writing = false;
                }
                if inner.current == Some(epoch) {
                    inner.current = None;
                }
            }
        }
        match failure {
            None if outcome == Some(Outcome::Landed) => {
                head.landed = Some(Position { epoch, ordinal });
                self.blobs.fetch_add(1, Ordering::Relaxed);
                self.records.fetch_add(landed_records, Ordering::Relaxed);
            }
            None => head.window.fail_all(&CommitError::Lost),
            Some(failure) => head.window.fail_all(&failure),
        }
    }

    /// One append to the quorum log, timed as a PUT when something was
    /// sent.
    fn append_quorum(
        &self,
        log: &QuorumLog,
        epoch: u64,
        ordinal: u64,
        trim_point: u64,
        bytes: &[u8],
    ) -> Appended {
        let sending = Instant::now();
        let appended = log.append(epoch, ordinal, trim_point, bytes);
        if !matches!(appended, Appended::TooLarge | Appended::NotSent { .. }) {
            add_nanos(&self.timings.put_nanos, sending.elapsed());
            self.timings.puts.fetch_add(1, Ordering::Relaxed);
        }
        appended
    }

    /// One PUT of the window's blob to the S3 log, hedged: its outcome, and
    /// the window's failure when it did not land.
    fn append_s3(
        &self,
        epoch: u64,
        ordinal: u64,
        bytes: Vec<u8>,
    ) -> (Option<Outcome>, Option<CommitError>) {
        let blob: Arc<[u8]> = Arc::from(bytes);
        let len = u64::try_from(blob.len()).unwrap_or(u64::MAX);
        let spawn = self
            .hedge_spawn
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let putting = Instant::now();
        let appended = self.store.append_hedged(
            epoch,
            ordinal,
            &blob,
            self.hedge_delay.delay(len),
            spawn.as_deref(),
        );
        match appended {
            Ok(HedgeOutcome::None) => {}
            Ok(outcome) => {
                self.hedges.fetch_add(1, Ordering::Relaxed);
                if outcome == HedgeOutcome::Won {
                    self.hedges_won.fetch_add(1, Ordering::Relaxed);
                }
            }
            Err(_) => {}
        }
        let took = putting.elapsed();
        add_nanos(&self.timings.put_nanos, took);
        self.timings.puts.fetch_add(1, Ordering::Relaxed);
        if appended.is_ok() {
            self.hedge_delay.note_took(took, len);
        }
        match appended {
            Ok(_) => (Some(Outcome::Landed), None),
            // A fence in the slot: the blob did not land, and the epoch is
            // closed to this writer.
            Err(LogError::Taken) => (
                Some(Outcome::NotLanded),
                Some(CommitError::Fenced { epoch, ordinal }),
            ),
            // Any other failure may have landed it, and leaves a slot this
            // writer cannot reason about.
            Err(e) => (
                Some(Outcome::Unknown { end: true }),
                Some(CommitError::Store(e)),
            ),
        }
    }

    /// The epoch being written, recording a new one in the lease first if
    /// there is none.
    fn open_epoch(&self) -> Result<u64, super::Refusal> {
        let (epoch, recorded) = {
            let mut inner = self.lock();
            if let Some(current) = inner.current {
                return Ok(current);
            }
            let epoch = inner.next_epoch;
            // Named by positions() from here, so a renewal that writes the
            // lease meanwhile cannot drop it.
            inner.opening = Some(epoch);
            (epoch, Self::positions_locked(&inner))
        };
        let recorded_ok = self.lease.record(&recorded);
        let mut inner = self.lock();
        inner.opening = None;
        recorded_ok?;
        inner.next_epoch = epoch.saturating_add(1);
        inner
            .epochs
            .insert(epoch, crate::log::epochs::EpochState::default());
        inner.current = Some(epoch);
        self.timings.epochs_opened.fetch_add(1, Ordering::Relaxed);
        Ok(epoch)
    }

    /// Ends the epoch a write panicked in, whose blob may have landed: the
    /// window's shards count as unpublished at the slot it was aimed at,
    /// and the next window opens a new epoch.
    pub(super) fn abandon(&self, window: &Window) {
        let mut inner = self.lock();
        inner.opening = None;
        let Some(epoch) = inner.current.take() else {
            return;
        };
        if let Backend::Quorum(log) = &self.backend {
            // The log's epoch is still open at a slot this writer can no
            // longer reason about: end it, and with it the log, as any
            // ended epoch does.
            log.abandon("a write panicked");
        }
        if let Some(state) = inner.epochs.get_mut(&epoch) {
            state.writing = false;
            let ordinal = state.next;
            track(
                state,
                window.batches.iter().map(|((shard, _), _)| shard.clone()),
                ordinal,
            );
        }
    }
}
