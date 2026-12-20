//! Whether a node takes new work: ready once it listens, draining once an
//! operator says so.
//!
//! Ported from the shell's `SearchReadiness`. A warming node, one still
//! taking its peers' hot pages, and a draining node both keep their shards and
//! their `ingest` role; only the `search` role leaves the lease, so no
//! coordinator ranks either as a reader until warming ends.

pub mod disk_mark;
#[cfg(all(feature = "reader", feature = "writer"))]
mod routes;
#[cfg(all(feature = "reader", feature = "writer"))]
mod stop;

use std::sync::Arc as Shared;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use oss_cluster::placement::ROLE_SEARCH;
use oss_format::NodeLease;

#[cfg(all(feature = "reader", feature = "writer"))]
pub use routes::routes;
#[cfg(all(feature = "reader", feature = "writer"))]
pub use stop::{StopDrain, stop_drain};

#[cfg(all(feature = "reader", feature = "writer"))]
use std::sync::Arc;

#[cfg(all(feature = "reader", feature = "writer"))]
use crate::assemble::{AssembleError, Assembled};

/// A drain that evacuates what the node holds before it may stop (EBS
/// mode's copies): started by the first drain request, and asked how far
/// it is by every later one.
pub trait Evacuate: Send + Sync {
    /// Starts the evacuation once; later calls do nothing.
    fn start(&self);
    /// The status as a JSON object, whose `drained` is true once nothing
    /// is held any more and `settled` (the drain's settle has passed since
    /// draining started, so the lease no longer says `search`).
    fn status(&self, settled: bool) -> String;
    /// Stops the evacuation at its next step, and keeps it from starting
    /// later; the node calls it when it stops.
    fn stop(&self) {}
    /// What the lease says of the evacuation while the node drains; `None`
    /// when it says nothing.
    fn lease_phase(&self) -> Option<oss_format::DrainPhase> {
        None
    }
}

/// A node's readiness, shared by its endpoints and its lease writer.
pub struct Readiness {
    draining: AtomicBool,
    /// When the drain started; unset until it does.
    drain_started: OnceLock<Instant>,
    warming: AtomicBool,
    /// When the lease first said `search`, epoch milliseconds; 0 until then.
    search_since: AtomicI64,
    /// The joiner's own ramp, 0 to 1000; -1 until it says one.
    ramp: AtomicI32,
    /// Whether the lease says the slow start's fields; off, a lease is as it always was.
    stamps_ramp: bool,
    /// What a drain evacuates first, when the node holds copies.
    evacuation: OnceLock<Shared<dyn Evacuate>>,
    /// The node's claim on its local-copy disk, when it keeps one.
    disk: OnceLock<disk_mark::DiskMark>,
    /// Whether the last probe of the disk mark found it lost; read by the
    /// lease, which never touches the disk itself.
    disk_lost: AtomicBool,
    /// Failed reads of the mark in a row.
    disk_errors: AtomicU32,
}

/// Failed reads of the disk mark in a row before the disk counts as lost:
/// a missing or other mark counts at once, an error that may pass does not.
const DISK_ERRORS_LOST: u32 = 3;

impl std::fmt::Debug for Readiness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Readiness")
            .field("state", &self.state())
            .field("evacuates", &self.evacuation.get().is_some())
            .finish_non_exhaustive()
    }
}

impl Default for Readiness {
    fn default() -> Self {
        Self {
            draining: AtomicBool::new(false),
            drain_started: OnceLock::new(),
            warming: AtomicBool::new(false),
            search_since: AtomicI64::new(0),
            ramp: AtomicI32::new(-1),
            stamps_ramp: false,
            evacuation: OnceLock::new(),
            disk: OnceLock::new(),
            disk_lost: AtomicBool::new(false),
            disk_errors: AtomicU32::new(0),
        }
    }
}

impl Readiness {
    /// A ready node.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A node that is not ready until [`Readiness::finish_warming`].
    #[must_use]
    pub fn warming() -> Self {
        Self {
            warming: AtomicBool::new(true),
            ..Self::default()
        }
    }

    /// Whether the node takes new work.
    #[must_use]
    pub fn ready(&self) -> bool {
        !self.draining.load(Ordering::Acquire) && !self.warming.load(Ordering::Acquire)
    }

