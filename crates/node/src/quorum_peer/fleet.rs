//! The quorum log's peers as this node's leases show them
//! (docs/specs/ebs-quorum-writer W5, W7): live nodes advertising an open
//! replica, with their zones. Read from memory, never a request.

use std::sync::{Arc, Mutex, PoisonError};

use oss_cluster::zones;
use oss_format::NodeLease;
use oss_writer::log::quorum::{Candidate, Peers};

use super::{LeaseOf, PeerProcess};
use crate::push_link::Leases;

/// The most leases [`Fresh`] keeps; past it, it starts again empty.
const MAX_FRESH: usize = 64;

/// Leases read one by one, past the view: a peer that restarted answers
/// with a new process while the view, read from a digest, still names the
/// old one until that lease runs out (docs/specs/ebs-quorum-writer W5).
#[derive(Default)]
pub struct Fresh(Mutex<Vec<NodeLease>>);

impl Fresh {
    /// Keeps `lease` in place of any kept lease of its node.
    pub fn put(&self, lease: NodeLease) {
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        kept.retain(|l| l.node_id != lease.node_id);
        if kept.len() >= MAX_FRESH {
            kept.clear();
        }
        // ALLOC: one lease, at most MAX_FRESH kept.
        kept.push(lease);
    }

    /// The kept lease of `node`, if any.
    fn of(&self, node: &str) -> Option<NodeLease> {
        let kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        // ALLOC: one lease a lookup that finds one.
        kept.iter().find(|l| l.node_id == node).cloned()
    }
}

/// Milliseconds as leases count them.
pub type LeaseClock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// The live leases, as a writer of the quorum log picks its peers from.
pub struct LeasePeers {
    node_id: String,
    leases: Arc<dyn Leases>,
    clock: LeaseClock,
}

impl LeasePeers {
    /// The peers node `node_id` may pick, from `leases` at `clock`.
    #[must_use]
    pub fn new(node_id: &str, leases: Arc<dyn Leases>, clock: LeaseClock) -> Self {
        Self {
            // ALLOC: once a node.
            node_id: node_id.to_owned(),
            leases,
            clock,
        }
    }

    /// The live process a node id names, for the transport peer: an
    /// expired or revoked lease names none.
    #[must_use]
    pub fn process_of(leases: Arc<dyn Leases>, clock: LeaseClock) -> Box<LeaseOf> {
        Self::process_of_asking(leases, clock, Box::new(|| {}))
    }

    /// As [`Self::process_of`], calling `ask` each time this view holds a
    /// node's lease but none live (docs/specs/ebs-own-reopen D): the copies
    /// may have lapsed only in this view while the store was out, so the
    /// node asks for a membership refresh at its next lease tick, one flag
    /// however often. A node the view does not list asks nothing.
    #[must_use]
    pub fn process_of_asking(
        leases: Arc<dyn Leases>,
        clock: LeaseClock,
        ask: Box<dyn Fn() + Send + Sync>,
    ) -> Box<LeaseOf> {
        Self::process_of_fresh(leases, clock, ask, Arc::new(Fresh::default()))
    }

    /// As [`Self::process_of_asking`], `fresh`'s lease of a node counted
    /// with the view's copies. Of the live copies, the latest expiry names
    /// the process: a restarted node is listed twice until its old
    /// process's lease runs out.
    #[must_use]
    pub fn process_of_fresh(
        leases: Arc<dyn Leases>,
        clock: LeaseClock,
        ask: Box<dyn Fn() + Send + Sync>,
        fresh: Arc<Fresh>,
    ) -> Box<LeaseOf> {
        Box::new(move |node: &str| {
            let now = clock();
            let view = leases.current();
            let mut copies = view.iter().filter(|l| l.node_id == node);
            let read = fresh.of(node);
            let found = copies
                .clone()
                .chain(read.as_ref())
                .filter(|l| !l.is_expired_at(now))
                .max_by_key(|l| l.expires_at_millis)
                .and_then(PeerProcess::of);
            if found.is_none() && copies.next().is_some() {
                ask();
            }
            found
        })
    }
}

impl Peers for LeasePeers {
    fn own_zone(&self) -> Option<String> {
        // ALLOC: one zone name a lookup.
        zones::zone_of(&self.leases.current(), &self.node_id).map(str::to_owned)
    }

