//! The quorum log's peers as this node's leases show them
//! (docs/specs/ebs-quorum-writer W5, W7): live nodes advertising an open
//! replica, with their zones. Read from memory, never a request.

use std::sync::Arc;

use oss_cluster::zones;
use oss_format::NodeLease;
use oss_writer::log::quorum::{Candidate, Peers};

use super::{LeaseOf, PeerProcess};
use crate::push_link::Leases;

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
        Box::new(move |node: &str| {
            let now = clock();
            let view = leases.current();
            let mut copies = view.iter().filter(|l| l.node_id == node);
            let found = copies
                .clone()
                .find(|l| !l.is_expired_at(now))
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

    /// Live zoned nodes other than this one that advertise an open
    /// replica; and when those span fewer than the two other zones an
    /// epoch needs, live nodes of the zones missing that advertise none
    /// yet, after them: a peer that just started has its replica open
    /// seconds before other nodes' lease views say so, and the incarnation
    /// call each is asked is what tells (a node with no replica answers
    /// `Off` and is passed over).
    fn candidates(&self) -> Vec<Candidate> {
        let now = (self.clock)();
        let view = self.leases.current();
        let own = zones::zone_of(&view, &self.node_id);
        let live =
            |l: &&NodeLease| l.node_id != self.node_id && !l.revoked && !l.is_expired_at(now);
        let candidate = |l: &NodeLease| {
            // ALLOC: one zone and one id a live replica, bounded by the fleet.
            l.zone().map(|zone| Candidate {
                node_id: l.node_id.clone(),
                zone: zone.to_owned(),
            })
        };
        // ALLOC: one candidate a live replica, bounded by the fleet.
        let mut found: Vec<Candidate> = view
            .iter()
            .filter(live)
            .filter(|l| l.quorum)
            .filter_map(candidate)
            .collect();
        let flagged = |zone: &str| found.iter().any(|c| c.zone == zone);
        let mut zones_flagged: Vec<&str> = Vec::new();
        for c in &found {
            if Some(c.zone.as_str()) != own && !zones_flagged.contains(&c.zone.as_str()) {
                zones_flagged.push(&c.zone);
            }
        }
        if zones_flagged.len() >= 2 {
            return found;
        }
        // ALLOC: the unflagged live nodes of zones with no flagged one, bounded by the fleet.
        let more: Vec<Candidate> = view
            .iter()
            .filter(live)
            .filter(|l| !l.quorum && l.zone().is_some_and(|z| Some(z) != own && !flagged(z)))
            .filter_map(candidate)
            .collect();
        found.extend(more);
        found
    }
}