    /// What the node is doing: `draining`, `disk_lost`, `warming` or
    /// `ready`, the first that holds.
    #[must_use]
    pub fn state(&self) -> &'static str {
        if self.draining.load(Ordering::Acquire) {
            "draining"
        } else if self.disk_lost() {
            "disk_lost"
        } else if self.warming.load(Ordering::Acquire) {
            "warming"
        } else {
            "ready"
        }
    }

    /// Watches the node's local-copy disk through `mark`; whether this call
    /// set it (false when a mark was already set).
    pub fn set_disk_mark(&self, mark: disk_mark::DiskMark) -> bool {
        self.disk.set(mark).is_ok()
    }

    /// Reads the disk mark and records whether the disk is lost: at once
    /// when the mark is gone or another, after [`DISK_ERRORS_LOST`] failed
    /// reads in a row otherwise. False with no mark set. The ready probe
    /// calls it; it reads a small file.
    pub fn probe_disk(&self) -> bool {
        let Some(mark) = self.disk.get() else {
            return false;
        };
        let lost = match mark.check() {
            disk_mark::Check::Present => {
                self.disk_errors.store(0, Ordering::Release);
                false
            }
            disk_mark::Check::Gone => true,
            disk_mark::Check::Unreadable => {
                let errors = self
                    .disk_errors
                    .fetch_add(1, Ordering::AcqRel)
                    .saturating_add(1);
                errors >= DISK_ERRORS_LOST || self.disk_lost.load(Ordering::Acquire)
            }
        };
        self.disk_lost.store(lost, Ordering::Release);
        lost
    }

    /// Whether the last [`Readiness::probe_disk`] found the disk lost; no
    /// read of its own.
    #[must_use]
    pub fn disk_lost(&self) -> bool {
        self.disk_lost.load(Ordering::Acquire)
    }

    /// Ends warming; the node is ready unless it drains.
    pub fn finish_warming(&self) {
        self.warming.store(false, Ordering::Release);
    }

    /// Sets what a drain evacuates first; false when one was set already.
    pub fn set_evacuation(&self, evacuation: Shared<dyn Evacuate>) -> bool {
        self.evacuation.set(evacuation).is_ok()
    }

    /// What a drain evacuates first, when the node holds copies.
    #[must_use]
    pub fn evacuation(&self) -> Option<&Shared<dyn Evacuate>> {
        self.evacuation.get()
    }

    /// Starts draining; whether this call did (false when already draining).
    pub fn start_draining(&self) -> bool {
        // The start is set before the flag, so a caller that sees the drain
        // also sees when it started.
        let _ = self.drain_started.get_or_init(Instant::now);
        !self.draining.swap(true, Ordering::AcqRel)
    }

    /// Whether the node has drained for at least `settle`.
    #[must_use]
    pub fn settled(&self, settle: Duration) -> bool {
        self.drain_started
            .get()
            .is_some_and(|at| at.elapsed() >= settle)
    }

    /// Whether the node is still warming, so never yet ready, drained or not.
    #[must_use]
    pub fn is_warming(&self) -> bool {
        self.warming.load(Ordering::Acquire)
    }

    /// How long the node has drained; `None` while it does not.
    #[must_use]
    pub fn draining_for(&self) -> Option<std::time::Duration> {
        self.drain_started.get().map(Instant::elapsed)
    }

    /// A node whose lease says `search_since` and its ramp, for the slow start.
    #[must_use]
    pub fn stamping_ramp(mut self, on: bool) -> Self {
        self.stamps_ramp = on;
        self
    }

    /// Sets the ramp the lease publishes (the slow start's own judgement of
    /// how warm the node is, 0 to 1000).
    pub fn set_ramp(&self, permille: i32) {
        self.ramp.store(permille.clamp(0, 1000), Ordering::Release);
    }

    /// Takes the `search` role out of `lease` once the node drains or its
    /// disk is lost (docs/specs/ebs-disk-mark), says
    /// how far its evacuation is, and says since when a node that keeps
    /// the role has held it, and its ramp.
    pub fn stamp(&self, lease: &mut NodeLease) {
        // Said only while draining, so other leases keep their bytes.
        lease.drain = if self.draining.load(Ordering::Acquire) {
            self.evacuation().and_then(|e| e.lease_phase())
        } else {
            None
        };
        let serving = self.ready() && !self.disk_lost();
        if self.stamps_ramp && serving && lease.roles().iter().any(|r| r == ROLE_SEARCH) {
            let _ = self.search_since.compare_exchange(
                0,
                oss_cluster::placement::now_millis().max(1),
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            lease.search_since = Some(self.search_since.load(Ordering::Acquire));
            let ramp = self.ramp.load(Ordering::Acquire);
            lease.set_ramp_permille((ramp >= 0).then_some(ramp));
        }
        if serving || !lease.roles().iter().any(|r| r == ROLE_SEARCH) {
            return;
        }
        let kept: Vec<String> = lease
            .roles()
            .iter()
            .filter(|r| r.as_str() != ROLE_SEARCH)
            .cloned()
            .collect();
        lease.set_roles(kept);
    }
}

#[cfg(all(feature = "reader", feature = "writer"))]
impl Assembled {
    /// Registers `GET /_serverless/ready` and `POST /_serverless/drain` over
    /// `readiness`; a drain answers after `settle`.
    ///
    /// # Errors
    ///
    /// [`AssembleError::Route`] when either route is registered twice.
    pub fn with_lifecycle(
        mut self,
        readiness: Arc<Readiness>,
        settle: Duration,
    ) -> Result<Self, AssembleError> {
        self.router = routes(self.router, readiness, settle, self.events.clone())
            .map_err(AssembleError::Route)?;
        Ok(self)
    }
}

#[cfg(test)]
mod tests;
