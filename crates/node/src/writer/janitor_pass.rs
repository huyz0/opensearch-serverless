//! The janitor's pass over the shards a writer holds, and the follower
//! shards a follow step landed on here.
//!
//! A pass sweeps the held shards that need it, once, over one snapshot of
//! the live points in time. The shell's reconciler sweeps every shard on
//! every pass; here a shard is swept only when it published a commit the
//! last sweep did not see, or when a blob of it is still being watched for
//! the second sighting, so a held shard nothing happens to makes no request.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_blob::BlobStore;
use oss_format::ShardRef;
use oss_janitor::gc::{Collector, Config, Memory, Outcome, PointInTimePins, SnapshotPins};
use oss_janitor::orphans::{IndexPins, SnapshotSource};
use oss_mem::{MemoryBudget, Pool};
use oss_meta::PointInTimeStore;

use super::WriterRole;
use crate::meta_registers::MetaRegisters;

/// A shard this node holds: its index's name and uuid, its number, and the
/// commit it last published.
#[derive(Debug, Clone)]
pub struct HeldShard {
    /// The index's name.
    pub name: String,
    /// The index's uuid.
    pub uuid: String,
    /// The shard number.
    pub shard: u32,
    /// The commit manifest the shard last published, if it has; for a
    /// follower shard, a token of the step that last landed. A pass compares
    /// it only with what it saw of the same shard.
    pub newest: Option<Arc<[u8]>>,
}

/// What one pass did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct JanitorReport {
    /// Shards swept.
    pub swept: usize,
    /// Blobs deleted.
    pub deleted: usize,
    /// Blobs a dry run would have deleted.
    pub would_delete: usize,
    /// Shards whose sweep deleted nothing because a pin could not say what
    /// it holds.
    pub pinned: usize,
    /// Sweeps that failed, as `[index][shard]` and the reason; each shard is
    /// swept again at the next pass.
    pub failed: Vec<String>,
    /// The pass had no memory for its buffer, or could not read the points
    /// in time, and swept nothing.
    pub skipped: Option<String>,
}

/// What bounds a pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PassLimits {
    /// The buffer a pass reserves: it must hold the largest point in time
    /// and the largest manifest.
    pub buffer_bytes: usize,
    /// The most points in time that may be live for a pass to run.
    pub max_views: usize,
}

/// A shard a snapshot holds: the commit it was seen at and when.
type Held = (Arc<[u8]>, i64);

/// A pin snapshot kept across passes, and its number.
struct Cached {
    /// The snapshot's sequence number: a blob first seen under it is
    /// deleted only under a later one.
    seq: u64,
    /// When its reads began, on the monotonic clock.
    taken: Instant,
    views: PointInTimePins,
    snapshotted: IndexPins,
}

/// What the pass remembers between runs.
struct State {
    /// The sequence number of the last pin snapshot taken.
    last_seq: u64,
    /// The pin snapshot a later pass may reuse, while the setting allows.
    cached: Option<Cached>,
    memory: Memory,
    // The commit each shard was last swept at, by uuid and number.
    swept: HashMap<(String, u32), Arc<[u8]>>,
    // Shards a snapshot held whole: the commit and when it was seen so. A
    // snapshot is long-lived, so such a shard is looked at again only after
    // `relist_after_millis`, not on every pass.
    held: HashMap<(String, u32), Held>,
    // Shards held here whose incarnation the last fresh pin read found a
    // snapshot naming: one a later read finds let go is swept again, since
    // the snapshot may have left compact blobs with no new commit.
    named: HashSet<(String, u32)>,
}

