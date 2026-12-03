//! `GET /_nodes[/{node_id}]/stats[/{metric}]` and `GET /_cluster/stats`, in
//! the shape of `NodesStatsResponse` and `ClusterStatsResponse`
//! (server/src/main/java/org/opensearch/action/admin/cluster/) at 3.10.0
//! (docs/specs/node-stats). A node answers for itself alone: it never asks a
//! peer, so a scrape costs one node's reading wherever it lands. What it
//! cannot measure is drawn as zeros of stock's types, so a client that
//! decodes fixed types or requires a field reads the answer.

use std::io::Write;

use oss_format::NodeLease;
use std::sync::Arc;

use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router, write_json_str};

use super::{INFO_PARAMS, NodesService, host_of};
use crate::info_route::STOCK_VERSION;
use crate::proc_stats::Sample;
use crate::route_util::refuse;

/// The metrics stock's nodes stats takes. The ones past the sections this
/// node draws select nothing more.
const METRICS: &[&str] = &[
    "indices",
    "os",
    "process",
    "jvm",
    "thread_pool",
    "fs",
    "transport",
    "http",
    "breaker",
    "script",
    "discovery",
    "ingest",
    "adaptive_selection",
    "script_cache",
    "indexing_pressure",
    "shard_indexing_pressure",
    "search_backpressure",
    "cluster_manager_throttling",
    "weighted_routing",
    "file_cache",
    "task_cancellation",
    "search_pipeline",
    "resource_usage_stats",
    "segment_replication_backpressure",
    "repositories",
    "admission_control",
    "caches",
    "remote_store",
];

/// The names that select the asking node, beside its own id and name: no
/// node is elected, so the cluster manager a client asks for is the one it
/// asked.
const SELF_NAMES: &[&str] = &["_all", "*", "_local", "_master", "_cluster_manager"];

/// The zeros of stock's `indices` section, as `NodeIndicesStats` draws it.
const INDICES: &str = "{\"docs\":{\"count\":0,\"deleted\":0},\"store\":{\"size_in_bytes\":0,\"reserved_in_bytes\":0},\
\"indexing\":{\"index_total\":0,\"index_time_in_millis\":0,\"index_current\":0,\"index_failed\":0,\"delete_total\":0,\"delete_time_in_millis\":0,\"delete_current\":0,\"noop_update_total\":0,\"is_throttled\":false,\"throttle_time_in_millis\":0},\
\"get\":{\"total\":0,\"time_in_millis\":0,\"exists_total\":0,\"exists_time_in_millis\":0,\"missing_total\":0,\"missing_time_in_millis\":0,\"current\":0},\
\"search\":{\"open_contexts\":0,\"query_total\":0,\"query_time_in_millis\":0,\"query_current\":0,\"fetch_total\":0,\"fetch_time_in_millis\":0,\"fetch_current\":0,\"scroll_total\":0,\"scroll_time_in_millis\":0,\"scroll_current\":0,\"suggest_total\":0,\"suggest_time_in_millis\":0,\"suggest_current\":0},\
\"merges\":{\"current\":0,\"current_docs\":0,\"current_size_in_bytes\":0,\"total\":0,\"total_time_in_millis\":0,\"total_docs\":0,\"total_size_in_bytes\":0},\
\"refresh\":{\"total\":0,\"total_time_in_millis\":0,\"external_total\":0,\"external_total_time_in_millis\":0,\"listeners\":0},\
\"flush\":{\"total\":0,\"periodic\":0,\"total_time_in_millis\":0},\
\"query_cache\":{\"memory_size_in_bytes\":0,\"total_count\":0,\"hit_count\":0,\"miss_count\":0,\"cache_size\":0,\"cache_count\":0,\"evictions\":0},\
\"fielddata\":{\"memory_size_in_bytes\":0,\"evictions\":0},\
\"request_cache\":{\"memory_size_in_bytes\":0,\"evictions\":0,\"hit_count\":0,\"miss_count\":0},\
\"segments\":{\"count\":0,\"memory_in_bytes\":0,\"terms_memory_in_bytes\":0,\"stored_fields_memory_in_bytes\":0,\"term_vectors_memory_in_bytes\":0,\"norms_memory_in_bytes\":0,\"points_memory_in_bytes\":0,\"doc_values_memory_in_bytes\":0,\"index_writer_memory_in_bytes\":0,\"version_map_memory_in_bytes\":0,\"fixed_bit_set_memory_in_bytes\":0},\
\"translog\":{\"operations\":0,\"size_in_bytes\":0,\"uncommitted_operations\":0,\"uncommitted_size_in_bytes\":0}}";

