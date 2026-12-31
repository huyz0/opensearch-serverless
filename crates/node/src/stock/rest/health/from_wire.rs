//! A health request a Java node forwarded to this node as its manager
//! (`cluster:monitor/health`), read into the same [`Ask`] the local REST
//! read builds, and checked against one state.

use std::time::Duration;

use oss_stock_cluster_state::ClusterState;
use oss_stock_wire::cluster_health::{ClusterHealthRequest, level};
use oss_stock_wire::common::TimeValue;

use super::compute::{self, Level, Status};
use super::{ActiveShards, Ask, Nodes, evaluate};

/// `WildcardStates` bits for closed and hidden indices: with both, `*`
/// names every index, as `_all` does.
const CLOSED_AND_HIDDEN: u8 = 0b110;
/// `Priority.LANGUID`'s value, the last.
const LANGUID: u8 = 5;
/// The `ignore_unavailable` option's bit.
const IGNORE_UNAVAILABLE: u8 = 0b1;

/// One check of a forwarded request against one state.
pub(crate) struct Checked {
    /// The health at the request's level.
    pub(crate) health: compute::StateHealth,
    /// The answer's status: the health's, or red for a missing index.
    pub(crate) status: Status,
    /// Whether every wait the request asks for holds.
    pub(crate) done: bool,
}

impl Ask {
    /// `request` as a wait over the leader's states.
    ///
    /// # Errors
    ///
    /// What this node does not answer, named: an awareness-attributes
    /// level, strict index options, a `wait_for_nodes` Java cannot parse.
    pub(crate) fn from_wire(request: &ClusterHealthRequest) -> Result<Self, String> {
        let level = match (request.level, request.apply_level_at_transport_layer) {
            (level::AWARENESS_ATTRIBUTES, _) => {
                return Err(
                    "the Rust cluster manager does not serve awareness_attributes health yet"
                        .to_owned(),
                );
            }
            // Without the level applied the manager answers every shard.
            (_, false) | (level::SHARDS, true) => Level::Shards,
            (level::INDICES, true) => Level::Indices,
            _ => Level::Cluster,
        };
        if request.options.options & IGNORE_UNAVAILABLE == 0 {
            return Err(
                "the Rust cluster manager does not serve health with ignore_unavailable=false yet"
                    .to_owned(),
            );
        }
        let status = match request.wait_for_status {
            None => None,
            Some(0) => Some(Status::Green),
            Some(1) => Some(Status::Yellow),
            Some(2) => Some(Status::Red),
            Some(other) => return Err(format!("No cluster health status for value [{other}]")),
        };
        let active = match request.wait_for_active_shards {
            -1 => ActiveShards::All,
            n if n > 0 => ActiveShards::AtLeast(n.unsigned_abs()),
            // `NONE`; Java asserts `DEFAULT` (-2) is never on a request.
            _ => ActiveShards::None,
        };
        if let Some(priority) = request.wait_for_events.filter(|p| *p > LANGUID) {
            return Err(format!("can't find priority for [{priority}]"));
        }
        let nodes = match request.wait_for_nodes.as_str() {
            "" => None,
            text => Some(Nodes::parse(text).map_err(|e| reason(&e))?),
        };
        Ok(Self {
            // ALLOC: the request's names, once per forwarded request.
            indices: request.indices.clone(),
            level,
            timeout: duration(request.timeout),
            status,
            no_relocating: request.wait_for_no_relocating_shards,
            no_initializing: request.wait_for_no_initializing_shards,
            active,
            nodes,
            // Java checks it only for a local read, which is never
            // forwarded; the leader always has a manager.
            weighed_in: false,
            human: false,
        })
    }

    /// Whether `*` names every index under the request's options.
    pub(crate) fn star_is_all(request: &ClusterHealthRequest) -> bool {
        request.options.expand_wildcards & CLOSED_AND_HIDDEN == CLOSED_AND_HIDDEN
    }

    /// How long the request may wait.
    pub(crate) fn timeout(&self) -> Duration {
        self.timeout
    }

    /// The request checked against `state`.
    ///
    /// # Errors
    ///
    /// An index expression this node does not resolve, named.
    pub(crate) fn check(&self, state: &ClusterState, star_is_all: bool) -> Result<Checked, String> {
        let evaluated = evaluate(self, state, star_is_all).map_err(|e| reason(&e))?;
        Ok(Checked {
            done: evaluated.met == self.waits(),
            health: evaluated.health,
            status: evaluated.status,
        })
    }
}

/// `TimeValue` as a duration; a negative one is none.
fn duration(value: TimeValue) -> Duration {
    const NANOS_IN: [u64; 7] = [
        1,
        1_000,
        1_000_000,
        1_000_000_000,
        60_000_000_000,
        3_600_000_000_000,
        86_400_000_000_000,
    ];
    let count = u64::try_from(value.duration).unwrap_or(0);
    let unit = NANOS_IN.get(usize::from(value.unit)).copied().unwrap_or(1);
    Duration::from_nanos(count.saturating_mul(unit))
}

fn reason(error: &oss_rest::RestError) -> String {
    error.as_exception().map_or_else(
        || "a health request this node cannot answer".to_owned(),
        |e| e.reason().to_owned(),
    )
}

#[cfg(test)]
#[path = "from_wire_tests.rs"]
pub(crate) mod tests;