/// Runs the janitor's sweeps over a [`WriterRole`]'s shards.
pub struct JanitorPass {
    store: Arc<dyn BlobStore>,
    base: String,
    role: Arc<WriterRole>,
    pits: PointInTimeStore,
    budget: MemoryBudget,
    buffer_bytes: usize,
    max_views: usize,
    clock: Box<dyn Fn() -> i64 + Send + Sync>,
    /// How long a pin snapshot is reused, in milliseconds; 0 reads a fresh
    /// one every pass ([spec](../../../../docs/specs/janitor-pin-reuse/SPEC.md)).
    pin_reuse_millis: AtomicU64,
    checkpoints: bool,
    /// Where the shards' commit registers are.
    registers: MetaRegisters,
    state: Mutex<State>,
    compact_fence_millis: AtomicU64,
}

impl JanitorPass {
    /// A pass over `role`'s shards of the deployment under `base` in
    /// `store`, pinned by the points in time of `pits`. Each pass reserves
    /// one buffer of `limits.buffer_bytes` from the request-body pool of
    /// `budget`, and refuses to run when more than `limits.max_views`
    /// points in time are live.
    pub fn new(
        (registers, store): (MetaRegisters, Arc<dyn BlobStore>),
        base: &str,
        role: Arc<WriterRole>,
        pits: PointInTimeStore,
        budget: &MemoryBudget,
        limits: PassLimits,
        clock: Box<dyn Fn() -> i64 + Send + Sync>,
    ) -> Self {
        Self {
            store,
            // ALLOC: the base, once a node.
            base: base.to_owned(),
            role,
            pits,
            budget: budget.clone(),
            buffer_bytes: limits.buffer_bytes,
            max_views: limits.max_views,
            clock,
            pin_reuse_millis: AtomicU64::new(0),
            checkpoints: false,
            registers,
            state: Mutex::new(State {
                last_seq: 0,
                cached: None,
                memory: Memory::new(),
                // ALLOC: one entry a shard swept, at most the shards held.
                swept: HashMap::new(),
                // ALLOC: one entry a shard a snapshot holds, at most the shards held.
                held: HashMap::new(),
                // ALLOC: one entry a shard held that a snapshot names.
                named: HashSet::new(),
            }),
            compact_fence_millis: AtomicU64::new(oss_meta::COMPACT_FENCE_MILLIS),
        }
    }

    /// How long after its pin read a pass may delete a snapshot's compact
    /// blob; [`oss_meta::COMPACT_FENCE_MILLIS`] unless a test lowers it. A
    /// take's recheck assumes no more.
    pub fn set_compact_fence_millis(&self, millis: u64) {
        self.compact_fence_millis.store(
            millis.min(oss_meta::COMPACT_FENCE_MILLIS),
            Ordering::Relaxed,
        );
    }

    /// Enable checkpoint retirement for standalone shards before starting the timer.
    #[must_use]
    pub fn with_checkpoints(mut self, enabled: bool) -> Self {
        self.checkpoints = enabled;
        self
    }

    /// Reuses a pin snapshot for up to `millis` milliseconds; 0, the default,
    /// reads a fresh one each pass. Read at the start of every pass, so a
    /// lower value drops a held snapshot at once.
    pub fn set_pin_reuse_millis(&self, millis: u64) {
        self.pin_reuse_millis.store(millis, Ordering::Relaxed);
    }

    /// Reads the live points in time and the snapshot-held index
    /// incarnations, once.
    fn read_pins(
        &self,
        buf: &mut [u8],
        reusable: bool,
    ) -> Result<(PointInTimePins, IndexPins), String> {
        let views = PointInTimePins::snapshot(&self.pits, &self.base, self.max_views, buf)
            .map_err(|e| e.to_string())?;
        let views = if reusable { views.reusable() } else { views };
        // A snapshot holds every blob of the index incarnations it names.
        let mut snapshotted = IndexPins::new(self.max_views);
        let source = SnapshotSource::new(
            Arc::clone(&self.store),
            &self.base,
            self.max_views,
            self.buffer_bytes,
        );
        source
            .collect_with(&mut snapshotted, buf)
            .map_err(|e| e.to_string())?;
        Ok((views, snapshotted))
    }

