//! The node's lease as its write log writes it: the epochs a successor
//! must fence go into the lease register before an epoch's first blob.
//!
//! The Java's `LeaseWriter` over `BlobLeaseMembership.renew`: the lease as
//! this node last described itself, its `node_log` replaced by the epochs.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use oss_cluster::Membership;
use oss_format::{CopiesShort, DiskClass, EbsHealth, EbsNamed, NodeLease, NodeLogEpoch};
use oss_writer::log::{LeaseWrite, Refusal};

/// What the node holds and may hold, as its lease reports it to peers.
#[derive(Debug)]
pub struct LoadReport {
    held: AtomicI32,
    cap: AtomicI32,
    copies: CopiesReport,
    /// The disk class, as `DiskClass::wire` numbers it.
    disk: AtomicI64,
    /// Whether the node serves an open quorum log replica.
    quorum: AtomicBool,
    /// Whether the node runs a quorum log writer, so its log ensemble
    /// register may hold epochs.
    quorum_log: AtomicBool,
    /// What the lease says of indices on node disks.
    ebs: EbsReport,
    /// Asks for the lease's renewal at the next tick.
    renew: RenewAsk,
}

/// How a [`LoadReport`] asks for the lease's renewal, once set.
#[derive(Default)]
struct RenewAsk(std::sync::OnceLock<Box<dyn Fn() + Send + Sync>>);

impl std::fmt::Debug for RenewAsk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.get().is_some() {
            "RenewAsk(set)"
        } else {
            "RenewAsk"
        })
    }
}

impl Default for LoadReport {
    fn default() -> Self {
        // -1 is what a lease says when it does not say.
        Self {
            held: AtomicI32::new(-1),
            cap: AtomicI32::new(-1),
            copies: CopiesReport::default(),
            disk: AtomicI64::new(0),
            quorum: AtomicBool::new(false),
            quorum_log: AtomicBool::new(false),
            ebs: EbsReport::default(),
            renew: RenewAsk::default(),
        }
    }
}

impl LoadReport {
    /// Records the shards held now and the cap (0 for none).
    pub fn set(&self, held: usize, cap: usize) {
        self.held
            .store(i32::try_from(held).unwrap_or(i32::MAX), Ordering::Relaxed);
        self.cap
            .store(i32::try_from(cap).unwrap_or(i32::MAX), Ordering::Relaxed);
    }

    /// The shards held back short of copies the lease reports.
    pub fn copies(&self) -> &CopiesReport {
        &self.copies
    }

    /// What the lease says of indices on node disks (docs/specs/ebs-health).
    pub fn ebs(&self) -> &EbsReport {
        &self.ebs
    }

    /// Records the disk class the next lease says (docs/specs/ebs-disk-weights).
    pub fn set_disk(&self, class: DiskClass) {
        self.disk.store(class.wire(), Ordering::Relaxed);
    }

    /// Records whether the next lease says the node serves an open quorum
    /// log replica (docs/specs/ebs-quorum-writer W7); a change asks for the
    /// lease's renewal at the next tick, so writers pick (or stop picking)
    /// this replica then, not a renewal period later. The renewal is one
    /// the node makes anyway, earlier.
    pub fn set_quorum(&self, open: bool) {
        if self.quorum.swap(open, Ordering::Relaxed) != open
            && let Some(renew) = self.renew.0.get()
        {
            renew();
        }
    }

    /// Sets how a change of what the lease says asks for its renewal.
    pub fn renew_with(&self, renew: Box<dyn Fn() + Send + Sync>) {
        let _ = self.renew.0.set(renew);
    }

    /// Records whether the next lease says the node may hold quorum log
    /// epochs (docs/specs/ebs-quorum-upkeep U3): set once at start when the
    /// node runs a quorum log writer, before its lease is first written.
    pub fn set_quorum_log(&self, writer: bool) {
        self.quorum_log.store(writer, Ordering::Relaxed);
    }

    /// Puts the load, the disk class, the quorum flags and the shards short
    /// of copies in `lease`.
    pub fn stamp(&self, lease: &mut NodeLease) {
        lease.quorum = self.quorum.load(Ordering::Relaxed);
        lease.quorum_log = self.quorum_log.load(Ordering::Relaxed);
        lease.held = self.held.load(Ordering::Relaxed);
        lease.cap = self.cap.load(Ordering::Relaxed);
        lease.disk = DiskClass::from_wire(self.disk.load(Ordering::Relaxed));
        self.copies.stamp(lease);
        self.ebs.stamp(lease);
    }
}

/// What the lease says of indices on node disks (docs/specs/ebs-health):
/// each part set by what knows it, put in the lease at each renewal.
#[derive(Debug, Default)]
pub struct EbsReport {
    state: Mutex<EbsHealth>,
}

impl EbsReport {
    fn with(&self, change: impl FnOnce(&mut EbsHealth)) {
        change(&mut self.state.lock().unwrap_or_else(PoisonError::into_inner));
    }

