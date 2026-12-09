//! Nodes and cluster statistics over the live local scrape, in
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

use super::{NodesService, host_of};
use crate::info_route::STOCK_VERSION;
use crate::nodes_route::write_http;
use crate::proc_stats::Sample;
use crate::route_util::refuse;

#[path = "nodes_stats/projection.rs"]
mod projection;

use projection::Projection;

#[path = "nodes_stats/cluster/mod.rs"]
mod cluster;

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
    "native_memory",
    "page_cache",
    "native_allocator",
    "concurrency_limiter",
];

/// The names that select the asking node, beside its own id and name: no
/// node is elected, so the cluster manager a client asks for is the one it
/// asked.
const SELF_NAMES: &[&str] = &["_all", "*", "_local", "_master", "_cluster_manager"];

/// A zero JVM memory pool.
const POOL: &str =
    "{\"used_in_bytes\":0,\"max_in_bytes\":0,\"peak_used_in_bytes\":0,\"peak_max_in_bytes\":0}";

/// A zero collector.
const COLLECTOR: &str = "{\"collection_count\":0,\"collection_time_in_millis\":0}";

/// A thread pool of stock's shape.
fn pool(
    out: &mut Vec<u8>,
    name: &str,
    (threads, queue, active, completed): (u64, u64, u64, u64),
    rejected: u64,
) -> std::io::Result<()> {
    write!(
        out,
        "\"{name}\":{{\"threads\":{threads},\"queue\":{queue},\"active\":{active},\"rejected\":{rejected},\"largest\":{threads},\"completed\":{completed}}}"
    )
}

/// Stock's search, get and write thread pools. The search pool is the
/// search gate's counters when one is installed: its slots, the searches
/// waiting and holding a slot, the searches admitted, and, as `rejected`,
/// the searches that ran past a full gate (stock would have queued or
/// rejected them). `get` and `write` have no counters here and
/// stay zeros.
fn thread_pool(out: &mut Vec<u8>, gate: Option<super::GateCounts>) -> std::io::Result<()> {
    let search = gate.map_or((0, 0, 0, 0), |g| (g.slots, g.waiting, g.in_use, g.admitted));
    out.write_all(b",\"thread_pool\":{")?;
    pool(out, "search", search, gate.map_or(0, |g| g.overflow))?;
    out.push(b',');
    pool(out, "get", (0, 0, 0, 0), 0)?;
    out.push(b',');
    pool(out, "write", (0, 0, 0, 0), 0)?;
    out.push(b'}');
    Ok(())
}

/// The zeros of stock's `fs` and `transport` sections: this node keeps no data path and counts no transport frames.
const FS: &str = "{\"total\":{\"total_in_bytes\":0,\"free_in_bytes\":0,\"available_in_bytes\":0}}";
const TRANSPORT: &str = "{\"server_open\":0,\"total_outbound_connections\":0,\"rx_count\":0,\"rx_size_in_bytes\":0,\"tx_count\":0,\"tx_size_in_bytes\":0}";

/// Which nodes a stats request names: the asking one, or none.
enum Chosen {
    Me,
    Nobody,
}

