//! `ReplicaAfterPrimaryActiveAllocationDecider`: a replica waits for an
//! active primary.
//!
//! Ported from
//! `routing/allocation/decider/ReplicaAfterPrimaryActiveAllocationDecider.java`
//! at 3.10.0.

use super::{Answer, Decider};
use crate::allocation::RoutingAllocation;
use crate::copy::Copy;
use crate::decision::Kind;
use crate::nodes::RoutingNode;

const NAME: &str = "replica_after_primary_active";

/// The replica-after-primary decider.
pub struct ReplicaAfterPrimaryActive;

impl Decider for ReplicaAfterPrimaryActive {
    fn can_allocate_on(
        &self,
        copy: &Copy,
        _node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        self.can_allocate(copy, round)
    }

    fn can_allocate(&self, copy: &Copy, round: &RoutingAllocation<'_>) -> Answer {
        if copy.primary() {
            return Ok(round.decision(Kind::Yes, NAME, || {
                "shard is primary and can be allocated".to_owned()
            }));
        }
        let active = round
            .routing_nodes()
            .assigned_copies(&copy.shard)
            .iter()
            .any(|c| c.primary() && c.active());
        if active {
            return Ok(round.decision(Kind::Yes, NAME, || {
                "primary shard for this replica is already active".to_owned()
            }));
        }
        let search_only_index = round
            .index(&copy.shard)?
            .settings
            .get("index.blocks.search_only")
            .is_some_and(|v| v.eq_ignore_ascii_case("true"));
        if copy.search_only() && search_only_index {
            return Ok(round.decision(Kind::Yes, NAME, || {
                "search only: both shard and index are marked search-only".to_owned()
            }));
        }
        Ok(round.decision(Kind::No, NAME, || {
            "primary shard for this replica is not yet active".to_owned()
        }))
    }
}
