//! One append (docs/specs/ebs-quorum-writer W2, W6): the frame to the own
//! copy, runs to the peers from where each is, and the wait for a quorum.

use std::sync::{Arc, MutexGuard};
use std::time::{Duration, Instant};

use oss_quorum_log::{MAX_FRAME, QuorumReplica};

use super::plan::CatchUp;
use super::stats::bump;
use super::workers::{Job, SLOTS, Slot};
use super::{Appended, Live, QuorumConfig, QuorumLog};

/// The lowest of the own copy's and the best peer's synced entries: the
/// highest entry a write quorum holds.
fn lac(slots: &[Slot; SLOTS]) -> Option<u64> {
    let own = slots.first().and_then(|s| s.through)?;
    let peer = slots
        .iter()
        .skip(1)
        .filter(|s| !s.lost)
        .filter_map(|s| s.through)
        .max()?;
    Some(own.min(peer))
}

/// The confirmed entry a run starting at `first` may carry: below it.
fn lac_below(lac: Option<u64>, first: u64) -> Option<u64> {
    let top = first.checked_sub(1)?;
    lac.map(|l| l.min(top))
}

/// The trim a run may carry: never past its confirmed entry plus one.
fn trim_within(trim: u64, lac: Option<u64>) -> u64 {
    trim.min(lac.map_or(0, |l| l.saturating_add(1)))
}

/// One append's fixed parts.
struct Window<'a> {
    own: &'a Arc<QuorumReplica>,
    replicas: &'a [(String, [u8; 16]); SLOTS],
    epoch: u64,
    ordinal: u64,
    trim: u64,
    frame: Arc<[u8]>,
    config: QuorumConfig,
}

