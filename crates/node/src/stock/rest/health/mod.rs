//! `GET _cluster/health[/{index}]?local=true` from this node's applied
//! state, as `TransportClusterHealthAction` answers it on a node that is not
//! the cluster manager; without `local=true` the request is forwarded.

pub(crate) mod compute;
mod from_wire;
mod render;

use std::time::{Duration, Instant};

use oss_rest::{Request, RestError};
use oss_stock_cluster_state::ClusterState;

use super::super::committed::Committed;
use super::params;
use super::resolve::{Resolved, resolve};
pub(crate) use compute::{Level, Status};
pub(crate) use from_wire::Checked;
#[cfg(test)]
pub(crate) use from_wire::tests::request as from_wire_request;

/// The query parameters `RestClusterHealthAction` reads, plus
/// `IndicesOptions.fromRequest`'s.
pub(crate) const PARAMS: &[&str] = &[
    "local",
    "ensure_node_weighed_in",
    "cluster_manager_timeout",
    "master_timeout",
    "timeout",
    "awareness_attribute",
    "level",
    "wait_for_status",
    "wait_for_no_relocating_shards",
    "wait_for_no_initializing_shards",
    "wait_for_relocating_shards",
    "wait_for_active_shards",
    "wait_for_nodes",
    "wait_for_events",
    "expand_wildcards",
    "ignore_unavailable",
    "allow_no_indices",
    "ignore_throttled",
];

/// `ClusterHealthRequest`'s default timeout.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// `ActiveShardCount` as a health wait reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveShards {
    None,
    All,
    AtLeast(u32),
}

/// `wait_for_nodes`: a comparison and a count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Nodes {
    Ge(i32),
    Le(i32),
    Gt(i32),
    Lt(i32),
    Eq(i32),
}

impl Nodes {
    fn parse(text: &str) -> Result<Self, RestError> {
        // `Integer.parseInt`.
        let number = |s: &str| {
            s.parse::<i32>().map_err(|_| {
                RestError::exception(
                    400,
                    oss_rest::Exception::new(
                        "number_format_exception",
                        format!("For input string: \"{s}\""),
                    ),
                )
            })
        };
        // `substring(3, length - 1)`: Java drops the last character,
        // whatever it is.
        fn inner<'t>(s: &'t str, prefix: &str) -> Option<&'t str> {
            let rest = s.strip_prefix(prefix)?;
            let mut chars = rest.chars();
            chars.next_back()?;
            Some(chars.as_str())
        }
        Ok(if let Some(n) = text.strip_prefix(">=") {
            Self::Ge(number(n)?)
        } else if let Some(n) = inner(text, "ge(") {
            Self::Ge(number(n)?)
        } else if let Some(n) = text.strip_prefix("<=") {
            Self::Le(number(n)?)
        } else if let Some(n) = inner(text, "le(") {
            Self::Le(number(n)?)
        } else if let Some(n) = text.strip_prefix('>') {
            Self::Gt(number(n)?)
        } else if let Some(n) = inner(text, "gt(") {
            Self::Gt(number(n)?)
        } else if let Some(n) = text.strip_prefix('<') {
            Self::Lt(number(n)?)
        } else if let Some(n) = inner(text, "lt(") {
            Self::Lt(number(n)?)
        } else {
            Self::Eq(number(text)?)
        })
    }

    fn holds(self, nodes: u32) -> bool {
        let nodes = i64::from(nodes);
        match self {
            Self::Ge(n) => nodes >= i64::from(n),
            Self::Le(n) => nodes <= i64::from(n),
            Self::Gt(n) => nodes > i64::from(n),
            Self::Lt(n) => nodes < i64::from(n),
            Self::Eq(n) => nodes == i64::from(n),
        }
    }
}

/// A parsed local health request.
#[derive(Debug, Clone)]
pub(crate) struct Ask {
    indices: Vec<String>,
    level: Level,
    timeout: Duration,
    status: Option<Status>,
    no_relocating: bool,
    no_initializing: bool,
    active: ActiveShards,
    nodes: Option<Nodes>,
    weighed_in: bool,
    human: bool,
}

