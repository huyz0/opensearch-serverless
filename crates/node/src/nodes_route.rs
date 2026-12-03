//! `GET /_nodes[/{node_id}[/{metric}]]` and `GET /_cat/nodes`: the live
//! nodes, as their leases describe them.
//!
//! Follows `RestNodesInfoAction`, `NodeInfo#toXContent` and `RestNodesAction`
//! (server/src/main/java/org/opensearch/rest/action/) at
//! huyz0/OpenSearch@49f238ed for the keys clients read: each node's name,
//! addresses, version, roles and zone attribute, and the asking node's HTTP
//! publish address, which a sniffing client connects to. The leases are the
//! membership's last refresh, so an answer makes no store request. The
//! sections a node does not measure (`os`, `jvm`, `thread_pool` and the
//! rest) are left out rather than invented.

use std::io::Write;
use std::net::SocketAddr;
use std::sync::Arc;

use oss_coordinator::cat::table::Table;
use oss_format::NodeLease;
use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router, write_json_str};

use crate::health_route::HealthSource;
use crate::info_route::STOCK_VERSION;
use crate::route_util::{flag, refuse, send_table};

#[path = "nodes_stats.rs"]
mod stats;

/// The nodes APIs stock serves under the same paths that this does not:
/// read as a node name they would answer an empty list, so they are refused.
const NOT_SERVED: &[&str] = &["usage", "hot_threads", "reload_secure_settings"];

/// The metrics stock's nodes info takes.
const METRICS: &[&str] = &[
    "settings",
    "os",
    "process",
    "jvm",
    "thread_pool",
    "transport",
    "http",
    "plugins",
    "ingest",
    "aggregations",
    "indices",
    "search_pipelines",
];

/// What the nodes info and stats routes take: the stats routes' options
/// choose detail this node does not draw, so they change nothing.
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

/// `_cat/nodes`'s columns, stock's default set.
const CAT_COLUMNS: [&str; 11] = [
    "ip",
    "heap.percent",
    "ram.percent",
    "cpu",
    "load_1m",
    "load_5m",
    "load_15m",
    "node.role",
    "node.roles",
    "cluster_manager",
    "name",
];