    /// Records whether the node's open quorum epoch is degraded.
    pub fn set_degraded(&self, degraded: bool) {
        self.with(|s| s.degraded = degraded);
    }

    /// Records the indices the node keeps copies of on node disks.
    pub fn set_held(&self, held: Option<EbsNamed>) {
        self.with(|s| s.held = held.filter(|n| n.count > 0));
    }

    /// Records what the node's repair walk found: lines no node keeps a
    /// copy of, and lines waiting for copies, in their grace or past it.
    pub fn set_walk(&self, lost: Option<EbsNamed>, waiting: Option<EbsNamed>) {
        self.with(|s| {
            s.lost = lost.filter(|n| n.count > 0);
            s.waiting = waiting.filter(|n| n.count > 0);
        });
    }

    /// Puts the report in `lease`.
    pub fn stamp(&self, lease: &mut NodeLease) {
        // ALLOC: at most three parts of MAX_EBS_UUIDS uuids, once a lease write.
        lease
            .ebs
            .clone_from(&self.state.lock().unwrap_or_else(PoisonError::into_inner));
    }
}

/// The shards held back short of copies, as the lease reports them
/// (docs/specs/ebs-settings): set before each renewal, `None` when none.
#[derive(Debug, Default)]
pub struct CopiesReport {
    short: Mutex<Option<CopiesShort>>,
    /// Whether the last lease that had shards short had to leave them out.
    cut: AtomicBool,
}

impl CopiesReport {
    /// Records what the next lease says.
    pub fn set(&self, short: Option<CopiesShort>) {
        *self.short.lock().unwrap_or_else(PoisonError::into_inner) = short.filter(|s| s.shards > 0);
    }

    /// Puts the report in `lease`.
    pub fn stamp(&self, lease: &mut NodeLease) {
        // ALLOC: at most MAX_SHORT_UUIDS uuids, once a lease write.
        lease
            .copies_short
            .clone_from(&self.short.lock().unwrap_or_else(PoisonError::into_inner));
    }

    /// Says once, when `lease` names shards short but its bound leaves the
    /// field out (health then reads green), and again after it next fits.
    /// Returns whether the field was left out.
    pub fn check_fits(&self, lease: &NodeLease) -> bool {
        if lease.copies_short.is_none() {
            return false;
        }
        let mut buf = [0u8; oss_format::MAX_LEASE_BYTES];
        let cut = lease.write(&mut buf).is_ok_and(|n| {
            let tail: &[u8] = b"\"copies_short\":";
            !buf.get(..n)
                .unwrap_or_default()
                .windows(tail.len())
                .any(|w| w == tail)
        });
        if cut && !self.cut.swap(true, Ordering::Relaxed) {
            oss_obs::warn!(
                "the lease has no room to say its shards short of copies: health reads green while they are"
            );
        } else if !cut {
            self.cut.store(false, Ordering::Relaxed);
        }
        cut
    }
}

/// Writes the node's lease through its membership.
pub struct MembershipLeaseWrite {
    membership: Arc<Membership>,
    lease: Mutex<NodeLease>,
    load: Option<Arc<LoadReport>>,
    readiness: Option<Arc<crate::lifecycle::Readiness>>,
}

impl MembershipLeaseWrite {
    /// A writer renewing `lease` through `membership`.
    pub fn new(membership: Arc<Membership>, lease: NodeLease) -> Self {
        Self {
            membership,
            lease: Mutex::new(lease),
            load: None,
            readiness: None,
        }
    }

    /// Drops the search role from the lease each write renews once `readiness`
    /// drains.
    #[must_use]
    pub fn with_readiness(mut self, readiness: Arc<crate::lifecycle::Readiness>) -> Self {
        self.readiness = Some(readiness);
        self
    }

    /// Reports `load` in the lease each write renews.
    #[must_use]
    pub fn with_load(mut self, load: Arc<LoadReport>) -> Self {
        self.load = Some(load);
        self
    }
}