fn enum_constant(class: &str, value: &str) -> RestError {
    RestError::illegal_argument(format!(
        "No enum constant {class}.{}",
        value.to_ascii_uppercase()
    ))
}

impl Ask {
    /// Reads `req` as `RestClusterHealthAction.fromRequest` does.
    ///
    /// # Errors
    ///
    /// A value Java refuses; an awareness-attributes level or indices
    /// options, which this node does not answer locally, named.
    pub(crate) fn read(req: &Request<'_>) -> Result<Self, RestError> {
        req.check_query_params(&[])?;
        params::manager_timeout(req)?;
        for option in [
            "expand_wildcards",
            "ignore_unavailable",
            "allow_no_indices",
            "ignore_throttled",
        ] {
            if req.param(option).is_some() {
                return Err(RestError::illegal_argument(format!(
                    "this node does not resolve [{option}] for a local health read: send it without local=true or to a Java node"
                )));
            }
        }
        let weighed_in = params::boolean(req, "ensure_node_weighed_in", false)?;
        let timeout = match req.param("timeout") {
            Some(t) => Duration::from_millis(crate::time_value::time_millis("timeout", &t)?),
            None => DEFAULT_TIMEOUT,
        };
        let level = match req.param("level").as_deref() {
            Some("indices") => Level::Indices,
            Some("shards") => Level::Shards,
            Some("awareness_attributes") => {
                return Err(RestError::illegal_argument(
                    "this node does not answer awareness_attributes health for a local read: send it without local=true or to a Java node",
                ));
            }
            _ => Level::Cluster,
        };
        let status = match req.param("wait_for_status") {
            None => None,
            Some(s) => Some(Status::parse(&s).ok_or_else(|| {
                enum_constant("org.opensearch.cluster.health.ClusterHealthStatus", &s)
            })?),
        };
        let no_relocating = params::boolean(req, "wait_for_no_relocating_shards", false)?;
        let no_initializing = params::boolean(req, "wait_for_no_initializing_shards", false)?;
        if req.param("wait_for_relocating_shards").is_some() {
            return Err(RestError::illegal_argument(
                "wait_for_relocating_shards has been removed, use wait_for_no_relocating_shards [true/false] instead",
            ));
        }
        let active = match req.param("wait_for_active_shards").as_deref() {
            None => ActiveShards::None,
            Some("all") => ActiveShards::All,
            Some(n) => match n.parse::<i32>() {
                Ok(0) => ActiveShards::None,
                Ok(v) if v > 0 => ActiveShards::AtLeast(v.unsigned_abs()),
                Ok(_) => {
                    return Err(RestError::illegal_argument(
                        "shard count cannot be a negative value",
                    ));
                }
                Err(_) => {
                    return Err(RestError::illegal_argument(format!(
                        "cannot parse ActiveShardCount[{n}]"
                    )));
                }
            },
        };
        let nodes = match req.param("wait_for_nodes").as_deref() {
            None | Some("") => None,
            Some(n) => Some(Nodes::parse(n)?),
        };
        if let Some(events) = req.param("wait_for_events") {
            // On a member the local task queue is empty, so the wait for
            // events ends at once; only the value is checked.
            if !["IMMEDIATE", "URGENT", "HIGH", "NORMAL", "LOW", "LANGUID"]
                .contains(&events.to_ascii_uppercase().as_str())
            {
                return Err(enum_constant("org.opensearch.common.Priority", &events));
            }
        }
        Ok(Self {
            indices: params::names(req, "index"),
            level,
            timeout,
            status,
            no_relocating,
            no_initializing,
            active,
            nodes,
            weighed_in,
            human: params::boolean(req, "human", false)?,
        })
    }

    /// How many waits the request asks for (`getWaitCount`).
    fn waits(&self) -> usize {
        [
            self.status.is_some(),
            self.no_relocating,
            self.no_initializing,
            self.active != ActiveShards::None,
            self.nodes.is_some(),
            !self.indices.is_empty(),
        ]
        .iter()
        .filter(|w| **w)
        .count()
    }
}