/// A zero JVM memory pool.
const POOL: &str =
    "{\"used_in_bytes\":0,\"max_in_bytes\":0,\"peak_used_in_bytes\":0,\"peak_max_in_bytes\":0}";

/// A zero collector.
const COLLECTOR: &str = "{\"collection_count\":0,\"collection_time_in_millis\":0}";

/// The zeros of stock's search, get and write thread pools.
const THREAD_POOL: &str = "{\"search\":{\"threads\":0,\"queue\":0,\"active\":0,\"rejected\":0,\"largest\":0,\"completed\":0},\
\"get\":{\"threads\":0,\"queue\":0,\"active\":0,\"rejected\":0,\"largest\":0,\"completed\":0},\
\"write\":{\"threads\":0,\"queue\":0,\"active\":0,\"rejected\":0,\"largest\":0,\"completed\":0}}";

/// The zeros of stock's `fs`, `transport` and `http` sections.
const FS: &str = "{\"total\":{\"total_in_bytes\":0,\"free_in_bytes\":0,\"available_in_bytes\":0}}";
const TRANSPORT: &str = "{\"server_open\":0,\"total_outbound_connections\":0,\"rx_count\":0,\"rx_size_in_bytes\":0,\"tx_count\":0,\"tx_size_in_bytes\":0}";
const HTTP: &str = "{\"current_open\":0,\"total_opened\":0}";

/// Which nodes a stats request names: the asking one, or none.
enum Chosen {
    Me,
    Nobody,
}

impl NodesService {
    /// `/_nodes[/{node_id}]/stats[/{metric}]`, given the path's node names
    /// and metrics.
    pub(super) fn stats(
        &self,
        resp: &mut Response<'_>,
        path: &str,
        nodes: Option<&str>,
        metrics: Option<&str>,
    ) -> Result<(), RestError> {
        let members = self.members()?;
        let wants = metrics_of(path, metrics)?;
        let chosen = self.choose(&members, nodes)?;
        let now = epoch_millis();
        // ALLOC: one node's answer, a few kilobytes.
        let mut out = Vec::with_capacity(8 << 10);
        let n = u8::from(matches!(chosen, Chosen::Me));
        write!(
            out,
            "{{\"_nodes\":{{\"total\":{n},\"successful\":{n},\"failed\":0}},\"cluster_name\":"
        )?;
        write_json_str(&mut out, &self.cluster)?;
        out.write_all(b",\"nodes\":{")?;
        if let Chosen::Me = chosen {
            let own = members.iter().find(|l| l.node_id == self.local);
            let sample = self.sampler.sample();
            self.node_stats(&mut out, own, &sample, now, &wants)?;
        }
        out.write_all(b"}}")?;
        resp.send(200, JSON, &out)
    }

    /// The node a request's names select: refused when one is another live
    /// node, which only that node can measure.
    fn choose(&self, members: &[NodeLease], nodes: Option<&str>) -> Result<Chosen, RestError> {
        let Some(nodes) = nodes else {
            return Ok(Chosen::Me);
        };
        let mut chosen = Chosen::Nobody;
        for name in nodes.split(',') {
            let own = members
                .iter()
                .find(|l| l.node_id == self.local)
                .is_some_and(|l| l.display_name() == name);
            if SELF_NAMES.contains(&name) || name == self.local || own {
                chosen = Chosen::Me;
            } else if let Some(peer) = members
                .iter()
                .find(|l| l.node_id == name || l.display_name() == name)
            {
                // ALLOC: error path; one message.
                return Err(refuse(
                    501,
                    "unsupported_nodes_api",
                    format!(
                        "[{}] is another node, and a node answers stats for itself alone: \
                         ask it for GET /_nodes/_local/stats, or scrape its GET /_prometheus/metrics",
                        peer.display_name()
                    ),
                ));
            }
        }
        Ok(chosen)
    }