impl NodesService {
    /// Reads a stock metric selection against the local scrape.
    fn stats(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        fixed_node: Option<&str>,
    ) -> Result<(), RestError> {
        let budget = req.body().budget();
        let native_bytes = oss_mem::Pool::ALL
            .into_iter()
            .fold(0usize, |sum, pool| sum.saturating_add(budget.in_use(pool)));
        let params = req.raw_path().len().saturating_add(req.raw_query().len());
        // Budget the decoded selectors, sorting and stock spelling suggestions
        // before parsing either a valid or invalid request.
        req.body()
            .reserve(params.saturating_mul(64).saturating_add(8 << 10))?;
        let node = req.path_param("node_id").or_else(|| req.param("nodeId"));
        let metric = req.path_param("metric").or_else(|| req.param("metric"));
        let index_metric = req
            .path_param("index_metric")
            .or_else(|| req.param("index_metric"));
        let path = oss_rest::decode_component(req.raw_path(), false)
            .unwrap_or_else(|_| std::borrow::Cow::Borrowed(req.raw_path()));
        let wants = Projection::new(&path, metric.as_deref(), index_metric.as_deref())?;
        wants.validate_params(req)?;
        req.body().reserve(16 << 10)?;
        let nodes = fixed_node.or(node.as_deref());
        let mut selection = Ok((Chosen::Nobody, None));
        let available = self.source.visit_members(&mut |view| {
            let members = view.iter();
            let own = members.clone().find(|lease| lease.node_id == self.local);
            // ALLOC: at most one local lease, covered by the reply reservation.
            selection = self
                .choose(members, own, nodes)
                .map(|chosen| (chosen, own.cloned()));
        });
        if !available {
            return Err(super::membership_unavailable());
        }
        let (chosen, own) = selection?;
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
            let sample = self.sampler.sample();
            self.node_stats(&mut out, own.as_ref(), &sample, (now, native_bytes), &wants)?;
        }
        out.write_all(b"}}")?;
        resp.send(200, JSON, &out)
    }

    /// The node a request's names select: refused when one is another live
    /// node, which only that node can measure.
    fn choose<'a>(
        &self,
        members: impl Iterator<Item = &'a NodeLease> + Clone,
        own: Option<&NodeLease>,
        nodes: Option<&str>,
    ) -> Result<Chosen, RestError> {
        let Some(nodes) = nodes.filter(|names| !names.trim_matches(',').is_empty()) else {
            return Ok(Chosen::Me);
        };
        let mut chosen = Chosen::Nobody;
        for name in nodes.split(',') {
            let own_name = own.is_some_and(|lease| lease.display_name() == name);
            if SELF_NAMES.contains(&name) || name == self.local || own_name {
                chosen = Chosen::Me;
            } else if let Some(peer) = members
                .clone()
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
        (now, native_bytes): (i64, usize),
        wants: &Projection<'_>,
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
        wants.write_indices(out)?;
        if wants.has("caches") {
            wants.write_caches(out)?;
        }
        if wants.has("os") {
            write_os(out, s, now)?;
        }
        if wants.has("process") {
            write!(
                out,
                ",\"process\":{{\"timestamp\":{now},\"open_file_descriptors\":{},\"max_file_descriptors\":{},\
                 \"cpu\":{{\"percent\":{},\"total_in_millis\":{}}},\"mem\":{{\"total_virtual_in_bytes\":{}}}}}",
                s.open_fds, s.max_fds, s.cpu_percent, s.cpu_millis, s.virtual_bytes
            )?;
        }
        if wants.has("jvm") {
            let uptime = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
            write!(
                out,
                ",\"jvm\":{{\"timestamp\":{now},\"uptime_in_millis\":{uptime},\"mem\":{{\"heap_used_in_bytes\":{r},\
                 \"heap_used_percent\":{p},\"heap_committed_in_bytes\":{r},\"heap_max_in_bytes\":{m},\
                 \"non_heap_used_in_bytes\":0,\"non_heap_committed_in_bytes\":0,\"pools\":{{\"young\":{POOL},\
                 \"old\":{POOL},\"survivor\":{POOL}}}}},\"threads\":{{\"count\":{t},\"peak_count\":{t}}},\
                 \"gc\":{{\"collectors\":{{\"young\":{COLLECTOR},\"old\":{COLLECTOR}}}}}}}",
                r = s.resident,
                m = s.mem_total,
                p = percent(s.resident, s.mem_total),
                t = s.threads,
            )?;
        }
        if wants.has("thread_pool") {
            thread_pool(out, self.search_slots.as_ref().and_then(|f| f()))?;
        }
        if wants.has("fs") {
            write!(out, ",\"fs\":{FS}")?;
        }
        if wants.has("transport") {
            write!(out, ",\"transport\":{TRANSPORT}")?;
        }
        if wants.has("http") {
            write_http(out, self.connections.as_deref())?;
        }
        if wants.has("breaker") {
            out.write_all(b",\"breakers\":{}")?;
        }
        write!(
            out,
            ",\"native_memory\":{{\"total_estimated_bytes\":{native_bytes}}}"
        )?;
        if let Some(cache) = &self.page_cache {
            write_page_cache(out, cache)?;
        }
        out.push(b'}');
        Ok(())
    }
}

