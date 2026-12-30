//! `DeploymentAllocationDecider`: no primary on a node that a deployment
//! (blue/green drain) matches by attributes.
//!
//! When a node matches several deployments, Java answers with the first
//! its `HashMap` yields; here, the first in the metadata's order.

use oss_stock_cluster_state::customs::deployments::Deployments;
use oss_stock_cluster_state::customs::value::downcast;

use super::{Answer, Decider};
use crate::allocation::RoutingAllocation;
use crate::copy::Copy;
use crate::decision::{Decision, Kind};
use crate::error::AllocationError;
use crate::nodes::RoutingNode;

const NAME: &str = "deployment";

/// The decider.
pub struct Deployment;

impl Decider for Deployment {
    fn can_allocate_on(
        &self,
        copy: &Copy,
        node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        if !copy.primary() {
            return Ok(Decision::Always);
        }
        let Some(custom) = round.state().metadata.customs.get("deployment") else {
            return Ok(Decision::Always);
        };
        let deployments = downcast::<Deployments>(custom.as_ref())
            .map_err(|e| AllocationError::inconsistent(e.to_string()))?;
        let Some(found) = &node.node else {
            return Ok(Decision::Always);
        };
        let matches = |wanted: &oss_stock_cluster_state::Map<String, String>| {
            wanted
                .iter()
                .all(|(key, value)| found.attributes.iter().any(|(k, v)| k == key && v == value))
        };
        let state = deployments
            .deployments
            .iter()
            .find(|(_, d)| matches(&d.node_attributes))
            .map(|(_, d)| d.state.clone());
        Ok(match state {
            Some(state) => round.decision(Kind::No, NAME, || {
                format!("cannot allocate primary shard to node with deployment state [{state}]")
            }),
            None => Decision::Always,
        })
    }

    fn can_remain(&self, copy: &Copy, node: &RoutingNode, round: &RoutingAllocation<'_>) -> Answer {
        self.can_allocate_on(copy, node, round)
    }
}
