//! A draining holder's evacuation (docs/specs/ebs-drain, part 3b): before
//! the node may stop, every shard it holds gets the rule's copies on other
//! nodes, counted without it, and only then are its pins let go.
//!
//! [`Evacuation::run`] waits out a barrier (no confirmation of this node's
//! in flight, the last one older than any writer's copy deadline, so no
//! gate still counts it), then walks the held shards: for each, the commit
//! its register names now and every set this node keeps at or above that
//! generation are asked of other holders; once enough, the register is
//! read again, and only when it has not moved are the shard's pins
//! released. The walk repeats until nothing is held, then the holdings
//! record is reconciled once. The seams ([`Held`], [`Quiet`], [`Commits`],
//! [`Record`]) let it run over fakes; the node wires real ones.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use oss_cluster::copies::WriterCopy;
use oss_transport::actions::copy_confirm::CopyFile;
use oss_writer::publish::GateVerdict;

use crate::copy_gate::CopyGates;

mod seams;
#[cfg(test)]
pub(crate) mod tests;
mod wiring;

pub use seams::{Commits, DrainStatus, Held, Look, Phase, Quiet, Record, Waiting};
pub use wiring::{DrainCommits, HoldingsRecord};

/// The room left for a writer's swap after the last confirmation its gate
/// may count.
pub const SWAP_ROOM: Duration = Duration::from_secs(15);

/// How long after this node's last confirmation a writer may still count
/// it and swap: the longest a writer waits for a holder
/// ([`crate::copy_gate::CAP`]) and [`SWAP_ROOM`]
/// (docs/specs/ebs-confirm-timeout).
pub const BARRIER: Duration = Duration::from_secs(75);

// A shed shard was answered longer ago than the barrier waits.
const _: () =
    assert!(crate::copies_setting::MIN_SHED_IDLE_MILLIS.unsigned_abs() >= BARRIER.as_secs() * 1000);

const _: () = assert!(
    crate::copy_gate::CAP.as_millis() + SWAP_ROOM.as_millis() <= BARRIER.as_millis(),
    "a drain must wait out every count a writer may still make"
);

/// The longest one wait between barrier checks.
pub const POLL: Duration = Duration::from_secs(1);

/// The first wait after a walk that released nothing; it doubles up to
/// [`WAIT_MOST`].
pub const WAIT_FIRST: Duration = Duration::from_secs(1);

/// The longest wait between walks.
pub const WAIT_MOST: Duration = Duration::from_secs(30);

/// How many times one shard's register may move under its asks in one
/// walk before it waits for the next.
pub const MOVES: usize = 4;

/// The drain's settings.
#[derive(Clone, Copy, Debug)]
pub struct DrainConfig {
    /// Shards asked about at once.
    pub shards: usize,
    /// The longest one commit's asks may take.
    pub budget: Duration,
    /// Whether the object store keeps every commit (the hybrid mode): then
    /// it counts as one copy, else holders alone make the rule.
    pub regional: bool,
}

/// One node's drain.
pub struct Evacuation {
    held: Arc<dyn Held>,
    quiet: Arc<dyn Quiet>,
    commits: Arc<dyn Commits>,
    record: Arc<dyn Record>,
    gates: Arc<CopyGates>,
    config: DrainConfig,
    status: Mutex<DrainStatus>,
    stopped: AtomicBool,
    /// Set by the first [`Self::start`].
    started: AtomicBool,
    /// Where each walk reads its shards at once, when set; else the
    /// config's.
    shards_from: std::sync::OnceLock<Box<dyn Fn() -> usize + Send + Sync>>,
    /// Every shard let go, for the record at the end.
    released: Mutex<Vec<String>>,
    /// Woken by [`Self::stop`] when the drain sleeps on the thread.
    woken: Condvar,
    sleep: Option<Box<dyn Fn(Duration) + Send + Sync>>,
    clock: Box<dyn Fn() -> i64 + Send + Sync>,
}

/// The seams a drain runs over.
pub struct Seams {
    /// The held shards.
    pub held: Arc<dyn Held>,
    /// This node's confirmations.
    pub quiet: Arc<dyn Quiet>,
    /// The held shards' indices.
    pub commits: Arc<dyn Commits>,
    /// The holdings record.
    pub record: Arc<dyn Record>,
    /// Asks other holders; its node is this one.
    pub gates: Arc<CopyGates>,
}

impl Evacuation {
    /// A drain over `seams`, sleeping on the thread (woken by
    /// [`Self::stop`]) and on the wall clock.
    #[must_use]
    pub fn new(seams: Seams, config: DrainConfig) -> Arc<Self> {
        Self::build(
            seams,
            config,
            None,
            Box::new(oss_cluster::placement::now_millis),
        )
    }

    /// [`Self::new`] with its own `sleep` and `clock` (epoch milliseconds).
    #[must_use]
    pub fn with_time(
        seams: Seams,
        config: DrainConfig,
        sleep: Box<dyn Fn(Duration) + Send + Sync>,
        clock: Box<dyn Fn() -> i64 + Send + Sync>,
    ) -> Arc<Self> {
        Self::build(seams, config, Some(sleep), clock)
    }