/// The page cache's counters: what the whole-file and spilled reads hold
/// (`serverless.page_cache.*`), how many opens each path served, the disk
/// tier's footprint and the store reads.
fn write_page_cache(
    out: &mut Vec<u8>,
    cache: &lucene_store::page_cache::PageCache,
) -> Result<(), RestError> {
    let s = cache.stats();
    write!(
        out,
        ",\"page_cache\":{{\"demand_paging_available\":{},\"heap_open_bytes\":{},\"heap_opens\":{},\
         \"demand_paged_opens\":{},\"spill_open_bytes\":{},\"spill_opens\":{},\
         \"disk_footprint_bytes\":{},\"store_requests\":{},\"store_fetched_bytes\":{}}}",
        lucene_store::page_cache::demand_paging_available(),
        s.heap_open_bytes,
        s.heap_opens,
        s.demand_paged_opens,
        s.spill_open_bytes,
        s.spill_opens,
        s.disk_footprint_bytes,
        s.requests,
        s.fetched_bytes,
    )?;
    Ok(())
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

const STATS_PARAMS: &[&str] = &[
    "timeout",
    "level",
    "groups",
    "fields",
    "completion_fields",
    "fielddata_fields",
    "include_segment_file_sizes",
    "nodeId",
    "metric",
    "index_metric",
    "detailed",
    "include_all",
    "top",
];

/// Registers the node stats and cluster stats routes.
///
/// # Errors
///
/// A route registered twice.
pub(super) fn routes(router: Router, service: &Arc<NodesService>) -> Result<Router, RouteError> {
    let mut router = router;
    for path in [
        "/_nodes/stats",
        "/_nodes/stats/{metric}",
        "/_nodes/{node_id}/stats",
        "/_nodes/{node_id}/stats/{metric}",
        "/_nodes/stats/{metric}/{index_metric}",
        "/_nodes/{node_id}/stats/{metric}/{index_metric}",
    ] {
        let service = Arc::clone(service);
        router = router.route(
            Method::Get,
            path,
            STATS_PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.stats(req, resp, None),
        )?;
    }
    // When the node is named "stats", stock gives its stats path
    // precedence over the cluster-wide index submetric route.
    let stats = Arc::clone(service);
    router = router.route(
        Method::Get,
        "/_nodes/stats/stats/{metric}",
        STATS_PARAMS,
        move |req: &mut Request<'_>, resp: &mut Response<'_>| stats.stats(req, resp, Some("stats")),
    )?;
    for path in [
        "/_cluster/stats",
        "/_cluster/stats/nodes/{node_id}",
        "/_cluster/stats/{metric}/nodes/{node_id}",
        "/_cluster/stats/{metric}/{index_metric}/nodes/{node_id}",
    ] {
        let service = Arc::clone(service);
        router = router.route(
            Method::Get,
            path,
            &["timeout", "nodeId", "metric", "index_metric"],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.cluster_stats(req, resp),
        )?;
    }
    Ok(router)
}

#[cfg(test)]
mod page_cache_tests {
    use super::{thread_pool, write_page_cache};
    use crate::nodes_route::GateCounts;
    use lucene_store::page_cache::{PageCache, PageCacheConfig};

    // docs/specs/page-cache-file-limits AC-4
    #[test]
    fn the_page_caches_counters_are_reported_as_numbers_beside_whether_demand_paging_works() {
        let cache = PageCache::new(PageCacheConfig::default()).expect("cache");
        let mut out = b"{\"x\":0".to_vec();
        write_page_cache(&mut out, &cache).expect("written");
        out.push(b'}');
        let v: serde_json::Value = serde_json::from_slice(&out).expect("JSON");
        let section = &v["page_cache"];
        for key in [
            "heap_open_bytes",
            "heap_opens",
            "demand_paged_opens",
            "spill_open_bytes",
            "spill_opens",
            "disk_footprint_bytes",
            "store_requests",
            "store_fetched_bytes",
        ] {
            assert_eq!(section[key], 0, "{key} of a cache nothing has read");
        }
        assert_eq!(
            section["demand_paging_available"],
            lucene_store::page_cache::demand_paging_available()
        );
    }

    // docs/specs/node-stats AC-7
    #[test]
    fn the_search_pool_is_the_search_gates_counters_and_the_others_stay_zeros() {
        let draw = |gate| {
            let mut out = b"{\"x\":0".to_vec();
            thread_pool(&mut out, gate).expect("written");
            out.push(b'}');
            serde_json::from_slice::<serde_json::Value>(&out).expect("JSON")["thread_pool"].clone()
        };
        let gate = GateCounts {
            slots: 8,
            in_use: 3,
            waiting: 2,
            admitted: 41,
            overflow: 6,
        };
        let pools = draw(Some(gate));
        let search = &pools["search"];
        assert_eq!(search["threads"], 8);
        assert_eq!(search["largest"], 8);
        assert_eq!(search["active"], 3);
        assert_eq!(search["queue"], 2);
        assert_eq!(search["completed"], 41);
        assert_eq!(search["rejected"], 6, "searches that ran past a full gate");
        assert_eq!(pools["write"]["completed"], 0);
        assert_eq!(pools["get"]["threads"], 0);
        assert_eq!(draw(None)["search"]["threads"], 0, "no gate installed");
    }
}
