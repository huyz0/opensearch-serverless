//! What this node's reads of the members registers were for: each read of
//! a lease, the index, the digest or the verdict register that this crate
//! makes counted by the path that made it, so a node's `cluster/members/`
//! reads can be told apart. A role that reads a lease straight from the
//! store (a takeover's predecessors, a repair, a boot's check) is not
//! counted here, nor is the read a swap makes on its own when the store
//! has not seen the generation it swaps from. Totals since the node started; a rate is two samples
//! apart.

use std::sync::atomic::{AtomicU64, Ordering};

use oss_format::{NodeLease, decode_members};

use super::membership::Membership;
use crate::error::ClusterError;

/// Why a members register was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseRead {
    /// A refresh by the digest writer, of a lease whose held copy it did
    /// not keep.
    Writer,
    /// A refresh, of a lease whose held copy ran down.
    RunDown,
    /// A refresh, of a listed lease with no held copy.
    Unheld,
    /// A refresh, of a lease named to it (a suspect or a newcomer) that
    /// the index does not list.
    Named,
    /// A refresh, of a lease it found dead (run out or revoked) last time.
    Dead,
    /// A refresh, of a dead lease whose held copy stood in for it until
    /// this node found it may reap its owner.
    Reap,
    /// A caller asking for one lease ([`Membership::read`]).
    Direct,
    /// A revocation's check of a dead or judged lease, before or after its
    /// swap.
    Revoke,
    /// This node's own lease: a renewal's conflict, a release.
    Own,
    /// A reaper's swap that forgets a dead node's log epochs.
    Forget,
    /// The members index.
    Index,
    /// The digest.
    Digest,
    /// The verdict register, for a slot.
    Verdict,
    /// A page of a refresh's listing of the leases with their values.
    Listing,
}

/// Every reason, in the order [`LeaseReadCounts::named`] gives them.
const ALL: [(LeaseRead, &str); 14] = [
    (LeaseRead::Writer, "writer"),
    (LeaseRead::RunDown, "run_down"),
    (LeaseRead::Unheld, "unheld"),
    (LeaseRead::Named, "named"),
    (LeaseRead::Dead, "dead"),
    (LeaseRead::Reap, "reap"),
    (LeaseRead::Direct, "direct"),
    (LeaseRead::Revoke, "revoke"),
    (LeaseRead::Own, "own"),
    (LeaseRead::Forget, "forget"),
    (LeaseRead::Index, "index"),
    (LeaseRead::Digest, "digest"),
    (LeaseRead::Verdict, "verdict"),
    (LeaseRead::Listing, "listing"),
];

/// What happened to the fleet views this node pulled from peers and
/// answered (`serverless.lease.peer_view`), in the order
/// [`LeaseReadCounts::views`] gives them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewCount {
    /// A pulled view taken.
    Taken,
    /// A pulled view refused, and the next pull or the store asked.
    Refused,
    /// A pull that no peer answered.
    Unanswered,
    /// The ages of the views taken, in millis, summed: over `Taken`, the
    /// mean age of a view taken.
    TakenAgeMillis,
    /// Views this node answered to a peer's pull.
    Served,
}

/// Every view count, in the order [`LeaseReadCounts::views`] gives them.
const VIEWS: [(ViewCount, &str); 5] = [
    (ViewCount::Taken, "taken"),
    (ViewCount::Refused, "refused"),
    (ViewCount::Unanswered, "unanswered"),
    (ViewCount::TakenAgeMillis, "taken_age_millis"),
    (ViewCount::Served, "served"),
];

/// One counter a reason, and the peer view counts.
#[derive(Debug, Default)]
pub struct LeaseReadCounts {
    counts: [AtomicU64; ALL.len()],
    views: [AtomicU64; VIEWS.len()],
}

