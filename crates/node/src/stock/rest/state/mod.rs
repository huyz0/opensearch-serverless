//! `GET _cluster/state/{metric}[/{indices}]?local=true` from this node's
//! applied state, for the metrics it renders: `version`, `master_node`,
//! `cluster_manager_node`, `blocks`, `nodes`, `routing_table` and
//! `routing_nodes`. `metadata` (and so `_all` and no metric at all) and a
//! cluster-state custom are refused by name; without `local=true` the
//! request is forwarded.

mod render;
mod shard;

use std::time::{Duration, Instant};

use oss_rest::{Request, RestError};
use oss_stock_cluster_state::ClusterState;

use super::super::committed::Committed;
use super::resolve::resolve;
use super::{json, params};

/// The query parameters `RestClusterStateAction` reads.
pub(crate) const PARAMS: &[&str] = &[
    "local",
    "cluster_manager_timeout",
    "master_timeout",
    "wait_for_metadata_version",
    "wait_for_timeout",
    "expand_wildcards",
    "ignore_unavailable",
    "allow_no_indices",
    "ignore_throttled",
    "settings_filter",
    "flat_settings",
];

/// `ClusterStateRequest.DEFAULT_WAIT_FOR_NODE_TIMEOUT`.
const DEFAULT_WAIT: Duration = Duration::from_secs(60);

/// The metrics asked for (`ClusterState.Metric`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Metrics {
    version: bool,
    master_node: bool,
    cluster_manager_node: bool,
    blocks: bool,
    nodes: bool,
    metadata: bool,
    routing_table: bool,
    routing_nodes: bool,
    customs: bool,
}

impl Metrics {
    /// `Metric.parseString(text, true)`: unknown names are ignored.
    fn parse(text: &str) -> Self {
        let mut m = Self::default();
        for name in super::params::split(text) {
            match name {
                "_all" => {
                    return Self {
                        version: true,
                        master_node: true,
                        cluster_manager_node: true,
                        blocks: true,
                        nodes: true,
                        metadata: true,
                        routing_table: true,
                        routing_nodes: true,
                        customs: true,
                    };
                }
                "version" => m.version = true,
                "master_node" => m.master_node = true,
                "cluster_manager_node" => m.cluster_manager_node = true,
                "blocks" => m.blocks = true,
                "nodes" => m.nodes = true,
                "metadata" => m.metadata = true,
                "routing_table" => m.routing_table = true,
                "routing_nodes" => m.routing_nodes = true,
                "customs" => m.customs = true,
                _ => {}
            }
        }
        m
    }
}

fn not_local(what: &str) -> RestError {
    RestError::illegal_argument(format!(
        "this node does not render {what} for a local cluster state read: ask for other metrics, or send it without local=true or to a Java node"
    ))
}

/// A parsed local state request.
pub(crate) struct Ask {
    metrics: Metrics,
    indices: Vec<String>,
    wait_for_metadata: Option<i64>,
    wait: Duration,
}

impl Ask {
    /// Reads `req` as `RestClusterStateAction.prepareRequest` does.
    ///
    /// # Errors
    ///
    /// A value Java refuses; metadata, customs or indices options, named.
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
                return Err(not_local(&format!("[{option}]")));
            }
        }
        let metrics = Metrics::parse(req.path_param("metric").as_deref().unwrap_or("_all"));
        if metrics.metadata {
            return Err(not_local("the [metadata] metric"));
        }
        let wait_for_metadata = match req.param("wait_for_metadata_version") {
            None => None,
            Some(v) => Some(v.parse::<i64>().map_err(|_| {
                RestError::illegal_argument(format!(
                    "Failed to parse long parameter [wait_for_metadata_version] with value [{v}]"
                ))
            })?),
        };
        let wait = match req.param("wait_for_timeout") {
            Some(t) => {
                Duration::from_millis(crate::time_value::time_millis("wait_for_timeout", &t)?)
            }
            None => DEFAULT_WAIT,
        };
        let indices = params::names(req, "indices");
        let indices = if indices.len() == 1 && indices[0] == "_all" {
            Vec::new()
        } else {
            indices
        };
        Ok(Self {
            metrics,
            indices,
            wait_for_metadata,
            wait,
        })
    }
}

