//! `GET /_nodes[/{node_id}[/{metric}]]` and `GET /_cat/nodes`: the live
//! nodes, as their leases describe them.
//!
//! Follows `RestNodesInfoAction`, `NodeInfo#toXContent` and `RestNodesAction`
//! (server/src/main/java/org/opensearch/rest/action/) at
//! huyz0/OpenSearch@49f238ed for the keys clients read: each node's name,
//! addresses, version, roles and zone attribute, and the asking node's HTTP
//! publish address, which a sniffing client connects to. The leases are the
//! membership's last refresh, so an answer makes no store request. The
//! sections `_nodes` info does not measure (`os`, `jvm`, `thread_pool` and
//! the rest) are left out rather than invented; `_nodes/stats` draws them.

use std::io::Write;
use std::net::SocketAddr;
use std::sync::Arc;

use oss_coordinator::cat::table::Table;
use oss_format::NodeLease;
use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router, write_json_str};

use crate::health_route::HealthSource;
use crate::info_route::STOCK_VERSION;
use crate::route_util::{flag, refuse, send_table};

pub(crate) mod roles;
use roles::shown_roles;

#[path = "nodes_cat.rs"]
mod cat_table;
pub(crate) mod dangling;
mod gate;
#[path = "nodes_info.rs"]
mod info_sections;
mod path;
#[path = "nodes_stats.rs"]
mod stats;

#[cfg(feature = "reader")]
pub(crate) use gate::gate_counts;
pub use gate::{GateCounts, SlotsReport};
use path::split;

fn membership_unavailable() -> RestError {
    refuse(
        503,
        "cluster_state_unavailable",
        "the membership could not be read",
    )
}

/// Paths that must be reserved before the membership routes are mounted.
pub(crate) const LATE_METRIC_ROUTES: &[&str] = &[
    "/_nodes/stats/{metric}/{index_metric}",
    "/_nodes/{node_id}/stats/{metric}/{index_metric}",
    "/_nodes/stats/stats/{metric}",
    "/_nodes/stats/info/{metric}",
    "/_cluster/stats/{metric}/nodes/{node_id}",
    "/_cluster/stats/{metric}/{index_metric}/nodes/{node_id}",
];

/// What the nodes info and stats routes take; stats' options change nothing.
const INFO_PARAMS: &[&str] = &[
    "flat_settings",
    "timeout",
    "level",
    "types",
    "groups",
    "fields",
    "completion_fields",
    "fielddata_fields",
    "include_segment_file_sizes",
];

/// What `_cat/nodes` takes: the cat table's options and the hints stock reads.
const CAT_PARAMS: &[&str] = &[
    "format",
    "v",
    "h",
    "s",
    "help",
    "local",
    "full_id",
    "bytes",
    "time",
    "master_timeout",
    "cluster_manager_timeout",
];

/// `_cat/cluster_manager`'s columns (`RestClusterManagerAction`).
const MANAGER_COLUMNS: [&str; 4] = ["id", "host", "ip", "node"];

/// Stock's other names for the cluster manager columns.
const MANAGER_ALIASES: &[(&str, &str)] = &[("h", "host"), ("n", "node")];

/// The answer to the nodes routes, over a [`HealthSource`]'s leases.
pub struct NodesService {
    source: Arc<dyn HealthSource>,
    local: String,
    cluster: String,
    http: Option<SocketAddr>,
    /// Reads this process's and host's figures, and when the node started.
    sampler: crate::proc_stats::Sampler,
    started: std::time::Instant,
    /// The page cache the node's searches read through, whose counters
    /// `GET /_nodes/stats` reports under `page_cache`.
    page_cache: Option<Arc<lucene_store::page_cache::PageCache>>,
    /// What the search gate has done, for `thread_pool.search`; none until
    /// a gate is installed.
    search_slots: Option<SlotsReport>,
    /// What the HTTP server has accepted and holds open, for `http`.
    connections: Option<Arc<oss_rest::Counters>>,
    /// The routes the node serves, set once they are all mounted, for the
    /// `plugins` section of `GET /_nodes`.
    #[cfg(feature = "reader")]
    routes: std::sync::OnceLock<Vec<oss_rest::RouteRegistration>>,
}

impl NodesService {
    /// The answer for node `local` of cluster `cluster`, serving HTTP on `http`.
    #[must_use]
    pub fn new(
        source: Arc<dyn HealthSource>,
        local: &str,
        cluster: &str,
        http: Option<SocketAddr>,
    ) -> Self {
        Self {
            source,
            local: local.to_owned(),
            cluster: cluster.to_owned(),
            http,
            sampler: crate::proc_stats::Sampler::default(),
            started: std::time::Instant::now(),
            page_cache: None,
            search_slots: None,
            connections: None,
            #[cfg(feature = "reader")]
            routes: std::sync::OnceLock::new(),
        }
    }

