//! One thread a replica of the fragment (the writer's own copy first):
//! each carries at most one run at a time, so a replica never sees two
//! calls from this writer at once, and a slow or silent one holds up only
//! its own thread (docs/specs/ebs-quorum-writer W6).
//!
//! A slot keeps what its replica is known to hold. An answer that comes
//! after the window stopped waiting still counts: it moves the slot's
//! `through`, which the next window's run starts from. A slot reset for a
//! new epoch ignores answers to runs sent before.

use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use oss_quorum_log::{QuorumReplica, Refusal, Run, RunAnswer};

use super::plan::{CatchUp, Planned, plan};
use super::{LogPeer, PeerError};

/// The replicas of a fragment: the writer's own copy, then two peers.
pub(super) const SLOTS: usize = 3;

/// How long a replica whose call failed waits before it is sent to again.
pub(super) const RETRY_AFTER_FAILURE: Duration = Duration::from_millis(20);

/// One run to send.
pub(super) struct Job {
    /// The slot generation it was sent under.
    pub(super) generation: u64,
    /// The replica's node.
    pub(super) node: String,
    /// The writer's own replica, for slot 0.
    pub(super) own: Option<Arc<QuorumReplica>>,
    pub(super) writer: String,
    pub(super) epoch: u64,
    pub(super) incarnation: [u8; 16],
    pub(super) start: u64,
    pub(super) first: u64,
    pub(super) lac: Option<u64>,
    pub(super) trim: u64,
    /// The frames' bytes, back to back.
    pub(super) bytes: Vec<u8>,
    /// Each frame's range in `bytes`, in ordinal order from `first`.
    pub(super) frames: Vec<Range<usize>>,
    /// For a peer: the run is read from the own journal on its thread
    /// and fills `bytes` and `frames`.
    pub(super) catch_up: Option<CatchUp>,
}

/// What a slot knows of its replica.
#[derive(Default)]
pub(super) struct Slot {
    pub(super) generation: u64,
    /// A run is out.
    pub(super) busy: bool,
    /// The highest ordinal the replica answered held and synced.
    pub(super) through: Option<u64>,
    /// The highest ordinal sent to it.
    pub(super) sent: Option<u64>,
    /// It no longer counts in this fragment.
    pub(super) lost: bool,
    /// It answered `Fenced` or `Mismatch` since the last run was sent.
    pub(super) fenced: bool,
    /// It refused something that ends the epoch if it is the own copy.
    pub(super) refused: Option<Refusal>,
    /// The last failure, for the window's reason.
    pub(super) failure: Option<String>,
    /// A failed or unreadable run is not sent again before this.
    pub(super) retry_at: Option<Instant>,
    pub(super) job: Option<Job>,
}

pub(super) struct Shared {
    pub(super) slots: Mutex<[Slot; SLOTS]>,
    pub(super) changed: Condvar,
    stop: Mutex<bool>,
    /// Replicas an answer or a read took out of the fragment.
    pub(super) lost: AtomicU64,
    /// Entries sent again to a peer that lacked them.
    pub(super) resent: AtomicU64,
}

impl Shared {
    pub(super) fn lock(&self) -> MutexGuard<'_, [Slot; SLOTS]> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits for a change until `deadline`; false once it passed.
    pub(super) fn wait_until<'a>(
        &self,
        guard: MutexGuard<'a, [Slot; SLOTS]>,
        deadline: Instant,
    ) -> (MutexGuard<'a, [Slot; SLOTS]>, bool) {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            return (guard, false);
        };
        let (guard, _) = self
            .changed
            .wait_timeout(guard, left)
            .unwrap_or_else(PoisonError::into_inner);
        (guard, Instant::now() < deadline)
    }
}

/// The threads and their slots.
pub(super) struct Workers {
    pub(super) shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

impl Workers {
    /// Starts one thread a slot, named `quorum-log-<slot>`.
    pub(super) fn start(link: Arc<dyn LogPeer>) -> Self {
        let shared = Arc::new(Shared {
            slots: Mutex::new(Default::default()),
            changed: Condvar::new(),
            stop: Mutex::new(false),
            lost: AtomicU64::new(0),
            resent: AtomicU64::new(0),
        });
        // ALLOC: one handle a slot, three.
        let mut threads = Vec::with_capacity(SLOTS);
        for slot in 0..SLOTS {
            let (shared, link) = (Arc::clone(&shared), Arc::clone(&link));
            if let Ok(handle) = std::thread::Builder::new()
                // ALLOC: one reason string, when an epoch ends or a thread is named.
                .name(format!("quorum-log-{slot}"))
                .spawn(move || serve(&shared, link.as_ref(), slot))
            {
                threads.push(handle);
            }
        }
        Self { shared, threads }
    }

    /// Whether every slot has its thread.
    pub(super) fn running(&self) -> bool {
        self.threads.len() == SLOTS
    }