/// The indices of `state`'s routing table that `names` asks for, as
/// `buildResponse` builds them: the whole table, or a new one with the
/// named indices put in the order they resolve.
fn routing<'a>(
    state: &'a ClusterState,
    names: &[String],
) -> Result<render::Indices<'a>, RestError> {
    if names.is_empty() {
        return Ok(render::all_indices(&state.routing_table));
    }
    let resolved = resolve(state, names, false)?;
    let mut entries = Vec::with_capacity(resolved.indices.len());
    for name in &resolved.indices {
        if let Some(index) = state.routing_table.indices.get(name.as_str()) {
            entries.push((index.index.name.as_str(), &**index));
        }
    }
    Ok(render::indices(entries))
}

/// The body for `ask` over `state`.
fn body(ask: &Ask, state: &ClusterState, timed_out: Option<bool>) -> Result<Vec<u8>, RestError> {
    let m = ask.metrics;
    if m.customs && !state.customs.is_empty() {
        let names: Vec<&str> = state.customs.keys().map(String::as_str).collect();
        return Err(not_local(&format!("the cluster-state customs {names:?}")));
    }
    let with_nodes = m.nodes || m.master_node || m.cluster_manager_node;
    let manager = state
        .nodes
        .cluster_manager
        .as_deref()
        .filter(|_| with_nodes);
    // ALLOC: the body, bounded by the applied state's parts asked for.
    let mut out = Vec::with_capacity(1024);
    out.push(b'{');
    if let Some(t) = timed_out {
        json::boolean(&mut out, "wait_for_timed_out", t);
    }
    json::text(&mut out, "cluster_name", &state.cluster_name);
    json::text(&mut out, "cluster_uuid", &state.metadata.cluster_uuid);
    if m.version {
        json::int(&mut out, "version", state.version);
        json::text(&mut out, "state_uuid", &state.state_uuid);
    }
    let manager_field = |out: &mut Vec<u8>, name: &str| match manager {
        Some(id) => json::text(out, name, id),
        None => json::raw(out, name, "null"),
    };
    if m.master_node {
        manager_field(&mut out, "master_node");
    }
    if m.cluster_manager_node {
        manager_field(&mut out, "cluster_manager_node");
    }
    if m.blocks {
        render::blocks(&mut out, state);
    }
    if m.nodes {
        render::nodes(&mut out, state);
    }
    if m.routing_table || m.routing_nodes {
        let table = routing(state, &ask.indices)?;
        let refused = |e: render::NotRendered| not_local(&e.0);
        if m.routing_table {
            render::routing_table(&mut out, &table).map_err(refused)?;
        }
        if m.routing_nodes {
            render::routing_nodes(&mut out, state, &table, with_nodes).map_err(refused)?;
        }
    }
    out.push(b'}');
    Ok(out)
}

/// The answer when the wait for a metadata version ran out. Java builds a
/// response with no state and then fails rendering it; this answers the
/// two fields that response holds.
fn timed_out(name: &str) -> Vec<u8> {
    // ALLOC: two fields.
    let mut out = Vec::with_capacity(name.len().saturating_add(64));
    out.push(b'{');
    json::boolean(&mut out, "wait_for_timed_out", true);
    json::text(&mut out, "cluster_name", name);
    out.push(b'}');
    out
}

/// Answers `ask` from `committed`, waiting for a metadata version when
/// asked, as `TransportClusterStateAction` does; a wait holds one of
/// `waiters`.
///
/// # Errors
///
/// No state applied yet; a part this node does not render, named; every
/// wait slot taken.
pub(crate) fn answer(
    ask: &Ask,
    committed: &Committed,
    waiters: &super::Waiters,
) -> Result<Vec<u8>, RestError> {
    let mut seen = super::view::now(committed);
    let state = seen.state.clone().ok_or_else(super::health::no_state)?;
    let Some(wanted) = ask.wait_for_metadata else {
        return body(ask, &state, None);
    };
    if state.metadata.version >= wanted {
        return body(ask, &state, Some(false));
    }
    let _permit = waiters.hold()?;
    let deadline = super::deadline(ask.wait);
    loop {
        let next = super::view::changed(committed, seen.seq, deadline);
        let changed = next.seq != seen.seq;
        seen = next;
        let state = seen.state.clone().ok_or_else(super::health::no_state)?;
        if state.metadata.version >= wanted {
            return body(ask, &state, Some(false));
        }
        if !changed || Instant::now() >= deadline {
            return Ok(timed_out(&state.cluster_name));
        }
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