    fn node_stats(
        &self,
        out: &mut Vec<u8>,
        own: Option<&NodeLease>,
        s: &Sample,
        now: i64,
        wants: &dyn Fn(&str) -> bool,
    ) -> Result<(), RestError> {
        let address = own.map_or("", |l| l.address.as_str());
        let host = host_of(address);
        write_json_str(&mut *out, &self.local)?;
        write!(out, ":{{\"timestamp\":{now},\"name\":")?;
        write_json_str(
            &mut *out,
            own.map_or(self.local.as_str(), NodeLease::display_name),
        )?;
        out.write_all(b",\"transport_address\":")?;
        write_json_str(&mut *out, address)?;
        out.write_all(b",\"host\":")?;
        write_json_str(&mut *out, host)?;
        out.write_all(b",\"ip\":")?;
        write_json_str(&mut *out, host)?;
        out.write_all(b",\"roles\":[")?;
        let roles = own.map_or_else(Vec::new, crate::nodes_route::roles::shown_roles);
        for (i, role) in roles.iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            write_json_str(&mut *out, role)?;
        }
        out.write_all(b"],\"attributes\":{")?;
        if let Some(zone) = own.and_then(NodeLease::zone) {
            out.write_all(b"\"zone\":")?;
            write_json_str(&mut *out, zone)?;
        }
        out.push(b'}');
        if wants("indices") {
            write!(out, ",\"indices\":{INDICES}")?;
        }
        if wants("os") {
            write_os(out, s, now)?;
        }
        if wants("process") {
            write!(
                out,
                ",\"process\":{{\"timestamp\":{now},\"open_file_descriptors\":{},\"max_file_descriptors\":{},\
                 \"cpu\":{{\"percent\":{},\"total_in_millis\":{}}},\"mem\":{{\"total_virtual_in_bytes\":{}}}}}",
                s.open_fds, s.max_fds, s.cpu_percent, s.cpu_millis, s.virtual_bytes
            )?;
        }
        if wants("jvm") {
            let uptime = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
            write!(
                out,
                ",\"jvm\":{{\"timestamp\":{now},\"uptime_in_millis\":{uptime},\"mem\":{{\"heap_used_in_bytes\":{r},\
                 \"heap_used_percent\":{p},\"heap_committed_in_bytes\":{r},\"heap_max_in_bytes\":{m},\
                 \"non_heap_used_in_bytes\":0,\"non_heap_committed_in_bytes\":0,\"pools\":{{\"young\":{POOL},\
                 \"old\":{POOL},\"survivor\":{POOL}}}}},\"threads\":{{\"count\":0,\"peak_count\":0}},\
                 \"gc\":{{\"collectors\":{{\"young\":{COLLECTOR},\"old\":{COLLECTOR}}}}}}}",
                r = s.resident,
                m = s.mem_total,
                p = percent(s.resident, s.mem_total),
            )?;
        }
        if wants("thread_pool") {
            write!(out, ",\"thread_pool\":{THREAD_POOL}")?;
        }
        if wants("fs") {
            write!(out, ",\"fs\":{FS}")?;
        }
        if wants("transport") {
            write!(out, ",\"transport\":{TRANSPORT}")?;
        }
        if wants("http") {
            write!(out, ",\"http\":{HTTP}")?;
        }
        if wants("breaker") {
            out.write_all(b",\"breakers\":{}")?;
        }
        out.push(b'}');
        Ok(())
    }

    /// `GET /_cluster/stats[/nodes/{node_id}]`: the live leases' counts and
    /// the answering node's figures.
    pub(super) fn cluster_stats(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let _ = req;
        let members = self.members()?;
        let now = epoch_millis();
        let s = self.sampler.sample();
        let shards = members
            .iter()
            .filter_map(|l| u64::try_from(l.held).ok())
            .fold(0u64, u64::saturating_add);
        let n = members.len();
        let count = |role: &str| {
            members
                .iter()
                .filter(|l| l.roles().iter().any(|r| r == role))
                .count()
        };
        // ALLOC: the answer, a few kilobytes.
        let mut out = Vec::with_capacity(4 << 10);
        write!(
            out,
            "{{\"_nodes\":{{\"total\":{n},\"successful\":{n},\"failed\":0}},\"cluster_name\":"
        )?;
        write_json_str(&mut out, &self.cluster)?;
        write!(
            out,
            ",\"cluster_uuid\":\"_na_\",\"timestamp\":{now},\"status\":\"green\",\"indices\":{{\"count\":0,\
             \"shards\":{{\"total\":{shards},\"primaries\":{shards},\"replication\":0.0}},\
             \"docs\":{{\"count\":0,\"deleted\":0}},\"store\":{{\"size_in_bytes\":0,\"reserved_in_bytes\":0}},\
             \"fielddata\":{{\"memory_size_in_bytes\":0,\"evictions\":0}},\
             \"query_cache\":{{\"memory_size_in_bytes\":0,\"total_count\":0,\"hit_count\":0,\"miss_count\":0,\"cache_size\":0,\"cache_count\":0,\"evictions\":0}},\
             \"completion\":{{\"size_in_bytes\":0}},\"segments\":{{\"count\":0,\"memory_in_bytes\":0}}}},\
             \"nodes\":{{\"count\":{{\"total\":{n}"
        )?;
        for role in [
            "cluster_manager",
            "data",
            "ingest",
            "remote_cluster_client",
            "search",
            "warm",
            "ml",
        ] {
            write!(out, ",\"{role}\":{}", count(role))?;
        }
        let cpus = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
        write!(
            out,
            "}},\"versions\":[\"{STOCK_VERSION}\"],\"os\":{{\"available_processors\":{cpus},\"allocated_processors\":{cpus},\
             \"mem\":{{\"total_in_bytes\":{t},\"free_in_bytes\":{f},\"used_in_bytes\":{u},\"free_percent\":{fp},\"used_percent\":{up}}}}},\
             \"process\":{{\"cpu\":{{\"percent\":{c}}},\"open_file_descriptors\":{{\"min\":{d},\"max\":{d},\"avg\":{d}}}}},\
             \"jvm\":{{\"max_uptime_in_millis\":0,\"versions\":[],\"mem\":{{\"heap_used_in_bytes\":0,\"heap_max_in_bytes\":0}},\"threads\":0}},\
             \"fs\":{{\"total_in_bytes\":0,\"free_in_bytes\":0,\"available_in_bytes\":0}},\"plugins\":[]}}}}",
            t = s.mem_total,
            f = s.mem_available,
            u = s.mem_total.saturating_sub(s.mem_available),
            fp = percent(s.mem_available, s.mem_total),
            up = percent(s.mem_total.saturating_sub(s.mem_available), s.mem_total),
            c = s.cpu_percent,
            d = s.open_fds,
        )?;
        resp.send(200, JSON, &out)
    }
}

