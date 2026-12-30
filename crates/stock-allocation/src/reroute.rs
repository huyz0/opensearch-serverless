//! `AllocationService.reroute`: replica counts auto-expanded first, then
//! the delay markers whose time is up are cleared, the unassigned copies
//! sorted by priority, the gateway allocators place copies with data on
//! disk, and the balanced allocator places, moves and balances the rest.
//!
//! Ported from `AllocationService.java` at 3.10.0 (`reroute`,
//! `removeDelayMarkers`, `allocateExistingUnassignedShards`).

use oss_stock_cluster_state::ClusterState;

use crate::Clock;
use crate::allocation::RoutingAllocation;
use crate::auto_expand;
use crate::balancer::{self, Tools, priorities, priority_cmp};
use crate::changes::Changes;
use crate::deciders::Deciders;
use crate::delay::DelayClock;
use crate::error::AllocationError;
use crate::gateway;
use crate::nodes::RoutingNodes;
use crate::service::{AllocationService, Host, Outcome, build_result, finish, guard, unchanged};

impl AllocationService {
    /// `AllocationService.adaptAutoExpandReplicas` alone, as Java's join
    /// task calls it without a reroute: the state with every auto-expanded
    /// replica count adapted, or `None` when none changes.
    ///
    /// # Errors
    ///
    /// A decider's error, a range that does not parse, or
    /// [`AllocationError::Unsupported`] for a search replica count the
    /// range would change.
    pub fn adapt_auto_expand_replicas(
        &self,
        state: &ClusterState,
        delays: &DelayClock,
        clock: &Clock,
    ) -> Result<Option<ClusterState>, AllocationError> {
        auto_expand::adapt(state, &self.node_settings, delays, clock)
    }

    /// The round of [`Self::reroute`].
    fn reroute_once(
        &self,
        state: &ClusterState,
        host: &mut Host<'_>,
    ) -> Result<Outcome, AllocationError> {
        guard(state)?;
        let fixed = auto_expand::adapt(state, &self.node_settings, host.delays, host.clock)?;
        let base = fixed.as_ref().unwrap_or(state);
        let mut nodes = RoutingNodes::new(base, host.delays, host.clock.nanos)?;
        nodes.shuffle_unassigned(host.random);
        let mut round =
            RoutingAllocation::owning(nodes, base, &self.node_settings, host.clock.nanos)
                .with_cluster_info(host.cluster_info);
        let mut changes = Changes::default();
        self.reroute_round(&mut round, &mut changes, host)?;
        if fixed.is_none() && !changes.changed() {
            return Ok(unchanged(host.delays));
        }
        let nodes = round.into_routing_nodes();
        build_result(base, &base.metadata, &nodes, &changes)
    }

    /// `reroute(state, reason)`: `None` as the next state when nothing
    /// moved.
    ///
    /// # Errors
    ///
    /// A decider's error, a setting that does not parse, or
    /// [`AllocationError::Unsupported`] for what is not ported yet (a
    /// search replica count auto-expand would change, a restore, a migration to a remote store,
    /// remote-capable indices).
    pub fn reroute(
        &self,
        state: &ClusterState,
        host: &mut Host<'_>,
    ) -> Result<Outcome, AllocationError> {
        let outcome = self.reroute_once(state, host);
        finish(outcome, host.gateway)
    }

    /// `reroute(allocation)`.
    pub(crate) fn reroute_round(
        &self,
        round: &mut RoutingAllocation<'_>,
        changes: &mut Changes,
        host: &mut Host<'_>,
    ) -> Result<(), AllocationError> {
        let state = round.state();
        if let Some(dead) = round
            .routing_nodes()
            .node_ids_in_java_order()
            .into_iter()
            .find(|id| {
                !state
                    .nodes
                    .nodes
                    .get(id)
                    .is_some_and(|n| n.roles.iter().any(|r| r.can_contain_data))
            })
        {
            return Err(AllocationError::inconsistent(format!(
                "node [{dead}] left the cluster: disassociate dead nodes first"
            )));
        }
        self.remove_delay_markers(
            &state.metadata,
            round.routing_nodes_mut(),
            changes,
            host.clock,
        )?;
        // ALLOC: the unassigned copies, bounded by the routing table.
        let unassigned: Vec<_> = round.routing_nodes().unassigned().to_vec();
        let keys = priorities(round, &unassigned)?;
        round
            .routing_nodes_mut()
            .sort_unassigned_by(|a, b| priority_cmp(a, b, &keys));
        if self.allocators {
            let deciders = Deciders::stock();
            let mut tools = Tools {
                changes,
                ids: host.ids,
                random: host.random,
            };
            if !self.no_gateway {
                gateway::allocate_existing(
                    round,
                    &deciders,
                    &mut tools,
                    host.gateway,
                    host.clock.millis,
                )?;
            }
            balancer::allocate(round, &deciders, &mut tools)?;
        }
        Ok(())
    }
}