    /// Reports `cache`'s counters in the node's stats.
    #[must_use]
    pub fn with_page_cache(mut self, cache: Arc<lucene_store::page_cache::PageCache>) -> Self {
        self.page_cache = Some(cache);
        self
    }

    /// Draws `http` from the server's connection counters.
    #[must_use]
    pub fn with_connections(mut self, counters: Arc<oss_rest::Counters>) -> Self {
        self.connections = Some(counters);
        self
    }

    /// Draws `thread_pool.search` from what `slots` reports.
    #[must_use]
    pub fn with_search_slots(mut self, slots: SlotsReport) -> Self {
        self.search_slots = Some(slots);
        self
    }

    /// Tells the node's routes, once they are all mounted, so `plugins` can
    /// name the built-in plugins it serves; a second call changes nothing.
    #[cfg(feature = "reader")]
    pub(crate) fn set_routes(&self, routes: Vec<oss_rest::RouteRegistration>) {
        let _ = self.routes.set(routes);
    }

    fn info(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let (nodes, metrics) = split(
            req.raw_path(),
            req.path_param("node_id").as_deref(),
            req.path_param("metric").as_deref(),
        )?;
        self.send_info(resp, nodes.as_deref(), metrics.as_deref())
    }

    fn explicit_info(
        &self,
        req: &Request<'_>,
        resp: &mut Response<'_>,
        fixed_node: Option<&str>,
    ) -> Result<(), RestError> {
        let names = |value: &str| {
            // ALLOC: node or metric names, bounded by the request line.
            value
                .split(',')
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let path_node = req.path_param("node_id");
        let nodes = fixed_node.or(path_node.as_deref()).map(names);
        let metrics = req
            .path_param("metric")
            .as_deref()
            .map(names)
            .filter(|ms| ms.is_empty() || ms.iter().any(|m| m != "_all"));
        self.send_info(resp, nodes.as_deref(), metrics.as_deref())
    }

    fn send_info(
        &self,
        resp: &mut Response<'_>,
        nodes: Option<&[String]>,
        metrics: Option<&[String]>,
    ) -> Result<(), RestError> {
        let members = self.members()?;
        let chosen: Vec<&NodeLease> = members
            .iter()
            .filter(|lease| self.selected(lease, nodes))
            // ALLOC: one reference a live node, bounded by the cluster's nodes.
            .collect();
        let wants = |m: &str| metrics.is_none_or(|ms| ms.iter().any(|x| x == m));
        // ALLOC: the body, bounded by the cluster's nodes.
        let mut out = Vec::with_capacity(chosen.len().saturating_mul(512).saturating_add(256));
        write!(
            out,
            "{{\"_nodes\":{{\"total\":{n},\"successful\":{n},\"failed\":0}},\"cluster_name\":",
            n = chosen.len()
        )?;
        write_json_str(&mut out, &self.cluster)?;
        out.write_all(b",\"nodes\":{")?;
        for (i, lease) in chosen.iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            let sections = info_sections::Wanted {
                os: wants("os"),
                process: wants("process"),
                plugins: wants("plugins"),
            };
            self.node(&mut out, lease, wants("transport"), wants("http"), sections)?;
        }
        out.write_all(b"}}")?;
        resp.send(200, JSON, &out)
    }