impl QuorumLog {
    /// Appends `frame` at `ordinal` of `epoch`, with the committer's trim
    /// point `trim`, and waits for its quorum until the ack timeout.
    pub fn append(&self, epoch: u64, ordinal: u64, trim: u64, frame: &[u8]) -> Appended {
        if frame.len() > MAX_FRAME {
            return Appended::TooLarge;
        }
        let config = self.config();
        let mut live = self.live();
        if let Some(why) = &live.terminal {
            return Appended::Unknown {
                end: true,
                reason: why.clone(),
            };
        }
        let (own, replicas, next) = match live.epoch.as_ref() {
            Some(e) if e.epoch == epoch => (e.own.upgrade(), e.replicas.clone(), e.next),
            _ => return self.end(&mut live, "append to an epoch not open".into()),
        };
        let Some(own) = own else {
            return self.end(&mut live, "the own replica was closed".into());
        };
        if ordinal != next {
            // ALLOC: one reason string, when an epoch ends.
            return self.end(&mut live, format!("append at {ordinal}, expected {next}"));
        }
        // The epoch's own copy must still be the node's replica: one
        // reopened since holds none of this epoch's entries.
        if !self
            .own
            .replica()
            .is_some_and(|now| Arc::ptr_eq(&now, &own))
        {
            return self.end(&mut live, "the own replica was reopened".into());
        }
        let deadline = Instant::now()
            .checked_add(config.ack_timeout)
            .unwrap_or_else(Instant::now);
        let shared = &self.workers.shared;
        let mut slots = shared.lock();
        while slots[0].busy {
            let (guard, in_time) = shared.wait_until(slots, deadline);
            slots = guard;
            if !in_time {
                // Nothing was sent: the ordinal stays free for this frame.
                return Appended::NotSent {
                    reason: "the own copy is still writing an earlier entry".into(),
                };
            }
        }
        if slots[0].through.map_or(0, |t| t.saturating_add(1)) != ordinal || slots[0].lost {
            drop(slots);
            return self.end(&mut live, "the own copy lacks an earlier entry".into());
        }
        let own_lac = lac_below(lac(&slots), ordinal);
        let mut own_job = self.job(&replicas, 0, slots[0].generation, epoch, ordinal);
        own_job.lac = own_lac;
        own_job.trim = trim_within(trim, own_lac);
        own_job.own = Some(Arc::clone(&own));
        own_job.bytes.extend_from_slice(frame);
        own_job.frames.push(0..frame.len());
        dispatch(&mut slots[0], own_job, Some(ordinal));
        // The own copy starts while the peers' runs are dispatched.
        shared.changed.notify_all();
        let window = Window {
            own: &own,
            replicas: &replicas,
            epoch,
            ordinal,
            trim,
            // ALLOC: one copy of the frame an append, shared by the peers' runs.
            frame: Arc::from(frame),
            config,
        };
        let mut skipped = false;
        // Runs are dispatched and answers read under one hold of the lock,
        // released only by the wait, so no answer goes unseen.
        loop {
            let own_ok = slots[0].through.is_some_and(|t| t >= ordinal);
            let peers_ok = slots
                .iter()
                .skip(1)
                .filter(|s| !s.lost && s.through.is_some_and(|t| t >= ordinal))
                .count();
            if own_ok && peers_ok > 0 {
                let now = Instant::now();
                if let Some(e) = live.epoch.as_mut() {
                    super::roll::note_behind(e, &slots, ordinal, now);
                }
                drop(slots);
                bump(&self.counters.landed);
                bump(if peers_ok > 1 {
                    &self.counters.acks_two
                } else {
                    &self.counters.acks_one
                });
                if let Some(e) = live.epoch.as_mut() {
                    e.next = ordinal.saturating_add(1);
                    e.unknown = 0;
                }
                live.backoff = Duration::ZERO;
                if self.maybe_roll(&mut live, &config, now) {
                    return Appended::Rolled;
                }
                return Appended::Landed;
            }
            if let Some(s) = slots.iter().find(|s| s.fenced) {
                let why = s.failure.clone().unwrap_or_default();
                drop(slots);
                // ALLOC: one reason string, when an epoch ends.
                return self.end(&mut live, format!("fenced: {why}"));
            }
            if !own_ok && (slots[0].refused.is_some() || slots[0].lost) {
                let why = slots[0].failure.clone().unwrap_or_default();
                drop(slots);
                // ALLOC: one reason string, when an epoch ends.
                return self.end(&mut live, format!("own copy refused: {why}"));
            }
            // Answers are read before any run goes out again: a dispatch
            // starts the slot's answer afresh.
            if Instant::now() < deadline {
                self.send_peers(&window, &mut slots, &mut skipped);
            }
            let now = Instant::now();
            let nothing_left =
                slots.iter().all(|s| !s.busy) && slots.iter().skip(1).all(|s| s.lost);
            if now >= deadline || nothing_left {
                break;
            }
            // Wake for an answer, or when a failed peer may be sent again.
            let retry = slots
                .iter()
                .skip(1)
                .filter(|s| !s.lost && !s.busy)
                .filter_map(|s| s.retry_at)
                .filter(|at| *at > now)
                .min();
            let wake = retry.map_or(deadline, |at| at.min(deadline));
            slots = shared.wait_until(slots, wake).0;
        }
        drop(slots);
        let why = shared
            .lock()
            .iter()
            .filter_map(|s| s.failure.clone())
            .next()
            .unwrap_or_else(|| "no peer answered in time".into());
        self.unknown(&mut live, config, ordinal, why)
    }

