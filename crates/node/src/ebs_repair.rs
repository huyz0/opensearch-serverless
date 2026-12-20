//! Repair of a lost holder (docs/specs/ebs-repair), in the S3-backed
//! (hybrid) mode: once a holder's process is lost, its holdings record is
//! cleared after a grace period, and nothing is copied. A writer's gate
//! asks for the rule's copies at every publish and never counts a dead
//! lease, so an active shard regains its warm copy at its next publish and
//! an idle one costs nothing.
//!
//! Each lost process is handled by one coordinator, the rendezvous winner
//! over the live search nodes for the lost node's id, the same everywhere.
//! It learns of the loss from the dead leases its refresh already reads (or,
//! for a node that left its view without one, from one read of that node's
//! lease), reads the node's record owner once, and when the lost process
//! still owns it, adds `(node, process, dead since)` to the pending repairs
//! register. Every node reads that register at its start, when it first
//! sees a dead lease, and when the live members change, so a new winner
//! finds the entries it now coordinates. After the grace, the winner reads
//! the node's lease once: a live process (a restart) ends the entry; else
//! the record is cleared and the entry removed.

mod end;
mod find;
#[cfg(feature = "writer")]
mod gate_copy;
mod lines;
mod relost;
mod relost_file;
mod seams;
#[cfg(test)]
mod tests;
mod walk;
mod walking;

#[cfg(feature = "writer")]
pub use gate_copy::GateCopy;
pub use relost::{Relost, RelostStats};
pub use relost_file::RelostFile;
pub use seams::{Fleet, MembershipFleet, Records, StoreRecords};
pub use walk::{Copied, ShardCopy, Walk, WalkRecords, WalkSettings, WalkStats};

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use oss_cluster::lease::DeadLease;
use oss_cluster::placement::{ROLE_SEARCH, has_role, murmur3};
use oss_format::{NodeLease, PendingRepair};

/// The live search node that coordinates the repair of `dead` at `now`:
/// the highest rendezvous weight for its id, the lower id on a tie; never
/// `dead` itself, a revoked lease or one run out.
#[must_use]
pub fn winner<'a>(dead: &str, live: &'a [NodeLease], now: i64) -> Option<&'a str> {
    let mut best: Option<(i32, &'a str)> = None;
    for lease in live {
        let id = lease.node_id.as_str();
        if id == dead || gone(lease, now) || !has_role(lease, ROLE_SEARCH) {
            continue;
        }
        let weight = murmur3(&["repair", "/", dead, "/", id]);
        if best.is_none_or(|(w, b)| weight > w || (weight == w && id < b)) {
            best = Some((weight, id));
        }
    }
    best.map(|(_, id)| id)
}

/// The lost and the waiting lines of indices on node disks, for the lease.
pub type EbsParts = (Option<oss_format::EbsNamed>, Option<oss_format::EbsNamed>);

/// What the repair reaches: the fleet, the records, the clock and the grace.
pub struct Seams {
    /// The leases.
    pub fleet: Box<dyn Fleet>,
    /// The holdings records and the pending repairs register.
    pub records: Box<dyn Records>,
    /// The wall clock, epoch milliseconds.
    pub now: Box<dyn Fn() -> i64 + Send + Sync>,
    /// The grace after a lease runs out, milliseconds, read at each tick.
    pub grace: Box<dyn Fn() -> i64 + Send + Sync>,
}

/// What the repair has done, for node stats.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RepairStats {
    /// Entries in the pending register, as this node last read it.
    pub pending: usize,
    /// Of those, the ones this node coordinates.
    pub coordinated: usize,
    /// Of those, the ones in their grace (or still live in the view).
    pub waiting: usize,
    /// Lost processes waiting for room in the full register.
    pub waiting_room: usize,
    /// Owner registers read for a lost process.
    pub probed: u64,
    /// Entries this node added.
    pub added: u64,
    /// Entries ended by a clear.
    pub cleared: u64,
    /// Entries ended because the node's id is live again.
    pub revived: u64,
    /// Record chunks deleted.
    pub chunks_deleted: u64,
    /// Record chunks kept (a live process rewrote them).
    pub chunks_kept: u64,
    /// Requests that failed; each is tried again at a later tick.
    pub errors: u64,
    /// The repair walks, once one ended (docs/specs/ebs-repair-walk).
    pub walk: Option<WalkStats>,
    /// The copy-ups of lines this node dropped at its start, with a walk.
    pub relost: Option<RelostStats>,
}

