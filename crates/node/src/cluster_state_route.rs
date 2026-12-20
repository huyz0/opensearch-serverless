//! `GET /_cluster/state[/{metric}[/{indices}]]`: the parts of stock's
//! cluster state this cluster holds, from the membership and the index
//! descriptors, without reading a shard.
//!
//! Follows `RestClusterStateAction` and `ClusterState#toXContent`
//! (server/src/main/java/org/opensearch/) at huyz0/OpenSearch@49f238ed
//! ([cluster-state](../../../docs/specs/cluster-state/SPEC.md)). No single
//! state is published here, so `version` is stock's unknown `-1`, the
//! state and cluster ids `_na_`, and no node is the cluster manager, as
//! `_cat/cluster_manager` says. `nodes` is the membership's last refresh
//! and costs no request. `metadata`, `blocks` and `routing_table` read the
//! indices the expression stands for as `_cat/indices` does: one descriptor
//! GET an index, one LIST a pattern, one GET more for each alias the
//! descriptors name, read once a request. Every live shard is a started
//! primary on no node, as `_cat/shards` draws it, so `routing_nodes` is
//! empty. Unknown metrics are left out, as stock leaves them.

use std::io::Write as _;
use std::sync::Arc;

use oss_doc::mapping::json::write_str;
use oss_format::NodeLease;
use oss_rest::{JSON, Length, Method, Request, Response, RestError, RouteError, Router};

use crate::cat_route::{CatService, DESCRIPTOR_BUFFER};
use crate::health_route::HealthSource;
use crate::route_util::{flag, refuse};
use cluster_state_index::Sections;

#[path = "cluster_state_index.rs"]
mod cluster_state_index;

/// What the route takes.
const PARAMS: &[&str] = &[
    "local",
    "master_timeout",
    "cluster_manager_timeout",
    "flat_settings",
    "ignore_unavailable",
    "allow_no_indices",
    "expand_wildcards",
    "wait_for_metadata_version",
    "wait_for_timeout",
];

const VERSION: u16 = 1;
const MASTER_NODE: u16 = 1 << 1;
const CLUSTER_MANAGER_NODE: u16 = 1 << 2;
pub(crate) const BLOCKS: u16 = 1 << 3;
const NODES: u16 = 1 << 4;
pub(crate) const METADATA: u16 = 1 << 5;
pub(crate) const ROUTING_TABLE: u16 = 1 << 6;
const ROUTING_NODES: u16 = 1 << 7;
const CUSTOMS: u16 = 1 << 8;
const ALL: u16 = (1 << 9) - 1;

/// Stock's metric names (`ClusterState.Metric`).
const METRICS: [(&str, u16); 9] = [
    ("version", VERSION),
    ("master_node", MASTER_NODE),
    ("cluster_manager_node", CLUSTER_MANAGER_NODE),
    ("blocks", BLOCKS),
    ("nodes", NODES),
    ("metadata", METADATA),
    ("routing_table", ROUTING_TABLE),
    ("routing_nodes", ROUTING_NODES),
    ("customs", CUSTOMS),
];

/// The metrics that read the indices.
const READS_INDICES: u16 = BLOCKS | METADATA | ROUTING_TABLE;

/// The most bytes an answer's index sections hold by default; past it the
/// request is refused rather than answered short.
const MAX_BODY: usize = 32 << 20;

/// How much more of the body is reserved each time it outgrows what is.
const RESERVE_STEP: usize = 256 << 10;

/// The answer to `_cluster/state`.
pub struct ClusterStateService {
    cat: Arc<CatService>,
    source: Arc<dyn HealthSource>,
    cluster: String,
    max_body: usize,
}

impl ClusterStateService {
    /// The answer over `cat`'s descriptors and `source`'s leases, for the
    /// cluster named `cluster`.
    #[must_use]
    pub fn new(cat: Arc<CatService>, source: Arc<dyn HealthSource>, cluster: &str) -> Self {
        Self {
            cat,
            source,
            cluster: cluster.to_owned(),
            max_body: MAX_BODY,
        }
    }

    /// This answer with its index sections refused past `bytes` (32 MiB
    /// unless set).
    #[must_use]
    pub fn with_max_body(mut self, bytes: usize) -> Self {
        self.max_body = bytes;
        self
    }

