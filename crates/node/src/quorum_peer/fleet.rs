//! The quorum log's peers as this node's leases show them
//! (docs/specs/ebs-quorum-writer W5, W7): live nodes advertising an open
//! replica, with their zones. Read from memory, never a request.

use std::sync::Arc;

use oss_cluster::zones;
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
        Box::new(move |node: &str| {
            let now = clock();
            leases
                .current()
                .iter()
                .find(|l| l.node_id == node && !l.is_expired_at(now))
                .and_then(PeerProcess::of)
        })
    }
}

impl Peers for LeasePeers {
    fn own_zone(&self) -> Option<String> {
        // ALLOC: one zone name a lookup.
        zones::zone_of(&self.leases.current(), &self.node_id).map(str::to_owned)
    }

    fn candidates(&self) -> Vec<Candidate> {
        let now = (self.clock)();
        self.leases
            .current()
            .iter()
            .filter(|l| l.quorum && l.node_id != self.node_id && !l.is_expired_at(now))
            .filter_map(|l| {
                // ALLOC: one zone a live replica, bounded by the fleet.
                let zone = l.zone()?.to_owned();
                Some(Candidate {
                    // ALLOC: one id a live replica, bounded by the fleet.
                    node_id: l.node_id.clone(),
                    zone,
                })
            })
            // ALLOC: one candidate a live replica, bounded by the fleet.
            .collect()
    }
}