impl RepairStats {
    /// The stats as a JSON object.
    #[must_use]
    pub fn json(&self) -> String {
        // ALLOC: one short object a stats call.
        let walk = self
            .walk
            .as_ref()
            // ALLOC: as above.
            .map_or_else(String::new, |w| format!(",\"walk\":{}", w.json()));
        let relost = self
            .relost
            .as_ref()
            // ALLOC: as above.
            .map_or_else(String::new, |r| format!(",\"relost\":{}", r.json()));
        // ALLOC: as above.
        format!(
            "{{\"pending\":{},\"coordinated\":{},\"waiting\":{},\"waiting_room\":{},\"probed\":{},\
             \"added\":{},\"cleared\":{},\"revived\":{},\"chunks_deleted\":{},\"chunks_kept\":{},\
             \"errors\":{}{walk}{relost}}}",
            self.pending,
            self.coordinated,
            self.waiting,
            self.waiting_room,
            self.probed,
            self.added,
            self.cleared,
            self.revived,
            self.chunks_deleted,
            self.chunks_kept,
            self.errors
        )
    }
}

/// What one tick carries to the next.
#[derive(Default)]
struct State {
    /// Lost processes whose owner was read (or need not be).
    probed: HashSet<(String, String)>,
    /// Lost processes seen, so a first sighting re-reads the register.
    seen: HashSet<(String, String)>,
    /// The live ids at the last tick, to find a node that left the view
    /// without a dead lease in it.
    live: HashSet<String>,
    /// The register as last read, with this node's own changes since.
    pending: Vec<PendingRepair>,
    /// Whether `pending` must be read again.
    stale: bool,
    /// Entries the full register refused, tried again once it has room.
    waiting_room: Vec<PendingRepair>,
    /// Whether the register was last seen with room (this node removed an
    /// entry, or read it below its bound).
    room: bool,
    /// Departed nodes whose lease or owner read, or whose add, failed:
    /// tried again at later ticks, at most one id a member.
    retry: HashSet<String>,
    /// Entries already ended whose removal failed: only removed again.
    ended: HashSet<(String, String)>,
    /// Entries whose lease read or clear failed: when to try again, and
    /// the wait after that.
    backoff: HashMap<(String, String), (i64, i64)>,
    /// The last error printed, so a repeated one is printed once.
    last_error: Option<String>,
    /// The walk running, if any.
    job: Option<walking::Job>,
    /// A relost pass runs: no walk starts until it ends, as both drive
    /// the repair's gates.
    relosting: bool,
    /// Walks ended, not yet taken by their entry.
    reports: HashMap<(String, String), walk::Report>,
    /// What each entry walked carries to its next walk.
    memos: HashMap<(String, String), walking::Memo>,
}

/// The repair coordinator of one node.
pub struct Repair {
    self_id: String,
    seams: Seams,
    state: Mutex<State>,
    stats: Mutex<RepairStats>,
    /// The lost and waiting lines as the last tick left them, apart from
    /// `state` so a reader never waits on a tick's requests.
    ebs: Mutex<EbsParts>,
    walk: Option<Arc<Walk>>,
    relost: Option<Relost>,
}

impl Repair {
    /// The coordinator of node `self_id`.
    #[must_use]
    pub fn new(self_id: &str, seams: Seams) -> Self {
        Self {
            self_id: self_id.to_owned(),
            seams,
            state: Mutex::new(State {
                stale: true,
                ..State::default()
            }),
            stats: Mutex::new(RepairStats::default()),
            ebs: Mutex::default(),
            walk: None,
            relost: None,
        }
    }

    /// The coordinator, walking a lost holder's record before clearing it
    /// while `walk`'s settings say so (docs/specs/ebs-repair-walk).
    #[must_use]
    pub fn walking(mut self, walk: Walk) -> Self {
        // The lines this node drops at its start are copied up the same way.
        self.relost = Some(Relost::new(Arc::clone(&walk.copy)));
        // ALLOC: once a node.
        self.walk = Some(Arc::new(walk));
        self
    }

    /// The stats so far.
    #[must_use]
    pub fn stats(&self) -> RepairStats {
        let mut stats = self
            .stats
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        stats.relost = self.relost.as_ref().map(Relost::stats);
        stats
    }