    fn handle(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        for wait in ["wait_for_metadata_version", "wait_for_timeout"] {
            if req.param(wait).is_some() {
                return Err(refuse(
                    400,
                    "illegal_argument_exception",
                    // ALLOC: error path; one message.
                    format!(
                        "[{wait}] is not supported: no single cluster state is published, \
                         so there is no version to wait for"
                    ),
                ));
            }
        }
        let metrics = metrics(req.path_param("metric").as_deref());
        let expression = match req.path_param("indices").as_deref() {
            None | Some("_all") => "*".to_owned(),
            Some(names) => names.to_owned(),
        };
        let flat = flag(req, "flat_settings", false);
        // Stock's cluster state skips a name it cannot find unless told not to.
        let missing_ok = flag(req, "ignore_unavailable", true);
        let members = if metrics & NODES == 0 {
            Vec::new()
        } else {
            self.source.members().ok_or_else(|| {
                refuse(
                    503,
                    "cluster_state_unavailable",
                    "the membership could not be read",
                )
            })?
        };
        let sections = if metrics & READS_INDICES == 0 {
            Sections::default()
        } else {
            self.sections(req, &expression, (metrics, flat, missing_ok))?
        };
        let (head, nodes) = self.head(metrics, &members);
        let parts = parts(metrics, &head, &nodes, &sections);
        let length = parts.iter().map(|p| p.len() as u64).sum();
        let mut body = resp.start(200, Some(JSON), Length::Known(length), &[])?;
        for part in parts {
            body.write_all(part.as_bytes())?;
        }
        body.finish()
    }

    /// Reads the indices `expression` stands for and writes their sections.
    fn sections(
        &self,
        req: &mut Request<'_>,
        expression: &str,
        (metrics, flat, missing_ok): (u16, bool, bool),
    ) -> Result<Sections, RestError> {
        req.body().reserve(DESCRIPTOR_BUFFER.saturating_mul(2))?;
        // ALLOC: one buffer for the descriptors and one for the aliases they
        // name, DESCRIPTOR_BUFFER each, reserved above.
        let mut buf = vec![0u8; DESCRIPTOR_BUFFER];
        let mut alias_buf = vec![0u8; DESCRIPTOR_BUFFER];
        let mut out = Sections::default();
        let mut reserved = 0usize;
        self.cat
            .each_found(expression, &mut buf, missing_ok, &mut |record| {
                out.add(
                    &self.cat.descriptors,
                    record,
                    (metrics, flat),
                    &mut alias_buf,
                )?;
                grow(req, &mut reserved, out.held(), self.max_body)
            })?;
        Ok(out)
    }

    /// The answer's fields before the index sections, and its `nodes`:
    /// small, bounded by the cluster's nodes.
    fn head(&self, metrics: u16, members: &[NodeLease]) -> (String, String) {
        // ALLOC: the leading fields, a few hundred bytes.
        let mut out = String::with_capacity(256);
        out.push_str("{\"cluster_name\":");
        write_str(&mut out, &self.cluster);
        out.push_str(",\"cluster_uuid\":\"_na_\"");
        if metrics & VERSION != 0 {
            out.push_str(",\"version\":-1,\"state_uuid\":\"_na_\"");
        }
        if metrics & MASTER_NODE != 0 {
            out.push_str(",\"master_node\":null");
        }
        if metrics & CLUSTER_MANAGER_NODE != 0 {
            out.push_str(",\"cluster_manager_node\":null");
        }
        // ALLOC: one entry a live node, bounded by the cluster's nodes.
        let mut nodes = String::new();
        for (i, lease) in members.iter().enumerate() {
            if i > 0 {
                nodes.push(',');
            }
            node(&mut nodes, lease);
        }
        (out, nodes)
    }
}

/// The answer in stock's order, as the pieces it is sent in, so the index
/// sections are sent as written rather than copied.
fn parts<'a>(metrics: u16, head: &'a str, nodes: &'a str, s: &'a Sections) -> Vec<&'a str> {
    // ALLOC: a few dozen pieces.
    let mut out = vec![head];
    if metrics & BLOCKS != 0 {
        out.push(",\"blocks\":{");
        if !s.blocks.is_empty() {
            out.extend(["\"indices\":{", &s.blocks, "}"]);
        }
        out.push("}");
    }
    if metrics & NODES != 0 {
        out.extend([",\"nodes\":{", nodes, "}"]);
    }
    if metrics & METADATA != 0 {
        out.extend([
            ",\"metadata\":{\"cluster_uuid\":\"_na_\",\"cluster_uuid_committed\":false,\"indices\":{",
            &s.metadata,
            "}}",
        ]);
    }
    if metrics & ROUTING_TABLE != 0 {
        out.extend([",\"routing_table\":{\"indices\":{", &s.routing, "}}"]);
    }
    if metrics & ROUTING_NODES != 0 {
        out.push(",\"routing_nodes\":{\"unassigned\":[],\"nodes\":{}}");
    }
    out.push("}");
    out
}