    fn node(
        &self,
        out: &mut Vec<u8>,
        lease: &NodeLease,
        transport: bool,
        http: bool,
        sections: info_sections::Wanted,
    ) -> Result<(), RestError> {
        let host = host_of(&lease.address);
        write_json_str(&mut *out, &lease.node_id)?;
        out.write_all(b":{\"name\":")?;
        write_json_str(&mut *out, lease.display_name())?;
        out.write_all(b",\"transport_address\":")?;
        write_json_str(&mut *out, &lease.address)?;
        out.write_all(b",\"host\":")?;
        write_json_str(&mut *out, host)?;
        out.write_all(b",\"ip\":")?;
        write_json_str(&mut *out, host)?;
        write!(
            out,
            ",\"version\":\"{STOCK_VERSION}\",\"distribution\":\"opensearch\",\"build_type\":\"tar\",\"build_hash\":"
        )?;
        write_json_str(&mut *out, lease.version.as_deref().unwrap_or("unknown"))?;
        out.write_all(b",\"roles\":[")?;
        for (i, role) in shown_roles(lease).iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            write_json_str(&mut *out, role)?;
        }
        out.write_all(b"],\"attributes\":{")?;
        if let Some(zone) = lease.zone() {
            out.write_all(b"\"zone\":")?;
            write_json_str(&mut *out, zone)?;
        }
        out.push(b'}');
        if transport {
            out.write_all(b",\"transport\":{\"bound_address\":[")?;
            write_json_str(&mut *out, &lease.address)?;
            out.write_all(b"],\"publish_address\":")?;
            write_json_str(&mut *out, &lease.address)?;
            out.push(b'}');
        }
        if let (true, true, Some(addr)) = (http, lease.node_id == self.local, self.http) {
            let publish = publish_address(addr, host);
            out.write_all(b",\"http\":{\"bound_address\":[")?;
            write_json_str(&mut *out, &addr.to_string())?;
            out.write_all(b"],\"publish_address\":")?;
            write_json_str(&mut *out, &publish)?;
            out.write_all(b",\"max_content_length_in_bytes\":104857600}")?;
        }
        if lease.node_id == self.local {
            #[cfg(feature = "reader")]
            let plugins = self
                .routes
                .get()
                .map(|routes| crate::plugins::served_names(routes))
                .unwrap_or_default();
            #[cfg(not(feature = "reader"))]
            let plugins: Vec<(&'static str, String)> = Vec::new();
            info_sections::write(&mut *out, sections, &plugins)?;
        }
        out.push(b'}');
        Ok(())
    }

    /// `_cat/cluster_manager`: no node is elected, as `_cat/nodes` and
    /// `_cat/health` say, so the one row is stock's for a cluster with none.
    fn cat_manager(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let format = req.param("format");
        let verbose = flag(req, "v", false);
        let mut table = Table::new(MANAGER_COLUMNS).with_aliases(MANAGER_ALIASES);
        // ALLOC: four short cells.
        table.row(std::array::from_fn(|_| "-".to_owned()));
        table
            .shape(req.param("h").as_deref(), req.param("s").as_deref())
            .map_err(RestError::illegal_argument)?;
        send_table(resp, &table.answer(format.as_deref(), verbose, None))
    }

    fn members(&self) -> Result<Vec<NodeLease>, RestError> {
        self.source.members().ok_or_else(membership_unavailable)
    }

    /// Whether `lease` is one of `nodes`: every node when none are named.
    fn selected(&self, lease: &NodeLease, nodes: Option<&[String]>) -> bool {
        let Some(nodes) = nodes else {
            return true;
        };
        nodes.iter().any(|n| match n.as_str() {
            "_all" | "*" => true,
            "_local" => lease.node_id == self.local,
            n => n == lease.node_id || n == lease.display_name(),
        })
    }
}