    /// Whether `shard` needs a sweep: it published a commit the last sweep
    /// did not see, or a blob of it is being watched.
    fn due(&self, state: &State, shard: &HeldShard, now: i64, recheck: i64) -> bool {
        let Some(newest) = &shard.newest else {
            return false;
        };
        let key = (shard.uuid.clone(), shard.shard);
        if let Some((commit, at)) = state.held.get(&key)
            && commit == newest
            && now.saturating_sub(*at) < recheck
        {
            return false;
        }
        if state.swept.get(&key) != Some(newest) {
            return true;
        }
        let at = ShardRef {
            index: &shard.name,
            uuid: &shard.uuid,
            shard: shard.shard,
        };
        at.base_path(&self.base)
            .is_ok_and(|path| state.memory.watching(&path) > 0)
    }

    /// How many shards the pass holds a swept commit for, and how many the
    /// collector's memory holds a scope for.
    pub fn remembered(&self) -> (usize, usize) {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        (state.swept.len(), state.memory.scopes())
    }

    /// Forgets what the pass knows of shards the role no longer holds: a
    /// shard held again is swept as a new owner's, with nothing carried over.
    fn evict(&self, state: &mut State, held: &[HeldShard]) {
        // ALLOC: one key a shard held, once a pass.
        let keys: HashSet<(&str, u32)> = held
            .iter()
            .map(|shard| (shard.uuid.as_str(), shard.shard))
            .collect();
        state
            .swept
            .retain(|(uuid, shard), _| keys.contains(&(uuid.as_str(), *shard)));
        state
            .held
            .retain(|(uuid, shard), _| keys.contains(&(uuid.as_str(), *shard)));
        // ALLOC: one path a shard held, once a pass.
        let paths: HashSet<String> = held
            .iter()
            .filter_map(|shard| {
                ShardRef {
                    index: &shard.name,
                    uuid: &shard.uuid,
                    shard: shard.shard,
                }
                .base_path(&self.base)
                .ok()
            })
            .collect();
        state.memory.retain(|path| paths.contains(path));
    }