impl LeaseWrite for MembershipLeaseWrite {
    fn write(&self, epochs: &[NodeLogEpoch], _opens_epoch: bool) -> Result<(), Refusal> {
        let mut lease = self.lease.lock().unwrap_or_else(PoisonError::into_inner);
        // ALLOC: one copy of the epochs a lease write, a handful.
        lease.node_log = epochs.to_vec();
        if let Some(load) = &self.load {
            load.stamp(&mut lease);
        }
        // The role is left out of this write's copy only: a node that finishes
        // warming has the role in the next write.
        let mut written = lease.clone();
        if let Some(readiness) = &self.readiness {
            readiness.stamp(&mut written);
        }
        if let Some(load) = &self.load {
            load.copies().check_fits(&written);
        }
        self.membership
            .renew(&written)
            .map(|_| ())
            .map_err(|e| Arc::new(e) as Refusal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // docs/specs/writer-hand-off AC-7
    #[test]
    fn the_load_a_lease_reports_is_what_was_last_set_and_unsaid_before() {
        let load = LoadReport::default();
        let mut lease = NodeLease::new("n", "e", "a", 0);
        load.stamp(&mut lease);
        assert_eq!((lease.held, lease.cap), (-1, -1));
        load.set(7, 100);
        load.stamp(&mut lease);
        assert_eq!((lease.held, lease.cap), (7, 100));
        load.set(3, 0);
        load.stamp(&mut lease);
        assert_eq!((lease.held, lease.cap), (3, 0));
    }

    // docs/specs/ebs-settings AC-12
    #[test]
    fn the_copies_a_lease_reports_are_what_was_last_set() {
        let copies = CopiesReport::default();
        let mut lease = NodeLease::new("n", "e", "a", 0);
        copies.stamp(&mut lease);
        assert_eq!(lease.copies_short, None);
        let two = CopiesShort {
            shards: 2,
            uuids: vec!["u".to_owned()],
        };
        copies.set(Some(two.clone()));
        copies.stamp(&mut lease);
        assert_eq!(lease.copies_short, Some(two));
        copies.set(Some(CopiesShort {
            shards: 0,
            uuids: Vec::new(),
        }));
        copies.stamp(&mut lease);
        assert_eq!(lease.copies_short, None, "none short is none");
    }

    // docs/specs/ebs-settings AC-12
    #[test]
    fn a_lease_too_full_for_the_field_is_noticed() {
        let copies = CopiesReport::default();
        let mut lease = NodeLease::new("n", "e", "a", 0);
        assert!(!copies.check_fits(&lease), "nothing short");
        lease.copies_short = Some(CopiesShort {
            shards: 1,
            uuids: Vec::new(),
        });
        assert!(!copies.check_fits(&lease), "fits");
        lease.address = "x".repeat(oss_format::MAX_LEASE_BYTES - 100);
        assert!(copies.check_fits(&lease), "left out");
        assert!(copies.check_fits(&lease), "still left out");
    }

    // docs/specs/ebs-quorum-writer W7
    #[test]
    fn the_quorum_flag_a_lease_reports_is_what_was_last_set() {
        let load = LoadReport::default();
        let mut lease = NodeLease::new("n", "e", "a", 0);
        load.stamp(&mut lease);
        assert!(!lease.quorum);
        load.set_quorum(true);
        load.stamp(&mut lease);
        assert!(lease.quorum);
        load.set_quorum(false);
        load.stamp(&mut lease);
        assert!(!lease.quorum);
    }

    // docs/specs/ebs-quorum-writer W7
    #[test]
    fn a_change_of_the_quorum_flag_asks_for_a_renewal() {
        let load = LoadReport::default();
        let asked = Arc::new(AtomicI32::new(0));
        let counted = Arc::clone(&asked);
        load.renew_with(Box::new(move || {
            counted.fetch_add(1, Ordering::Relaxed);
        }));
        load.set_quorum(false);
        assert_eq!(asked.load(Ordering::Relaxed), 0, "no change");
        load.set_quorum(true);
        load.set_quorum(true);
        assert_eq!(asked.load(Ordering::Relaxed), 1, "one change, one ask");
        load.set_quorum(false);
        assert_eq!(asked.load(Ordering::Relaxed), 2);
    }

    // docs/specs/ebs-quorum-upkeep U3
    #[test]
    fn the_quorum_log_marker_a_lease_reports_is_what_was_set() {
        let load = LoadReport::default();
        let mut lease = NodeLease::new("n", "e", "a", 0);
        load.stamp(&mut lease);
        assert!(!lease.quorum_log);
        load.set_quorum_log(true);
        load.stamp(&mut lease);
        assert!(lease.quorum_log && !lease.quorum);
    }

    // docs/specs/ebs-health AC-7, AC-8
    #[test]
    fn the_ebs_part_a_lease_reports_is_what_was_last_set() {
        let load = LoadReport::default();
        let mut lease = NodeLease::new("n", "e", "a", 0);
        load.stamp(&mut lease);
        assert!(lease.ebs.is_empty());
        let one = EbsNamed {
            count: 1,
            uuids: vec!["u".to_owned()],
        };
        load.ebs().set_degraded(true);
        load.ebs().set_held(Some(one.clone()));
        load.ebs().set_walk(Some(one.clone()), Some(one.clone()));
        load.stamp(&mut lease);
        assert!(lease.ebs.degraded);
        assert_eq!(lease.ebs.held, Some(one.clone()));
        assert_eq!(
            (lease.ebs.lost.as_ref(), lease.ebs.waiting.as_ref()),
            (Some(&one), Some(&one))
        );
        // Back in three zones, nothing held, nothing waiting.
        load.ebs().set_degraded(false);
        load.ebs().set_held(Some(EbsNamed::default()));
        load.ebs().set_walk(None, None);
        load.stamp(&mut lease);
        assert!(lease.ebs.is_empty(), "{:?}", lease.ebs);
    }
}