    /// Dispatches a run to every peer that counts, is free, lacks the
    /// window's entry and is not waiting out a failure. The run is read
    /// back from the own journal on the peer's thread.
    fn send_peers(
        &self,
        w: &Window<'_>,
        slots: &mut MutexGuard<'_, [Slot; SLOTS]>,
        skipped: &mut bool,
    ) {
        let now = Instant::now();
        let lac_now = lac(slots);
        let mut sent = false;
        for (i, s) in slots.iter_mut().enumerate().skip(1) {
            // A fenced slot ends the window before this runs; kept so a
            // fenced replica is never sent to whatever the caller does.
            if s.lost || s.fenced || s.through.is_some_and(|t| t >= w.ordinal) {
                continue;
            }
            if s.busy {
                if !*skipped {
                    bump(&self.counters.peers_skipped);
                }
                continue;
            }
            if s.retry_at.is_some_and(|at| at > now) {
                continue;
            }
            let from = s.through.map_or(0, |t| t.saturating_add(1));
            let mut job = self.job(w.replicas, i, s.generation, w.epoch, from);
            job.lac = lac_below(lac_now, from);
            job.trim = trim_within(w.trim, job.lac);
            job.catch_up = Some(CatchUp {
                own: Arc::clone(w.own),
                from,
                ordinal: w.ordinal,
                frame: Arc::clone(&w.frame),
                lag_entries: w.config.lag_entries,
            });
            dispatch(s, job, None);
            sent = true;
        }
        *skipped = true;
        if sent {
            self.workers.shared.changed.notify_all();
        }
    }

    fn job(
        &self,
        replicas: &[(String, [u8; 16]); SLOTS],
        slot: usize,
        generation: u64,
        epoch: u64,
        first: u64,
    ) -> Job {
        let (node, incarnation) = replicas
            .get(slot)
            .cloned()
            // ALLOC: an empty name, never filled.
            .unwrap_or_else(|| (String::new(), [0; 16]));
        Job {
            generation,
            node,
            own: None,
            writer: self.node.clone(),
            epoch,
            incarnation,
            start: 0,
            first,
            lac: None,
            trim: 0,
            // ALLOC: the run's bytes, at most MAX_RUN_BYTES.
            bytes: Vec::new(),
            // ALLOC: one range a frame, at most MAX_RUN_ENTRIES.
            frames: Vec::new(),
            catch_up: None,
        }
    }

    /// An append whose quorum is not known: pending at its ordinal, unless
    /// too many in a row end the epoch.
    fn unknown(
        &self,
        live: &mut Live,
        config: QuorumConfig,
        ordinal: u64,
        why: String,
    ) -> Appended {
        let Some(epoch) = live.epoch.as_mut() else {
            return self.end(live, why);
        };
        epoch.next = ordinal.saturating_add(1);
        epoch.unknown = epoch.unknown.saturating_add(1);
        let streak = epoch.unknown;
        if streak >= config.max_unknown.max(1) {
            // ALLOC: one reason string, when an epoch ends or a thread is named.
            return self.end(live, format!("{streak} unknown appends in a row: {why}"));
        }
        bump(&self.counters.unknown);
        Appended::Unknown {
            end: false,
            reason: why,
        }
    }

    /// Ends the open epoch, which the next open closes: for a caller that
    /// lost track of what it sent, such as a write that panicked.
    pub fn abandon(&self, why: &str) {
        let mut live = self.live();
        if live.epoch.is_some() {
            // ALLOC: one reason string, when an epoch ends.
            let _ = self.end(&mut live, why.to_owned());
        }
    }

    /// Ends the open epoch, if any: the next open closes it first, after
    /// the open backoff (docs/specs/ebs-quorum-takeover D5).
    fn end(&self, live: &mut Live, why: String) -> Appended {
        if let Some(epoch) = live.epoch.take() {
            // ALLOC: one number an ended epoch, until the next open closes it.
            live.ended.push(epoch.epoch);
            bump(&self.counters.ended);
            self.back_off(live, false);
        }
        Appended::Unknown {
            end: true,
            reason: why,
        }
    }
}

/// Marks a slot's run as out; `last` is its last entry when known now,
/// else the peer's thread notes it once the run is read.
fn dispatch(slot: &mut Slot, job: Job, last: Option<u64>) {
    slot.busy = true;
    slot.fenced = false;
    slot.refused = None;
    slot.retry_at = None;
    if let Some(last) = last {
        slot.sent = Some(slot.sent.map_or(last, |s| s.max(last)));
    }
    slot.job = Some(job);
}