impl LeaseReadCounts {
    /// Counts one read for `why`.
    pub fn note(&self, why: LeaseRead) {
        if let Some(c) = self.counts.get(why as usize) {
            c.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// How many reads `why` made.
    #[must_use]
    pub fn count(&self, why: LeaseRead) -> u64 {
        self.counts
            .get(why as usize)
            .map_or(0, |c| c.load(Ordering::Relaxed))
    }

    /// Every reason's name and count, in a fixed order.
    #[must_use]
    pub fn named(&self) -> [(&'static str, u64); ALL.len()] {
        ALL.map(|(why, name)| (name, self.count(why)))
    }

    /// Adds `n` to the view count `what`.
    pub fn note_view(&self, what: ViewCount, n: u64) {
        if let Some(c) = self.views.get(what as usize) {
            c.fetch_add(n, Ordering::Relaxed);
        }
    }

    /// Every view count's name and value, in a fixed order.
    #[must_use]
    pub fn views(&self) -> [(&'static str, u64); VIEWS.len()] {
        VIEWS.map(|(what, name)| {
            let n = self
                .views
                .get(what as usize)
                .map_or(0, |c| c.load(Ordering::Relaxed));
            (name, n)
        })
    }
}

impl Membership {
    /// What this node's members register reads were for.
    #[must_use]
    pub fn lease_reads(&self) -> std::sync::Arc<LeaseReadCounts> {
        std::sync::Arc::clone(&self.reads)
    }

    /// Reads the lease at `key` through `buf` for `why`: its generation and
    /// lease.
    pub(super) fn read_lease(
        &self,
        key: &str,
        buf: &mut [u8],
        why: LeaseRead,
    ) -> Result<Option<(u64, NodeLease)>, ClusterError> {
        self.reads.note(why);
        let Some(read) = self.store.read(key, buf)? else {
            return Ok(None);
        };
        let lease = NodeLease::parse(buf.get(..read.len).unwrap_or_default())?;
        Ok(Some((read.generation, lease)))
    }

    /// Reads the members index through `buf`: its generation and ids.
    pub(super) fn read_index(
        &self,
        buf: &mut [u8],
    ) -> Result<Option<(u64, Vec<String>)>, ClusterError> {
        self.reads.note(LeaseRead::Index);
        let Some(read) = self.store.read(&self.index_key, buf)? else {
            return Ok(None);
        };
        let ids = decode_members(buf.get(..read.len).unwrap_or_default())?;
        Ok(Some((read.generation, ids)))
    }
}

#[cfg(test)]
mod tests {
    use super::{ALL, LeaseRead, LeaseReadCounts, VIEWS, ViewCount};

    #[test]
    fn each_reason_counts_apart_in_order() {
        let counts = LeaseReadCounts::default();
        for (at, (why, _)) in ALL.iter().enumerate() {
            assert_eq!(*why as usize, at, "{why:?} out of place");
            for _ in 0..=at {
                counts.note(*why);
            }
        }
        assert_eq!(counts.count(LeaseRead::Writer), 1);
        assert_eq!(counts.count(LeaseRead::Verdict), 13);
        let named = counts.named();
        assert_eq!(named.first(), Some(&("writer", 1)));
        assert_eq!(named.get(5), Some(&("reap", 6)));
        assert_eq!(named.last(), Some(&("listing", 14)));
    }

    #[test]
    fn each_view_count_adds_apart_in_order() {
        let counts = LeaseReadCounts::default();
        for (at, (what, _)) in VIEWS.iter().enumerate() {
            assert_eq!(*what as usize, at, "{what:?} out of place");
        }
        counts.note_view(ViewCount::Taken, 2);
        counts.note_view(ViewCount::TakenAgeMillis, 7_000);
        counts.note_view(ViewCount::Served, 1);
        assert_eq!(
            counts.views(),
            [
                ("taken", 2),
                ("refused", 0),
                ("unanswered", 0),
                ("taken_age_millis", 7_000),
                ("served", 1)
            ]
        );
    }
}