/// A node's description as a task listing writes it, core's
/// `DiscoveryNode` fields: `"name":..,"transport_address":..,"host":..,
/// "ip":..,"roles":[..]` and `"attributes":{..}` when the node has any.
pub(crate) fn task_node_fields(lease: &NodeLease) -> String {
    use oss_doc::mapping::json::write_str;
    let host = host_of(&lease.address);
    // ALLOC: one short fragment a listing, a node's description.
    let mut out = String::from(r#""name":"#);
    write_str(&mut out, lease.display_name());
    out.push_str(r#","transport_address":"#);
    write_str(&mut out, &lease.address);
    out.push_str(r#","host":"#);
    write_str(&mut out, host);
    out.push_str(r#","ip":"#);
    write_str(&mut out, host);
    out.push_str(r#","roles":["#);
    for (i, role) in shown_roles(lease).iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_str(&mut out, role);
    }
    out.push(']');
    if let Some(zone) = lease.zone() {
        out.push_str(r#","attributes":{"zone":"#);
        write_str(&mut out, zone);
        out.push('}');
    }
    out
}

/// The host part of a `host:port` or `[v6]:port` address.
fn host_of(address: &str) -> &str {
    let host = address.rsplit_once(':').map_or(address, |(h, _)| h);
    host.trim_start_matches('[').trim_end_matches(']')
}

/// Where a client reaches `bound`: its own address, or `host` with its port
/// when it is bound to every interface.
fn publish_address(bound: SocketAddr, host: &str) -> String {
    if bound.ip().is_unspecified() && !host.is_empty() {
        // ALLOC: one address.
        format!("{host}:{}", bound.port())
    } else {
        bound.to_string()
    }
}

/// Registers `GET /_nodes`, `GET /_nodes/{node_id}`, `GET
/// /_nodes/{node_id}/{metric}`, the stats routes under them and `GET
/// /_cluster/stats`, `GET /_cat/nodes` and `GET
/// /_cat/cluster_manager` (and stock's older `/_cat/master`).
///
/// # Errors
///
/// A route registered twice.
pub fn routes(router: Router, service: Arc<NodesService>) -> Result<Router, RouteError> {
    let mut router = router;
    for path in ["/_nodes", "/_nodes/{node_id}", "/_nodes/{node_id}/{metric}"] {
        let service = Arc::clone(&service);
        router = router.route(
            Method::Get,
            path,
            INFO_PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.info(req, resp),
        )?;
    }
    let explicit = Arc::clone(&service);
    router = router.route(
        Method::Get,
        "/_nodes/{node_id}/info/{metric}",
        INFO_PARAMS,
        move |req: &mut Request<'_>, resp: &mut Response<'_>| {
            explicit.explicit_info(req, resp, None)
        },
    )?;
    // Stock gives the explicit info path precedence when the node is
    // literally named "stats", even with the two stats segments present.
    let info = Arc::clone(&service);
    router = router.route(
        Method::Get,
        "/_nodes/stats/info/{metric}",
        INFO_PARAMS,
        move |req: &mut Request<'_>, resp: &mut Response<'_>| {
            info.explicit_info(req, resp, Some("stats"))
        },
    )?;
    router = dangling::route(router, Arc::clone(&service))?;
    router = stats::routes(router, &service)?;
    for path in ["/_cat/cluster_manager", "/_cat/master"] {
        let service = Arc::clone(&service);
        router = router.route(
            Method::Get,
            path,
            CAT_PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.cat_manager(req, resp),
        )?;
    }
    router.route(
        Method::Get,
        "/_cat/nodes",
        CAT_PARAMS,
        move |req: &mut Request<'_>, resp: &mut Response<'_>| service.cat(req, resp),
    )
}

/// Stock's `http` section: the connections the server holds open and has accepted.
pub(crate) fn write_http(
    out: &mut Vec<u8>,
    counters: Option<&oss_rest::Counters>,
) -> std::io::Result<()> {
    use std::io::Write;
    let (open, opened) = counters.map_or((0, 0), |c| (c.open(), c.accepted()));
    write!(
        out,
        ",\"http\":{{\"current_open\":{open},\"total_opened\":{opened}}}"
    )
}

#[cfg(test)]
mod tests {
    use super::roles::abbreviations;
    use super::*;

    #[test]
    fn one_segment_is_metrics_only_when_every_name_is_one() {
        let (n, m) = split("/_nodes/http", Some("http"), None).expect("ok");
        assert_eq!((n, m), (None, Some(vec!["http".to_owned()])));
        let (n, m) = split("/_nodes/n1", Some("n1,http"), None).expect("ok");
        assert_eq!(n, Some(vec!["n1".to_owned(), "http".to_owned()]));
        assert_eq!(m, None);
        let (n, m) = split("/_nodes/_all", Some("_all"), None).expect("ok");
        assert_eq!((n, m), (None, None));
        assert!(split("/_nodes/n1/nope", Some("n1"), Some("nope")).is_err());
    }

    #[test]
    fn addresses_and_roles_are_drawn_as_stock_draws_them() {
        assert_eq!(host_of("10.0.0.1:9300"), "10.0.0.1");
        assert_eq!(host_of("[::1]:9300"), "::1");
        assert_eq!(host_of("nohost"), "nohost");
        let any: SocketAddr = "0.0.0.0:9200".parse().expect("addr");
        assert_eq!(publish_address(any, "10.0.0.1"), "10.0.0.1:9200");
        let one: SocketAddr = "10.0.0.2:9200".parse().expect("addr");
        assert_eq!(publish_address(one, "10.0.0.1"), "10.0.0.2:9200");
        assert_eq!(publish_address(any, ""), "0.0.0.0:9200");
        let roles = ["ingest", "search", "other"].map(str::to_owned);
        assert_eq!(abbreviations(&roles), "is-");
        assert_eq!(abbreviations(&[]), "-");
        let all = [
            "cluster_manager",
            "data",
            "remote_cluster_client",
            "warm",
            "ml",
        ];
        assert_eq!(abbreviations(&all.map(str::to_owned)), "mdrwl");
    }
}

#[cfg(all(test, feature = "reader", feature = "writer"))]
mod late_metric_tests;