    fn build(
        seams: Seams,
        config: DrainConfig,
        sleep: Option<Box<dyn Fn(Duration) + Send + Sync>>,
        clock: Box<dyn Fn() -> i64 + Send + Sync>,
    ) -> Arc<Self> {
        // ALLOC: once a drain.
        Arc::new(Self {
            held: seams.held,
            quiet: seams.quiet,
            commits: seams.commits,
            record: seams.record,
            gates: seams.gates,
            config: DrainConfig {
                shards: config.shards.max(1),
                ..config
            },
            status: Mutex::default(),
            stopped: AtomicBool::new(false),
            started: AtomicBool::new(false),
            shards_from: std::sync::OnceLock::new(),
            released: Mutex::default(),
            woken: Condvar::new(),
            sleep,
            clock,
        })
    }

    /// The drain's progress now.
    #[must_use]
    pub fn status(&self) -> DrainStatus {
        self.state().clone()
    }

    /// Reads the shards a walk asks about at once from `from` at each walk
    /// (at least 1); false when a source was set already.
    pub fn set_shards_source(&self, from: Box<dyn Fn() -> usize + Send + Sync>) -> bool {
        self.shards_from.set(from).is_ok()
    }

    /// The shards a walk asks about at once now.
    fn shards(&self) -> usize {
        self.shards_from
            .get()
            .map_or(self.config.shards, |from| from())
            .max(1)
    }

    /// Runs the drain on a thread of its own, once: whether this call
    /// started it (false when an earlier one did).
    ///
    /// # Errors
    ///
    /// The thread cannot start; a later call tries again.
    pub fn start(self: &Arc<Self>) -> std::io::Result<bool> {
        if self.started.swap(true, Ordering::AcqRel) {
            return Ok(false);
        }
        let drain = Arc::clone(self);
        match std::thread::Builder::new()
            .name("ebs-drain".to_owned())
            .spawn(move || drain.run())
        {
            Ok(_) => Ok(true),
            Err(e) => {
                self.started.store(false, Ordering::Release);
                Err(e)
            }
        }
    }