/// One evaluation of the request against one state.
struct Evaluated {
    health: compute::StateHealth,
    status: Status,
    met: usize,
}

/// `clusterHealth` then `prepareResponse`.
fn evaluate(ask: &Ask, state: &ClusterState, star_is_all: bool) -> Result<Evaluated, RestError> {
    let Resolved { indices, missing } = resolve(state, &ask.indices, star_is_all)?;
    let health = compute::health(state, &indices, ask.level);
    let mut status = health.status;
    let mut met = 0usize;
    if ask.status.is_some_and(|s| status <= s) {
        met = met.saturating_add(1);
    }
    if ask.no_relocating && health.counts.relocating == 0 {
        met = met.saturating_add(1);
    }
    if ask.no_initializing && health.counts.initializing == 0 {
        met = met.saturating_add(1);
    }
    match ask.active {
        ActiveShards::None => {}
        ActiveShards::All => {
            if health.counts.unassigned == 0 && health.counts.initializing == 0 {
                met = met.saturating_add(1);
            }
        }
        ActiveShards::AtLeast(n) => {
            if health.counts.active >= n {
                met = met.saturating_add(1);
            }
        }
    }
    if !ask.indices.is_empty() {
        if missing.is_empty() {
            met = met.saturating_add(1);
        } else {
            status = Status::Red;
        }
    }
    if ask.nodes.is_some_and(|n| n.holds(health.nodes)) {
        met = met.saturating_add(1);
    }
    Ok(Evaluated {
        health,
        status,
        met,
    })
}

/// The refusal before this node has applied any state.
pub(crate) fn no_state() -> RestError {
    RestError::exception(
        503,
        oss_rest::Exception::new(
            "cluster_block_exception",
            "this node has applied no cluster state yet",
        ),
    )
}

/// Answers `ask` from the states `committed` holds, waiting as Java's
/// cluster-state observer does (`executeHealth`); returns the HTTP status
/// and the body. A wait holds one of `waiters`.
///
/// # Errors
///
/// No state applied yet; an index expression this node does not resolve;
/// no manager while `ensure_node_weighed_in` asks for one; every wait slot
/// taken.
pub(crate) fn answer(
    ask: &Ask,
    committed: &Committed,
    waiters: &super::Waiters,
) -> Result<(u16, Vec<u8>), RestError> {
    let deadline = super::deadline(ask.timeout);
    let waits = ask.waits();
    let mut seen = super::view::now(committed);
    let first = seen.state.clone().ok_or_else(no_state)?;
    let evaluated = evaluate(ask, &first, true)?;
    if ask.timeout.is_zero() {
        let timed_out = evaluated.met != waits;
        return Ok(respond(ask, &first, &evaluated, timed_out));
    }
    if evaluated.met == waits {
        // Java checks the manager only when the first state already holds.
        if ask.weighed_in && !evaluated.health.has_manager {
            return Err(RestError::exception(
                503,
                oss_rest::Exception::new(
                    "cluster_manager_not_discovered_exception",
                    "cluster-manager not discovered",
                ),
            ));
        }
        return Ok(respond(ask, &first, &evaluated, false));
    }
    let _permit = waiters.hold()?;
    loop {
        let next = super::view::changed(committed, seen.seq, deadline);
        let changed = next.seq != seen.seq;
        seen = next;
        let state = seen.state.clone().ok_or_else(no_state)?;
        let evaluated = evaluate(ask, &state, true)?;
        if evaluated.met == waits {
            return Ok(respond(ask, &state, &evaluated, false));
        }
        if !changed || Instant::now() >= deadline {
            return Ok(respond(ask, &state, &evaluated, true));
        }
    }
}

/// The status and body for one evaluation.
fn respond(
    ask: &Ask,
    state: &ClusterState,
    evaluated: &Evaluated,
    timed_out: bool,
) -> (u16, Vec<u8>) {
    let body = render::render(&render::Answer {
        cluster: &state.cluster_name,
        health: &evaluated.health,
        status: evaluated.status,
        timed_out,
        level: ask.level,
        human: ask.human,
    });
    (if timed_out { 408 } else { 200 }, body)
}