    /// Runs one pass under `config`.
    pub fn run(&self, config: Config) -> JanitorReport {
        let mut report = JanitorReport::default();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let now = (self.clock)();
        let mut held = self.role.held_shards();
        // Follower shards no writer holds yet, by their landed steps.
        let followed = self.role.followed_shards();
        // ALLOC: one key a follower shard, once a pass.
        let follower_keys: HashSet<(String, u32)> =
            followed.iter().map(|s| (s.uuid.clone(), s.shard)).collect();
        held.extend(followed);
        self.evict(&mut state, &held);
        let due: Vec<HeldShard> = held
            .iter()
            .filter(|shard| self.due(&state, shard, now, config.relist_after_millis))
            // ALLOC: one entry a due shard, at most the shards held.
            .cloned()
            .collect();
        if due.is_empty() {
            return report;
        }
        let Ok(_reserved) = self
            .budget
            .try_reserve(Pool::RequestBodies, self.buffer_bytes)
        else {
            report.skipped = Some("no memory for the pass's buffer".to_owned());
            return report;
        };
        // ALLOC: one buffer a pass, buffer_bytes, reserved above.
        let mut buf = vec![0u8; self.buffer_bytes];
        let reuse = Duration::from_millis(self.pin_reuse_millis.load(Ordering::Relaxed));
        if reuse.is_zero()
            || state
                .cached
                .as_ref()
                .is_some_and(|c| c.taken.elapsed() >= reuse)
        {
            state.cached = None;
        }
        let reused = state.cached.is_some();
        if !reused {
            let taken = Instant::now();
            match self.read_pins(&mut buf, !reuse.is_zero()) {
                Ok((views, snapshotted)) => {
                    state.last_seq = state.last_seq.saturating_add(1);
                    let seq = state.last_seq;
                    state.cached = Some(Cached {
                        seq,
                        taken,
                        views,
                        snapshotted,
                    });
                }
                Err(e) => {
                    // A failed read is never answered from an older snapshot.
                    state.cached = None;
                    report.skipped = Some(e);
                    return report;
                }
            }
        }
        let State {
            memory,
            swept,
            held: held_by,
            cached,
            named,
            ..
        } = &mut *state;
        let Some(cached) = cached.as_ref() else {
            return report;
        };
        if !reused {
            // A shard a snapshot named may hold its compact blobs with no new
            // commit: once a fresh read finds the snapshot gone, it is swept
            // again. One still named costs nothing more.
            // ALLOC: one entry a shard held that a snapshot names.
            let now_named: HashSet<(String, u32)> = held
                .iter()
                .filter(|s| cached.snapshotted.contains(&s.name, &s.uuid))
                .map(|s| (s.uuid.clone(), s.shard))
                .collect();
            for key in named.difference(&now_named) {
                swept.remove(key);
            }
            *named = now_named;
        }
        let fence_ms = u128::from(self.compact_fence_millis.load(Ordering::Relaxed));
        let fence = || cached.taken.elapsed().as_millis() < fence_ms;
        // ALLOC: one flag a due shard.
        let by_snapshot: Vec<bool> = due
            .iter()
            .map(|s| cached.snapshotted.contains(&s.name, &s.uuid))
            .collect();
        let pins = SnapshotPins::new(&cached.views, &cached.snapshotted);
        let collector = Collector::new(&*self.store, &self.base, &pins, &*self.clock, config)
            .under_snapshot(cached.seq)
            .with_compact_fence(&fence);
        let collector = match self.registers.shards_elsewhere() {
            Some(held) => collector.with_registers(held.as_ref()),
            None => collector,
        };
        let collector = if self.checkpoints {
            collector.with_checkpoints()
        } else {
            collector
        };
        for (shard, by_snapshot) in due.into_iter().zip(by_snapshot) {
            let at = ShardRef {
                index: &shard.name,
                uuid: &shard.uuid,
                shard: shard.shard,
            };
            match collector.sweep(at, memory, &mut buf) {
                Ok(sweep) => {
                    report.swept = report.swept.saturating_add(1);
                    report.deleted = report.deleted.saturating_add(sweep.deleted.len());
                    report.would_delete =
                        report.would_delete.saturating_add(sweep.would_delete.len());
                    if sweep.outcome == Outcome::Pinned {
                        report.pinned = report.pinned.saturating_add(1);
                    }
                    // A shard with no commit yet, or pinned whole by a view, is
                    // tried again; one a snapshot holds is looked at again after
                    // `relist_after_millis`.
                    match (sweep.outcome, shard.newest) {
                        // A pin kept a blob under a snapshot that was reused: the
                        // shard is judged again under the next fresh one, so a
                        // released view's blobs are not left until its next commit.
                        (Outcome::Swept, Some(_)) if reused && sweep.pin_kept > 0 => {}
                        (Outcome::Swept, Some(newest)) => {
                            // ALLOC: one entry a shard swept.
                            swept.insert((shard.uuid, shard.shard), newest);
                        }
                        (Outcome::Pinned, Some(newest)) if by_snapshot => {
                            // ALLOC: one entry a shard a snapshot holds.
                            held_by.insert((shard.uuid, shard.shard), (newest, now));
                        }
                        // A follower shard with no manifest any more: its
                        // follower is gone, and it is not read again.
                        (Outcome::NoCommit, _)
                            if follower_keys.contains(&(shard.uuid.clone(), shard.shard)) =>
                        {
                            self.role.follow_gone(&shard.uuid, shard.shard);
                        }
                        _ => {}
                    }
                }
                Err(e) => {
                    // ALLOC: error path; one message.
                    report
                        .failed
                        .push(format!("[{}][{}]: {e}", shard.name, shard.shard));
                }
            }
        }
        if reuse.is_zero() {
            state.cached = None;
        }
        report
    }
}