    /// Stops the drain at its next step, waking it if it sleeps.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        let _state = self.state();
        self.woken.notify_all();
    }

    /// Sleeps `wait`, or until stopped.
    fn pause(&self, wait: Duration) {
        if let Some(sleep) = &self.sleep {
            sleep(wait);
            return;
        }
        let state = self.state();
        if !self.stopped.load(Ordering::Acquire) {
            let _ = self.woken.wait_timeout(state, wait);
        }
    }

    fn state(&self) -> MutexGuard<'_, DrainStatus> {
        self.status.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set_phase(&self, phase: Phase) {
        self.state().phase = phase;
    }

    fn stopping(&self) -> bool {
        if self.stopped.load(Ordering::Acquire) {
            self.set_phase(Phase::Stopped);
            return true;
        }
        false
    }

    /// Runs the drain to its end: drained, or stopped.
    pub fn run(&self) {
        {
            let mut state = self.state();
            state.phase = Phase::Barrier;
            state.started_at = (self.clock)();
        }
        if !self.barrier() {
            return;
        }
        let mut wait = WAIT_FIRST;
        loop {
            if self.stopping() {
                return;
            }
            let held = self.held.held_shards();
            let released = if held.is_empty() {
                {
                    let mut state = self.state();
                    state.phase = Phase::Reconciling;
                    state.held = 0;
                    state.waiting.clear();
                }
                let released = self
                    .released
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    // ALLOC: the names let go, at most the shards held, once
                    // a reconcile.
                    .clone();
                if self.record.reconcile(&released) {
                    self.set_phase(Phase::Drained);
                    return;
                }
                0
            } else {
                self.set_phase(Phase::Evacuating);
                self.walk(&held)
            };
            if released > 0 {
                wait = WAIT_FIRST;
            } else if !self.stopping() {
                self.pause(wait);
                wait = wait.saturating_mul(2).min(WAIT_MOST);
            }
        }
    }

    /// Waits until no confirmation is in flight and the last is older than
    /// [`BARRIER`]; false when stopped first.
    fn barrier(&self) -> bool {
        loop {
            if self.stopping() {
                return false;
            }
            match self.quiet.quiet_for() {
                Some(quiet) if quiet >= BARRIER => return true,
                Some(quiet) => self.pause(BARRIER.saturating_sub(quiet).min(POLL)),
                None => self.pause(POLL),
            }
        }
    }

    /// One walk over `held`, a few shards at once; how many it let go.
    fn walk(&self, held: &[(String, Option<Arc<str>>)]) -> u64 {
        let mut released = 0u64;
        // ALLOC: one entry a reason, at most six.
        let mut waiting: BTreeMap<Waiting, usize> = BTreeMap::new();
        for batch in held.chunks(self.shards()) {
            if self.stopped.load(Ordering::Acquire) {
                break;
            }
            for outcome in self.batch(batch) {
                match outcome {
                    Ok(()) => released = released.saturating_add(1),
                    Err(reason) => {
                        let n = waiting.entry(reason).or_default();
                        *n = n.saturating_add(1);
                    }
                }
            }
        }
        let now = (self.clock)();
        let mut state = self.state();
        state.held = held.len();
        state.released = state.released.saturating_add(released);
        state.waiting = waiting;
        if released > 0 {
            state.last_progress_at = now;
        }
        released
    }

    /// Evacuates the shards of `batch` at once, each on its own scoped
    /// thread (one shard too, so a panic stays in its thread); a thread
    /// that cannot start or panics waits as an error.
    fn batch(&self, batch: &[(String, Option<Arc<str>>)]) -> Vec<Result<(), Waiting>> {
        std::thread::scope(|scope| {
            let started: Vec<_> = batch
                .iter()
                .map(|(shard, index)| {
                    std::thread::Builder::new()
                        .name("ebs-drain".to_owned())
                        .spawn_scoped(scope, move || self.evacuate(shard, index.as_deref()))
                })
                // ALLOC: one handle a shard of the batch, at most `shards`.
                .collect();
            started
                .into_iter()
                .map(|spawned| {
                    spawned
                        .ok()
                        .and_then(|h| h.join().ok())
                        .unwrap_or(Err(Waiting::Error))
                })
                // ALLOC: one outcome a shard of the batch.
                .collect()
        })
    }

    /// Lets `shard` go and remembers it for the record.
    fn release(&self, shard: &str) {
        self.held.release_held(shard);
        self.released
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            // ALLOC: one name a shard let go, at most the shards held.
            .push(shard.to_owned());
    }

    /// Has other holders keep `shard` and lets it go: `Ok` once released.
    fn evacuate(&self, shard: &str, index: Option<&str>) -> Result<(), Waiting> {
        let index = index.ok_or(Waiting::UnknownIndex)?;
        let (uuid, number) = split_shard(shard).ok_or(Waiting::Error)?;
        let gate = self.gates.for_shard(index, uuid, number);
        let writer = if self.config.regional {
            WriterCopy::Regional
        } else {
            WriterCopy::Absent
        };
        let mut look = self.commits.look(index, uuid, number);
        for _ in 0..MOVES {
            let (term, generation, files) = match look {
                Look::Gone => {
                    self.release(shard);
                    return Ok(());
                }
                Look::Wait(reason) => return Err(reason),
                Look::Commit {
                    term,
                    generation,
                    files,
                } => (term, generation, files),
            };
            let mut stale = false;
            for (key, files) in self.to_keep(shard, (term, generation), &files) {
                if self.stopped.load(Ordering::Acquire) {
                    return Err(Waiting::Error);
                }
                match gate.keep(writer, key, &files, self.config.budget) {
                    GateVerdict::Enough => {}
                    GateVerdict::Stale => {
                        stale = true;
                        break;
                    }
                    GateVerdict::Short => return Err(Waiting::Fleet),
                }
            }
            let again = self.commits.look(index, uuid, number);
            let moved = !matches!(
                &again,
                Look::Commit { term: t, generation: g, .. } if (*t, *g) == (term, generation)
            );
            if stale && !moved {
                return Err(Waiting::Stale);
            }
            if !stale && !moved {
                // A confirmation that came after the barrier may count
                // this node for a commit nobody else holds yet.
                if self.quiet.quiet_for().is_none_or(|q| q < BARRIER) {
                    return Err(Waiting::Confirming);
                }
                self.release(shard);
                return Ok(());
            }
            look = again;
        }
        Err(Waiting::Moving)
    }
}

impl Evacuation {
    /// What other holders must keep of `shard` before it goes: the
    /// published commit at `key` with `files`, then every set this node
    /// keeps at or above its generation, in generation order (commits a
    /// writer may still publish counting this node). A set kept at `key`
    /// itself is a writer's next commit over that generation: its extents
    /// join the published ones in one whole list.
    fn to_keep(&self, shard: &str, key: (u64, u64), files: &Arc<[CopyFile]>) -> Vec<Kept> {
        let mut published = Arc::clone(files);
        // ALLOC: at most the shard's kept sets and the published commit.
        let mut above = Vec::new();
        for (kept, extents) in self.held.sets_from(shard, key.1) {
            let at = (kept.term, kept.generation);
            if at == key {
                // ALLOC: the two lists' extents, once a drain of the shard.
                let mut union: Vec<CopyFile> =
                    published.iter().chain(extents.iter()).cloned().collect();
                union.sort_unstable();
                union.dedup();
                published = union.into();
            } else {
                above.push((at, extents));
            }
        }
        above.insert(0, (key, published));
        above
    }
}

/// A set other holders must keep: its (term, generation) and extents.
type Kept = ((u64, u64), Arc<[CopyFile]>);

/// A held shard's uuid and number, from `<uuid>/<n>`.
fn split_shard(shard: &str) -> Option<(&str, u32)> {
    let (uuid, number) = shard.rsplit_once('/')?;
    Some((uuid, number.parse().ok()?)).filter(|(uuid, _)| !uuid.is_empty())
}