    /// Forgets every slot's replica, for a new fragment: answers to runs
    /// already out are ignored.
    pub(super) fn reset(&self) {
        let mut slots = self.shared.lock();
        for slot in slots.iter_mut() {
            let generation = slot.generation.wrapping_add(1);
            // A run a thread took is still out; one not yet taken is
            // dropped with the slot.
            let busy = slot.busy && slot.job.is_none();
            *slot = Slot {
                generation,
                busy,
                ..Slot::default()
            };
        }
    }
}

impl Drop for Workers {
    fn drop(&mut self) {
        // Under the slots' lock, so a thread between its check and its wait
        // cannot miss the wake.
        let slots = self.shared.lock();
        *self
            .shared
            .stop
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = true;
        drop(slots);
        self.shared.changed.notify_all();
        for handle in self.threads.drain(..) {
            let _ = handle.join();
        }
    }
}

fn stopped(shared: &Shared) -> bool {
    *shared.stop.lock().unwrap_or_else(PoisonError::into_inner)
}

fn serve(shared: &Shared, link: &dyn LogPeer, index: usize) {
    loop {
        let job = {
            let mut slots = shared.lock();
            loop {
                if stopped(shared) {
                    return;
                }
                if let Some(job) = slots.get_mut(index).and_then(|s| s.job.take()) {
                    break job;
                }
                slots = shared
                    .changed
                    .wait(slots)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        let Some(job) = read_run(shared, index, job) else {
            shared.changed.notify_all();
            continue;
        };
        let answer = call(link, &job);
        let mut slots = shared.lock();
        if let Some(slot) = slots.get_mut(index) {
            slot.busy = false;
            if slot.generation == job.generation {
                let was_lost = slot.lost;
                apply(slot, answer);
                if slot.lost && !was_lost {
                    shared.lost.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        drop(slots);
        shared.changed.notify_all();
    }
}

/// Reads a peer's run, if it is one, and notes what was sent; `None` when
/// nothing is to be sent (the slot is then free again).
fn read_run(shared: &Shared, index: usize, mut job: Job) -> Option<Job> {
    let Some(catch_up) = job.catch_up.take() else {
        return Some(job);
    };
    let planned = plan(&job.writer, job.epoch, &catch_up);
    let mut slots = shared.lock();
    let slot = slots.get_mut(index)?;
    let current = slot.generation == job.generation;
    match planned {
        Planned::Run(run) if current => {
            slot.sent = Some(slot.sent.map_or(run.last, |s| s.max(run.last)));
            shared.resent.fetch_add(run.resent, Ordering::Relaxed);
            job.bytes = run.bytes;
            job.frames = run.frames;
            return Some(job);
        }
        Planned::Trimmed if current && !slot.lost => {
            slot.lost = true;
            shared.lost.fetch_add(1, Ordering::Relaxed);
        }
        Planned::Later if current => {
            slot.retry_at = Instant::now().checked_add(RETRY_AFTER_FAILURE);
        }
        _ => {}
    }
    slot.busy = false;
    None
}

fn call(link: &dyn LogPeer, job: &Job) -> Result<RunAnswer, PeerError> {
    // ALLOC: one slice a frame of the run, at most MAX_RUN_ENTRIES.
    let frames: Vec<&[u8]> = job
        .frames
        .iter()
        .map(|r| job.bytes.get(r.clone()).unwrap_or(&[]))
        // ALLOC: bounded by the fragment or the live candidates.
        .collect();
    let run = Run {
        writer: &job.writer,
        epoch: job.epoch,
        incarnation: job.incarnation,
        start: job.start,
        first: job.first,
        lac: job.lac,
        trim: job.trim,
        frames: &frames,
    };
    match &job.own {
        Some(own) => Ok(own.append_run(&run)),
        None => link.append_run(&job.node, &run),
    }
}

/// What one answer tells of the replica.
fn apply(slot: &mut Slot, answer: Result<RunAnswer, PeerError>) {
    let answer = match answer {
        Ok(answer) => answer,
        Err(e) => {
            // Transient: the replica keeps its place and is sent to again.
            // ALLOC: one error message, on a refusal only.
            slot.failure = Some(e.to_string());
            slot.retry_at = Instant::now().checked_add(RETRY_AFTER_FAILURE);
            return;
        }
    };
    if let Some(through) = answer.through {
        slot.through = Some(slot.through.map_or(through, |t| t.max(through)));
    }
    let Some(refusal) = answer.refusal else {
        return;
    };
    // ALLOC: one error message, on a refusal only.
    slot.failure = Some(refusal.to_string());
    match &refusal {
        Refusal::Fenced { .. } | Refusal::Mismatch => slot.fenced = true,
        Refusal::Gap { last: Some(last) } => {
            // It holds up to `last`: never past what was sent to it. This
            // reads `last` as a prefix: every epoch starts at ordinal 0 and
            // runs are sent without holes, so a replica holding `last`
            // holds everything below it.
            let held = slot.sent.map_or(*last, |sent| (*last).min(sent));
            slot.through = Some(held);
        }
        Refusal::Full | Refusal::Broken => {
            slot.retry_at = Instant::now().checked_add(RETRY_AFTER_FAILURE);
        }
        _ => slot.lost = true,
    }
    slot.refused = Some(refusal);
}
