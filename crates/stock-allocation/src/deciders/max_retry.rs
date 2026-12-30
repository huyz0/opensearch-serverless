//! `MaxRetryAllocationDecider`: a copy that failed to allocate
//! `index.allocation.max_retries` times (5 by default) waits for a manual
//! retry.
//!
//! Ported from `routing/allocation/decider/MaxRetryAllocationDecider.java`
//! at 3.10.0.

use super::{Answer, Decider};
use crate::allocation::RoutingAllocation;
use crate::copy::Copy;
use crate::decision::Kind;
use crate::error::AllocationError;
use crate::nodes::RoutingNode;
use crate::summary::info_summary;

const NAME: &str = "max_retry";
const MAX_RETRIES: &str = "index.allocation.max_retries";

/// The max-retry decider.
pub struct MaxRetry;

impl Decider for MaxRetry {
    fn can_allocate_on(
        &self,
        copy: &Copy,
        _node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        self.can_allocate(copy, round)
    }

    fn can_force_allocate_primary(
        &self,
        copy: &Copy,
        node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        self.can_allocate_on(copy, node, round)
    }

    fn can_allocate(&self, copy: &Copy, round: &RoutingAllocation<'_>) -> Answer {
        let Some(info) = copy.unassigned_info().filter(|i| i.failed_allocations > 0) else {
            return Ok(round.decision(Kind::Yes, NAME, || {
                "shard has no previous failures".to_owned()
            }));
        };
        let settings = &round.index(&copy.shard)?.settings;
        let max = match settings.get(MAX_RETRIES) {
            None => 5,
            Some(v) => v.parse::<i32>().ok().filter(|n| *n >= 0).ok_or_else(|| {
                AllocationError::Setting {
                    key: MAX_RETRIES.to_owned(),
                    message: format!(
                        "Failed to parse value [{v}] for setting [{MAX_RETRIES}] must be >= 0"
                    ),
                }
            })?,
        };
        let failed = info.failed_allocations;
        if failed >= max {
            return Ok(round.decision(Kind::No, NAME, || {
                format!(
                    "shard has exceeded the maximum number of retries [{max}] on failed allocation attempts - manually call [/_cluster/reroute?retry_failed=true] to retry, [{}]",
                    info_summary(info)
                )
            }));
        }
        Ok(round.decision(Kind::Yes, NAME, || {
            format!("shard has failed allocating [{failed}] times but [{max}] retries are allowed")
        }))
    }
}