/// The `os` section, from the host's figures.
fn write_os(out: &mut Vec<u8>, s: &Sample, now: i64) -> Result<(), RestError> {
    let used = s.mem_total.saturating_sub(s.mem_available);
    let [one, five, fifteen] = s.load;
    write!(
        out,
        ",\"os\":{{\"timestamp\":{now},\"cpu\":{{\"percent\":{},\"load_average\":{{\"1m\":{one:.2},\"5m\":{five:.2},\"15m\":{fifteen:.2}}}}},\
         \"mem\":{{\"total_in_bytes\":{},\"free_in_bytes\":{},\"used_in_bytes\":{used},\"free_percent\":{},\"used_percent\":{}}},\
         \"swap\":{{\"total_in_bytes\":{},\"free_in_bytes\":{},\"used_in_bytes\":{}}}}}",
        s.os_cpu_percent,
        s.mem_total,
        s.mem_available,
        percent(s.mem_available, s.mem_total),
        percent(used, s.mem_total),
        s.swap_total,
        s.swap_free,
        s.swap_total.saturating_sub(s.swap_free),
    )?;
    Ok(())
}

/// Whether a stats answer keeps a metric.
type Wants = Box<dyn Fn(&str) -> bool>;

/// The metrics a stats request keeps: every one when none are named.
///
/// # Errors
///
/// A name that is no metric of stock's: 400, as `_nodes` refuses one.
fn metrics_of(path: &str, metrics: Option<&str>) -> Result<Wants, RestError> {
    let Some(metrics) = metrics.filter(|m| m.split(',').all(|x| x != "_all")) else {
        return Ok(Box::new(|_| true));
    };
    if let Some(bad) = metrics.split(',').find(|m| !METRICS.contains(m)) {
        // ALLOC: error path; one message.
        return Err(refuse(
            400,
            "illegal_argument_exception",
            format!("request [{path}] contains unrecognized metric: [{bad}]"),
        ));
    }
    // ALLOC: the metric names of one request.
    let named: Vec<String> = metrics.split(',').map(str::to_owned).collect();
    Ok(Box::new(move |m| named.iter().any(|n| n == m)))
}

/// `part` of `whole` as a whole percent, 0 when there is no whole.
fn percent(part: u64, whole: u64) -> u64 {
    part.saturating_mul(100)
        .checked_div(whole)
        .unwrap_or(0)
        .min(100)
}

/// Now, in epoch milliseconds.
fn epoch_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Registers `GET /_nodes/{node_id}/stats/{metric}`, `GET /_cluster/stats`
/// and `GET /_cluster/stats/nodes/{node_id}`; the shorter stats paths are the
/// nodes info routes'.
///
/// # Errors
///
/// A route registered twice.
pub(super) fn routes(router: Router, service: &Arc<NodesService>) -> Result<Router, RouteError> {
    let mut router = router;
    {
        let service = Arc::clone(service);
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
        let service = Arc::clone(service);
        router = router.route(
            Method::Get,
            path,
            INFO_PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.cluster_stats(req, resp),
        )?;
    }
    Ok(router)
}