/// Stock's other names for the cat nodes columns (`RestNodesAction`).
const CAT_ALIASES: &[(&str, &str)] = &[
    ("i", "ip"),
    ("hp", "heap.percent"),
    ("heapPercent", "heap.percent"),
    ("rp", "ram.percent"),
    ("ramPercent", "ram.percent"),
    ("l", "load_1m"),
    ("r", "node.role"),
    ("role", "node.role"),
    ("nodeRole", "node.role"),
    ("rs", "node.roles"),
    ("cm", "cluster_manager"),
    ("m", "cluster_manager"),
    ("master", "cluster_manager"),
    ("n", "name"),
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
    /// Reads this process's and host's figures for the stats routes.
    sampler: crate::proc_stats::Sampler,
    /// When the service was made, the node's start for its uptime.
    started: std::time::Instant,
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
        }
    }

    fn info(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let first = req.path_param("node_id");
        let second = req.path_param("metric");
        match (first.as_deref(), second.as_deref()) {
            (Some("stats"), metrics) => return self.stats(resp, req.raw_path(), None, metrics),
            (Some(nodes), Some("stats")) => {
                return self.stats(resp, req.raw_path(), Some(nodes), None);
            }
            _ => {}
        }
        let (nodes, metrics) = split(
            req.raw_path(),
            req.path_param("node_id").as_deref(),
            req.path_param("metric").as_deref(),
        )?;
        let members = self.members()?;
        let chosen: Vec<&NodeLease> = members
            .iter()
            .filter(|lease| self.selected(lease, nodes.as_deref()))
            // ALLOC: one reference a live node, bounded by the cluster's nodes.
            .collect();
        let wants = |m: &str| metrics.as_ref().is_none_or(|ms| ms.iter().any(|x| x == m));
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
            self.node(&mut out, lease, wants("transport"), wants("http"))?;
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
        for (i, role) in lease.roles().iter().enumerate() {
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
        out.push(b'}');
        Ok(())
    }

    fn cat(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let format = req.param("format");
        let verbose = flag(req, "v", false);
        let mut table = Table::new(CAT_COLUMNS).with_aliases(CAT_ALIASES);
        for lease in self.members()?.iter() {
            table.row_opt([
                Some(host_of(&lease.address).to_owned()),
                None,
                None,
                None,
                None,
                None,
                None,
                Some(abbreviations(lease.roles())),
                Some(lease.roles().join(",")),
                Some("-".to_owned()),
                Some(lease.display_name().to_owned()),
            ]);
        }
        table
            .shape(req.param("h").as_deref(), req.param("s").as_deref())
            .map_err(RestError::illegal_argument)?;
        send_table(resp, &table.answer(format.as_deref(), verbose, None))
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
        self.source.members().ok_or_else(|| {
            refuse(
                503,
                "cluster_state_unavailable",
                "the membership could not be read",
            )
        })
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

/// Names from a request's path: node ids or metrics, none when not given.
type Names = Option<Vec<String>>;

/// The node filter and the metrics of a request: one path segment is
/// metrics when every name in it is one, else node ids, as stock reads it.
fn split(
    path: &str,
    first: Option<&str>,
    second: Option<&str>,
) -> Result<(Names, Names), RestError> {
    if let Some(api) = [first, second]
        .into_iter()
        .flatten()
        .find(|p| NOT_SERVED.contains(p))
    {
        // ALLOC: error path; one message.
        return Err(refuse(
            501,
            "unsupported_nodes_api",
            format!(
                "[_nodes/{api}] is not served: each node's measures are at its own \
                 GET /_prometheus/metrics, scraped where it runs, so no request fans out \
                 to every node"
            ),
        ));
    }
    // ALLOC: the names in the request's path.
    let names = |s: &str| s.split(',').map(str::to_owned).collect::<Vec<_>>();
    let (nodes, metrics) = match (first, second) {
        (None, _) => (None, None),
        (Some(one), None) if one.split(',').all(|m| METRICS.contains(&m) || m == "_all") => {
            (None, Some(names(one)))
        }
        (Some(one), None) => (Some(names(one)), None),
        (Some(one), Some(two)) => (Some(names(one)), Some(names(two))),
    };
    let metrics = metrics.filter(|ms| !ms.iter().any(|m| m == "_all"));
    if let Some(bad) = metrics
        .iter()
        .flatten()
        .find(|m| !METRICS.contains(&m.as_str()))
    {
        // ALLOC: error path; one message.
        return Err(refuse(
            400,
            "illegal_argument_exception",
            format!("request [{path}] contains unrecognized metric: [{bad}]"),
        ));
    }
    Ok((nodes, metrics))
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
    for (i, role) in lease.roles().iter().enumerate() {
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

/// Stock's one-letter role abbreviations, `-` for none.
fn abbreviations(roles: &[String]) -> String {
    // ALLOC: one letter a role.
    let letters: String = roles
        .iter()
        .map(|r| match r.as_str() {
            "cluster_manager" | "master" => 'm',
            "data" => 'd',
            "ingest" => 'i',
            "remote_cluster_client" => 'r',
            "search" => 's',
            "warm" => 'w',
            "ml" => 'l',
            _ => '-',
        })
        .collect();
    if letters.is_empty() {
        "-".to_owned()
    } else {
        letters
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
    {
        let service = Arc::clone(&service);
        router = router.route(
            Method::Get,
            "/_nodes/{node_id}/stats/{metric}",
            INFO_PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                let nodes = req.path_param("node_id").map(|n| n.into_owned());
                let metrics = req.path_param("metric").map(|m| m.into_owned());
                service.stats(resp, req.raw_path(), nodes.as_deref(), metrics.as_deref())
            },
        )?;
    }
    for path in ["/_cluster/stats", "/_cluster/stats/nodes/{node_id}"] {
        let service = Arc::clone(&service);
        router = router.route(
            Method::Get,
            path,
            INFO_PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.cluster_stats(req, resp),
        )?;
    }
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

#[cfg(test)]
mod tests {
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