    /// Live zoned nodes other than this one, not draining, that advertise
    /// an open replica; and when those span fewer than the two other zones an
    /// epoch needs, live nodes of the zones missing that advertise none
    /// yet, after them: a peer that just started has its replica open
    /// seconds before other nodes' lease views say so, and the incarnation
    /// call each is asked is what tells (a node with no replica answers
    /// `Off` and is passed over).
    fn candidates(&self) -> Vec<Candidate> {
        let now = (self.clock)();
        let view = self.leases.current();
        let own = zones::zone_of(&view, &self.node_id);
        let candidate = |l: &NodeLease| {
            // ALLOC: one zone and one id a live replica, bounded by the fleet.
            l.zone().map(|zone| Candidate {
                node_id: l.node_id.clone(),
                zone: zone.to_owned(),
            })
        };
        let pick = Pick::of(&view, &self.node_id, own, now);
        // ALLOC: one candidate a live replica, bounded by the fleet.
        let mut found: Vec<Candidate> = view
            .iter()
            .filter(|l| pick.flagged(l))
            .filter_map(candidate)
            .collect();
        if pick.fallback {
            // ALLOC: the unflagged live nodes of zones with no flagged one, bounded by the fleet.
            let more: Vec<Candidate> = view
                .iter()
                .filter(|l| pick.unflagged(&view, l))
                .filter_map(candidate)
                .collect();
            found.extend(more);
        }
        found
    }

    /// As [`Self::candidates`] lists them, with no list built: two passes
    /// over the lease view.
    fn listed(&self, nodes: [&str; 2]) -> [bool; 2] {
        let now = (self.clock)();
        let view = self.leases.current();
        let own = zones::zone_of(&view, &self.node_id);
        let pick = Pick::of(&view, &self.node_id, own, now);
        nodes.map(|node| {
            view.iter().filter(|l| l.node_id == node).any(|l| {
                l.zone().is_some()
                    && (pick.flagged(l) || (pick.fallback && pick.unflagged(&view, l)))
            })
        })
    }

    /// The zone of `node` while it has a live lease, draining or not.
    fn zone_of(&self, node: &str) -> Option<String> {
        let now = (self.clock)();
        self.leases
            .current()
            .iter()
            .filter(|l| l.node_id == node && !l.revoked && !l.is_expired_at(now))
            // ALLOC: one zone name, a roll check at most once a roll_after.
            .find_map(|l| l.zone().map(str::to_owned))
    }
}

/// Which leases [`LeasePeers`] offers: live zoned nodes other than this
/// one, not draining (docs/specs/ebs-drain-quorum), that advertise an open
/// replica; and when those span fewer than two zones other than this
/// node's, the live unflagged nodes of the zones with none flagged.
struct Pick<'v> {
    node: &'v str,
    own: Option<&'v str>,
    now: i64,
    /// Fewer than two other zones have a flagged node.
    fallback: bool,
}

impl<'v> Pick<'v> {
    fn of(view: &'v [NodeLease], node: &'v str, own: Option<&'v str>, now: i64) -> Self {
        let mut pick = Self {
            node,
            own,
            now,
            fallback: true,
        };
        let mut first: Option<&str> = None;
        for zone in view
            .iter()
            .filter(|l| pick.flagged(l))
            .filter_map(NodeLease::zone)
        {
            if Some(zone) == own || first == Some(zone) {
                continue;
            }
            if first.is_some() {
                pick.fallback = false;
                break;
            }
            first = Some(zone);
        }
        pick
    }

    /// Live, not this node, not revoked, not draining.
    fn live(&self, l: &NodeLease) -> bool {
        l.node_id != self.node && !l.revoked && !l.is_expired_at(self.now) && l.drain.is_none()
    }

    fn flagged(&self, l: &NodeLease) -> bool {
        self.live(l) && l.quorum
    }

    /// A live unflagged node of a zone, not this node's, with no flagged
    /// node.
    fn unflagged(&self, view: &[NodeLease], l: &NodeLease) -> bool {
        self.live(l)
            && !l.quorum
            && l.zone().is_some_and(|z| {
                Some(z) != self.own && !view.iter().any(|o| self.flagged(o) && o.zone() == Some(z))
            })
    }
}