/// Writes one node as stock's `DiscoveryNode` does.
fn node(out: &mut String, lease: &NodeLease) {
    write_str(out, &lease.node_id);
    out.push_str(":{\"name\":");
    write_str(out, lease.display_name());
    out.push_str(",\"ephemeral_id\":");
    write_str(out, &lease.ephemeral_id);
    out.push_str(",\"transport_address\":");
    write_str(out, &lease.address);
    out.push_str(",\"attributes\":{");
    if let Some(zone) = lease.zone() {
        out.push_str("\"zone\":");
        write_str(out, zone);
    }
    out.push_str("}}");
}

/// The metrics a request names: every one when none or `_all` is named,
/// and a name stock does not know left out, as stock leaves it.
fn metrics(named: Option<&str>) -> u16 {
    let Some(named) = named else {
        return ALL;
    };
    let mut out = 0;
    for name in named.split(',').map(str::trim) {
        if name == "_all" {
            return ALL;
        }
        if let Some((_, bit)) = METRICS.iter().find(|(n, _)| *n == name) {
            out |= bit;
        }
    }
    out
}

/// Reserves the sections' growth to `len` bytes held from the request pool,
/// refusing past `max`.
fn grow(
    req: &mut Request<'_>,
    reserved: &mut usize,
    len: usize,
    max: usize,
) -> Result<(), RestError> {
    if len > max {
        return Err(refuse(
            400,
            "cluster_state_too_large",
            // ALLOC: error path; the refusal's words.
            format!(
                "the state of these indices is more than {max} bytes: name fewer indices, \
                 or ask for fewer metrics"
            ),
        ));
    }
    if len > *reserved {
        let step = len.saturating_sub(*reserved).max(RESERVE_STEP);
        req.body().reserve(step)?;
        *reserved = reserved.saturating_add(step);
    }
    Ok(())
}

/// Registers `GET /_cluster/state`, `GET /_cluster/state/{metric}` and
/// `GET /_cluster/state/{metric}/{indices}`.
///
/// # Errors
///
/// A route registered twice.
pub fn routes(router: Router, service: Arc<ClusterStateService>) -> Result<Router, RouteError> {
    let mut router = router;
    for path in [
        "/_cluster/state",
        "/_cluster/state/{metric}",
        "/_cluster/state/{metric}/{indices}",
    ] {
        let service = Arc::clone(&service);
        router = router.route(
            Method::Get,
            path,
            PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.handle(req, resp),
        )?;
    }
    Ok(router)
}

#[cfg(feature = "reader")]
impl crate::assemble::Assembled {
    /// Registers the `_cluster/state` and `_search_shards` routes over
    /// `store`'s descriptors and `source`'s leases, answering for the
    /// cluster named `cluster`.
    ///
    /// # Errors
    ///
    /// [`AssembleError::Store`](crate::assemble::AssembleError::Store) when
    /// the descriptors cannot be opened, and
    /// [`AssembleError::Route`](crate::assemble::AssembleError::Route) when a
    /// route is registered twice.
    pub fn with_cluster_state(
        mut self,
        (store, config): (&Arc<dyn oss_blob::BlobStore>, &crate::assemble::Config),
        source: Arc<dyn HealthSource>,
        cluster: &str,
    ) -> Result<Self, crate::assemble::AssembleError> {
        let descriptors = config
            .registers
            .descriptors(Arc::clone(store), &config.base, config.delete_mode)
            .map_err(|e| crate::assemble::AssembleError::Store(e.to_string()))?;
        let cat = Arc::new(CatService::new(descriptors));
        let shards = crate::search_shards_route::SearchShardsService::new(Arc::clone(&cat));
        let service = ClusterStateService::new(cat, source, cluster);
        self.router = routes(self.router, Arc::new(service))
            .map_err(crate::assemble::AssembleError::Route)?;
        self.router = crate::search_shards_route::routes(self.router, &Arc::new(shards))
            .map_err(crate::assemble::AssembleError::Route)?;
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metrics_are_read_as_stock_reads_them() {
        assert_eq!(metrics(None), ALL);
        assert_eq!(metrics(Some("nodes,_all")), ALL);
        assert_eq!(metrics(Some("nodes, metadata")), NODES | METADATA);
        assert_eq!(metrics(Some("nope")), 0);
        assert_eq!(metrics(Some("master_node,nope")), MASTER_NODE);
    }
}