    /// The lines of indices on node disks the walks this node coordinates
    /// left: the lost ones (no holder asked had a copy, two walks in a
    /// row), then every waiting one (docs/specs/ebs-health D1, D2).
    #[must_use]
    pub fn ebs_lines(&self) -> EbsParts {
        self.ebs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Takes the lines this node's start dropped, waiting in `file`,
    /// copied up again at later relost ticks when their index is on node
    /// disks; nothing without a walk.
    pub fn relost(&self, file: Arc<RelostFile>) {
        if let Some(relost) = &self.relost {
            relost.take_file(file, (self.seams.now)());
        }
    }

    /// Copies up some of the lines [`Repair::relost`] took, on a thread
    /// apart from [`Repair::tick`] so a slow copy never stalls finding lost
    /// processes. Requests: none while no line waits.
    pub fn relost_tick(&self) {
        let (Some(relost), Some(walk)) = (&self.relost, &self.walk) else {
            return;
        };
        if relost.stats().waiting == 0 {
            return;
        }
        // The walk's switches, which also set the repair gates' config.
        let settings = (walk.settings)();
        if !settings.on && !settings.ebs {
            return;
        }
        {
            // A walk drives the same gates: the lines wait for it to end,
            // and no walk starts while the pass runs.
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if state.job.is_some() {
                return;
            }
            state.relosting = true;
        }
        // Cleared however the pass ends, a panic included.
        let _ending = Relosting(&self.state);
        relost.tick((self.seams.now)());
    }

    /// One pass: find lost processes, add those this node coordinates to
    /// the register, and end each entry it coordinates whose grace has
    /// passed. Requests: none while nobody is lost and the members stay.
    pub fn tick(&self) {
        let now = (self.seams.now)();
        let live = self.seams.fleet.live();
        let mut dead = self.seams.fleet.dead();
        // A lease the view still lists after it ran out (a view between
        // refreshes, or one anchored by heartbeats) is dead too.
        for lease in live
            .iter()
            .filter(|l| gone(l, now) && !l.ephemeral_id.is_empty())
        {
            if !dead
                .iter()
                .any(|d| d.node_id == lease.node_id && d.ephemeral_id == lease.ephemeral_id)
            {
                dead.push(DeadLease {
                    // ALLOC: one entry a dead member, at most max_members.
                    node_id: lease.node_id.clone(),
                    // ALLOC: as above.
                    ephemeral_id: lease.ephemeral_id.clone(),
                    expires_at_millis: lease.expires_at_millis,
                    revoked: lease.revoked,
                });
            }
        }
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut stats = self.stats();
        // ALLOC: one id a live member, at most max_members.
        let ids: HashSet<String> = live.iter().map(|l| l.node_id.clone()).collect();
        if ids != state.live {
            // A join or a leave may make this node the winner of an entry.
            state.stale = true;
        }
        let mut adds = self.departed(&mut state, &mut stats, (&live, &ids), &dead, now);
        state.live = ids;
        adds.extend(self.probe(&mut state, &mut stats, &live, &dead, now));
        if state.stale {
            match self.seams.records.pending() {
                Ok(pending) => {
                    state.room = pending.len() < oss_format::MAX_PENDING;
                    state.pending = pending;
                    state.stale = false;
                }
                Err(e) => failed(&mut state, &mut stats, "reading the pending repairs", &e),
            }
        }
        self.add(&mut state, &mut stats, adds, &live, now);
        self.repair(&mut state, &mut stats, &live, now);
        stats.pending = state.pending.len();
        stats.waiting_room = state.waiting_room.len();
        let ebs = lines::named(state.memos.values().map(|m| &m.ebs));
        drop(state);
        *self.ebs.lock().unwrap_or_else(PoisonError::into_inner) = ebs;
        *self.stats.lock().unwrap_or_else(PoisonError::into_inner) = stats;
    }
}

/// Whether `lease` names no live process at `now`: run out or revoked.
fn gone(lease: &NodeLease, now: i64) -> bool {
    lease.revoked || lease.is_expired_at(now)
}

/// `n` as a counter.
fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// Counts a failed request, and prints it unless it repeats the last one.
fn failed(state: &mut State, stats: &mut RepairStats, what: &str, error: &str) {
    stats.errors = stats.errors.saturating_add(1);
    // ALLOC: one line an error.
    let line = format!("ebs repair: {what} failed, trying again: {error}");
    if state.last_error.as_deref() != Some(line.as_str()) {
        eprintln!("{line}");
        state.last_error = Some(line);
    }
}

/// Clears [`State::relosting`] when a relost pass ends.
struct Relosting<'a>(&'a Mutex<State>);

impl Drop for Relosting<'_> {
    fn drop(&mut self) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .relosting = false;
    }
}
