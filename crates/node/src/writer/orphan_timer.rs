//! The timer that runs the orphan-shard sweep.
//!
//! One node of the fleet sweeps: the live ingest member that ranks first by
//! rendezvous on a fixed name, as the tombstone sweep does, so the others
//! make no request. The thread owns the one [`Sweeper`] for its life, because
//! the sweeper counts the failures of a page across runs, and runs a slice
//! once an interval. A budget of 0 starts nothing.

mod bucket_orphans;

pub use bucket_orphans::BucketMemberSweep;

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use super::{BucketWiring, LiveLeases};
use oss_blob::BlobStore;
use oss_cluster::placement::reapers_for;
use oss_janitor::orphans::{Config, GroupSweeper, PointInTimeSource, SnapshotSource, Sweeper};
use oss_mem::{MemoryBudget, Pool};
use oss_meta::{DeleteMode, PitClock};

/// The name the sweeper's role is ranked by.
const ROLE: &str = "orphan-sweep";

/// The longest descriptor a slice reads.
const DESCRIPTOR_BYTES: usize = 1 << 16;

/// The longest snapshot record a slice reads.
const SNAPSHOT_RECORD_BYTES: usize = 1 << 16;

/// What a slice may hold at once: its descriptor buffer, one point-in-time
/// record (at most 1 MiB) and one snapshot record, with room to spare.
const SLICE_RESERVE: usize = 2 << 20;

/// What the timer reads and writes through.
pub struct OrphanParts {
    /// The store the containers and descriptors live in.
    pub store: Arc<dyn BlobStore>,
    /// The deployment's base path.
    pub base: String,
    /// Where the deployment's registers are.
    pub registers: crate::meta_registers::MetaRegisters,
    /// The node sweeping.
    pub node_id: String,
    /// The memory a slice's buffers come from.
    pub budget: MemoryBudget,
    /// How many containers one slice judges; 0 starts nothing.
    pub slice: usize,
    /// How long between slices.
    pub every: Duration,
    /// Count what would be deleted and delete nothing.
    pub dry_run: bool,
    /// The clock the point-in-time records are judged by.
    pub clock: PitClock,
    /// The bucket wiring, when buckets are on: each slice then also judges a
    /// few buckets' members.
    pub buckets: Option<Arc<BucketWiring>>,
    /// How long a member must stay a candidate before it is taken out.
    pub bucket_grace_millis: i64,
    /// Registers a slice of the walk over the state group judges; 0 is off.
    pub register_slice: usize,
    /// How long after its writer's lease lapsed a gone incarnation's head
    /// is left.
    pub head_grace_millis: i64,
}

/// Runs a slice every interval until dropped.
pub struct OrphanTimer {
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl OrphanTimer {
    /// Starts the thread, or nothing when no walk has a budget: the
    /// register walk's counts only with the shards' registers on the state
    /// group, so a bucket cluster with the container sweep off starts none.
    pub fn spawn(parts: OrphanParts, live: Arc<LiveLeases>) -> Option<Self> {
        let registers = parts.registers.shards_elsewhere().is_some() && parts.register_slice > 0;
        if parts.slice == 0 && !registers {
            return None;
        }
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let signal = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("orphan-sweep".to_owned())
            .spawn(move || run(&parts, &live, &signal))
            .ok()?;
        Some(Self {
            stop,
            thread: Some(thread),
        })
    }
}

fn run(parts: &OrphanParts, live: &LiveLeases, signal: &(Mutex<bool>, Condvar)) {
    let Ok(descriptors) =
        parts
            .registers
            .descriptors(Arc::clone(&parts.store), &parts.base, DeleteMode::Tombstone)
    else {
        return;
    };
    let Ok(pits) = parts.registers.pits(
        Arc::clone(&parts.store),
        &parts.base,
        Arc::clone(&parts.clock),
    ) else {
        return;
    };
    let max_pins =
        usize::try_from(oss_janitor::settings::ORPHAN_MAX_PINS.default()).unwrap_or(usize::MAX);
    let max_records = usize::try_from(oss_janitor::settings::ORPHAN_MAX_PIN_RECORDS.default())
        .unwrap_or(usize::MAX);
    let point_in_time = PointInTimeSource::new(&pits, max_records);
    let snapshots = SnapshotSource::new(
        Arc::clone(&parts.store),
        &parts.base,
        max_records,
        SNAPSHOT_RECORD_BYTES,
    );
    let config = Config {
        dry_run: parts.dry_run,
        max_pins,
        descriptor_bytes: DESCRIPTOR_BYTES,
    };
    // With the commit registers on the state group, the bucket holds no
    // shard container: its walk would list nothing, and the group's walk
    // takes its place.
    let elsewhere = descriptors.shard_registers_elsewhere();
    let sweeper = (!elsewhere && parts.slice > 0).then(|| {
        Sweeper::new(
            parts.store.as_ref(),
            &descriptors,
            &parts.base,
            config,
            &point_in_time,
            &snapshots,
        )
    });
    let group = (elsewhere && parts.register_slice > 0).then(|| {
        GroupSweeper::new(
            (descriptors.shard_registers().as_ref(), &descriptors),
            &parts.base,
            config,
            (&point_in_time, &snapshots),
            parts.head_grace_millis,
        )
    });
    let bucket_sweep = parts.buckets.as_ref().and_then(|wiring| {
        let descriptors = parts
            .registers
            .descriptors(Arc::clone(&parts.store), &parts.base, DeleteMode::Tombstone)
            .ok()?;
        Some(BucketMemberSweep::new(
            Arc::clone(wiring),
            Arc::clone(&parts.store),
            descriptors,
            &parts.base,
            parts.bucket_grace_millis,
            parts.dry_run,
        ))
    });
    let (flag, wake) = signal;
    loop {
        let stopped = flag.lock().unwrap_or_else(PoisonError::into_inner);
        // A wake that is not the drop's (spurious) runs the slice a little
        // early, which the sweep does not mind.
        let (stopped, _) = wake
            .wait_timeout(stopped, parts.every)
            .unwrap_or_else(PoisonError::into_inner);
        if *stopped {
            return;
        }
        drop(stopped);
        let members = live.get();
        if !reapers_for(ROLE, members.iter(), 1).contains(&parts.node_id.as_str()) {
            continue;
        }
        let Ok(_reserved) = parts.budget.try_reserve(Pool::RequestBodies, SLICE_RESERVE) else {
            continue;
        };
        // A failed slice leaves the cursor where it was and is tried again
        // at the next interval; the sweeper skips a page that keeps failing.
        let now = i64::try_from((parts.clock)()).unwrap_or(i64::MAX);
        if let Some(sweeper) = &sweeper {
            let _ = sweeper.slice(parts.slice);
        }
        if let Some(group) = &group {
            let _ = group.slice(parts.register_slice, now);
        }
        if let Some(bucket_sweep) = &bucket_sweep {
            let _ = bucket_sweep.slice(now);
        }
    }
}

impl Drop for OrphanTimer {
    fn drop(&mut self) {
        let (flag, wake) = &*self.stop;
        *flag.lock().unwrap_or_else(PoisonError::into_inner) = true;
        wake.notify_all();
        if let Some(thread) = self.thread.take() {
            // A slice that panicked already ended the thread.
            let _ = thread.join();
        }
    }
}
