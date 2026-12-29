//! `GET /_cluster/health[/{index}]` and `GET /_cat/health`.
//!
//! Ported from `serverless/shell/src/main/java/org/opensearch/serverless/rest/ClusterHealthHandler.java`.
//! The judging (what a head says, how a status follows, whether a wait is
//! over) and the refusals' words are `oss_coordinator::cluster::health`'s;
//! this asks a [`HealthSource`], polls while a wait holds and draws the
//! answer. The colours mean what that module says: green is every shard
//! asked about can be served, red is some cannot be, and yellow is a
//! writer's lease saying it holds commits back for want of copies.

use std::io::Write;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_coordinator::cat::health::answer;
use oss_coordinator::cluster::health::{
    ActiveShards, Ebs, Health, NodeCondition, Params, Short, Status, compute_with_ebs, invalid,
    refuse,
};
use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router, write_json_str};

use crate::route_util::{flag, refuse as error, send_table};
use crate::time_value::time_millis;

#[path = "health_route/params.rs"]
mod params;
use params::{CAT_PARAMS, CLUSTER_PARAMS};

/// How long a health wait lasts when the caller does not say.
const DEFAULT_TIMEOUT_MILLIS: u64 = 30_000;

/// How often a wait reads again.
const POLL: Duration = Duration::from_millis(200);

mod ebs;
mod index_render;
use index_render::index;
mod short;
mod source;
mod store;
pub use ebs::IndexEbs;
pub use source::{HealthSource, LiveMembers};
pub use store::StoreHealth;

/// Each index asked about kept on node disks, and the most such indices a
/// live node keeps copies of (docs/specs/ebs-health).
type OnDisks = (Vec<bool>, u32);

/// What `_cluster/health` shows under `serverless_warnings`.
pub type Warnings = Arc<dyn crate::plugin_gates::StockWatch>;

/// Serves the health routes over a [`HealthSource`].
pub struct HealthService {
    source: Arc<dyn HealthSource>,
    cluster: String,
    warnings: Option<Warnings>,
}

/// What a health request asked for, once read.
struct Ask {
    indices: Vec<String>,
    wait_for_status: Option<String>,
    wait_for_nodes: Option<NodeCondition>,
    wait_for_active: Option<ActiveShards>,
    per_shard: bool,
}

impl HealthService {
    /// A service over `source`, answering as the cluster named `cluster`.
    pub fn new(source: Arc<dyn HealthSource>, cluster: &str) -> Self {
        Self {
            source,
            // ALLOC: the name, once a node.
            cluster: cluster.to_owned(),
            warnings: None,
        }
    }

    /// The service, showing what `warnings` gives under
    /// `serverless_warnings` (a route node's check of the stock cluster,
    /// ADR 0218 section 9); the key is left out when it gives nothing.
    #[must_use]
    pub fn with_warnings(mut self, warnings: Option<Warnings>) -> Self {
        self.warnings = warnings;
        self
    }

    /// The health of the whole cluster, as `GET /_cluster/health` answers it
    /// with no index: no store request, the node count from the membership.
    pub(crate) fn cluster_body(&self) -> Option<serde_json::Value> {
        let ask = Ask {
            indices: Vec::new(),
            wait_for_status: None,
            wait_for_nodes: None,
            wait_for_active: None,
            per_shard: false,
        };
        let health = self.compute(&ask);
        // ALLOC: the body, a few hundred bytes with no index.
        let mut out = Vec::new();
        self.render(&mut out, (&health.0, &health.1), &ask, true)
            .ok()?;
        serde_json::from_slice(&out).ok()
    }

    /// The health, and what leases say of indices on node disks: each
    /// index's flag and the lower bound of such indices.
    fn compute(&self, ask: &Ask) -> (Health, OnDisks) {
        // ALLOC: one entry an index asked about.
        let mut inputs = Vec::with_capacity(ask.indices.len());
        // ALLOC: as above.
        let mut per_index = Vec::with_capacity(ask.indices.len());
        // ALLOC: as above.
        let mut ebs_status = Vec::with_capacity(ask.indices.len());
        // ALLOC: as above.
        let mut flags = Vec::with_capacity(ask.indices.len());
        for name in &ask.indices {
            let (input, short, each) = self.source.index_ebs(name);
            inputs.push((name.clone(), input));
            per_index.push(short);
            ebs_status.push(each.status);
            flags.push(each.on_disks);
        }
        let leases = ebs::leases(self.source.as_ref());
        let total = if ask.indices.is_empty() {
            self.source.short_total()
        } else {
            0
        };
        let short = Short {
            total,
            per_index: &per_index,
        };
        let ebs = Ebs {
            cluster: leases.cluster(),
            per_index: &ebs_status,
        };
        let health = compute_with_ebs(
            self.source.nodes().ok_or(()),
            &inputs,
            ask.per_shard,
            short,
            ebs,
        );
        (health, (flags, leases.at_least()))
    }

    /// Reads until the wait holds or `timeout` passes.
    fn await_health(&self, ask: &Ask, timeout: Duration) -> (Health, OnDisks) {
        let deadline = Instant::now().checked_add(timeout);
        let mut health = self.compute(ask);
        loop {
            if health.0.satisfied(
                ask.wait_for_status.as_deref(),
                ask.wait_for_nodes.as_ref(),
                ask.wait_for_active,
            ) {
                return health;
            }
            let left = deadline.map_or(Duration::MAX, |d| {
                d.saturating_duration_since(Instant::now())
            });
            if left.is_zero() {
                return health;
            }
            std::thread::sleep(POLL.min(left));
            health = self.compute(ask);
        }
    }

    fn ask(req: &Request<'_>) -> Result<(Ask, Duration, Option<String>), RestError> {
        let cat = req.raw_path().starts_with("/_cat");
        let status = req.param("wait_for_status");
        let level = req.param("level");
        let events = req.param("wait_for_events");
        let active = req.param("wait_for_active_shards");
        let params = Params {
            cat,
            cat_unsupported: None,
            wait_for_status: status.as_deref(),
            wait_for_active_shards: active.as_deref(),
            wait_for_events: events.as_deref(),
            level: level.as_deref().unwrap_or("cluster"),
            indexed: req.path_param("index").is_some(),
        };
        if let Some(reason) = invalid(&params) {
            return Err(error(400, "illegal_argument_exception", reason));
        }
        if let Some(reason) = refuse(&params) {
            return Err(error(501, "unsupported_health_parameter", reason));
        }
        let wait_for_nodes = params::wait_for_nodes(req.param("wait_for_nodes").as_deref())?;
        // ALLOC: one entry a name in the request, bounded by its length.
        let indices: Vec<String> = req
            .path_param("index")
            .map(|names| {
                names
                    .split(',')
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let timeout = match req.param("timeout") {
            Some(text) => time_millis("timeout", &text)?,
            None => DEFAULT_TIMEOUT_MILLIS,
        };
        let ask = Ask {
            indices,
            wait_for_status: status.map(|s| s.into_owned()),
            wait_for_nodes,
            wait_for_active: active.and_then(|a| ActiveShards::parse(&a).ok()),
            per_shard: level.as_deref() == Some("shards"),
        };
        let format = req.param("format").map(|f| f.into_owned());
        Ok((ask, Duration::from_millis(timeout), format))
    }

    /// `GET /_cluster/health[/{index}]` and `GET /_cat/health`.
    pub fn handle(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        cat: bool,
    ) -> Result<(), RestError> {
        let (ask, timeout, format) = Self::ask(req)?;
        let verbose = flag(req, "v", false);
        let (health, on_disks) = self.await_health(&ask, timeout);
        if let Some(missing) = &health.missing {
            return Err(crate::get_route::index_not_found(missing));
        }
        if cat {
            let now = flag(req, "ts", true).then(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs())
            });
            let table = answer(
                &self.cluster,
                &health,
                now,
                (format.as_deref(), verbose),
                (req.param("h").as_deref(), req.param("s").as_deref()),
            )
            .map_err(RestError::illegal_argument)?;
            return send_table(resp, &table);
        }
        let satisfied = health.satisfied(
            ask.wait_for_status.as_deref(),
            ask.wait_for_nodes.as_ref(),
            ask.wait_for_active,
        );
        let status = if satisfied { 200 } else { 408 };
        // ALLOC: the body, bounded by the indices and shards asked about.
        let mut out = Vec::new();
        self.render(&mut out, (&health, &on_disks), &ask, satisfied)?;
        resp.send(status, JSON, &out)
    }

    fn render(
        &self,
        out: &mut Vec<u8>,
        (health, (flags, at_least)): (&Health, &OnDisks),
        ask: &Ask,
        satisfied: bool,
    ) -> Result<(), RestError> {
        out.write_all(b"{\"cluster_name\":")?;
        write_json_str(&mut *out, &self.cluster)?;
        write!(out, ",\"status\":\"{}\"", health.status.as_str())?;
        let scoped = !health.indices.is_empty();
        if !scoped {
            out.write_all(b",\"status_scope\":\"control_plane\"")?;
        }
        write!(
            out,
            ",\"timed_out\":{},\"number_of_nodes\":{n},\"discovered_cluster_manager\":false,\"number_of_data_nodes\":{n}",
            !satisfied,
            n = health.nodes
        )?;
        if scoped {
            // As stock: the copies missing count in the whole, so the
            // percent falls while shards are short.
            let total = health
                .active_shards
                .saturating_add(health.unservable_shards)
                .saturating_add(health.short_shards);
            let percent = if total == 0 {
                100.0
            } else {
                100.0 * health.active_shards as f64 / total as f64
            };
            write!(
                out,
                ",\"complete\":true,\"active_primary_shards\":{a},\"active_shards\":{a},\"relocating_shards\":0,\
                 \"initializing_shards\":0,\"unassigned_shards\":{u},\"delayed_unassigned_shards\":0,\
                 \"dormant_shards\":{d},\"active_shards_percent_as_number\":{percent:?},\
                 \"active_shards_percent\":\"{percent:.1}%\"",
                a = health.active_shards,
                u = health.unservable_shards.saturating_add(health.short_shards),
                d = health.dormant_shards,
            )?;
        } else {
            // Active shards are not counted without an index (that would read
            // every one); these are true without reading any: nothing
            // relocates, initializes or waits for allocation here.
            write!(
                out,
                ",\"complete\":false,\"relocating_shards\":0,\"initializing_shards\":0,\"unassigned_shards\":{},\
                 \"delayed_unassigned_shards\":0,\"active_shards_percent_as_number\":100.0,\"active_shards_percent\":\"100.0%\"",
                health.short_shards,
            )?;
        }
        write!(
            out,
            ",\"number_of_pending_tasks\":0,\"number_of_in_flight_fetch\":0,\"task_max_waiting_in_queue_millis\":0,\
             \"replication\":\"object-store\",\"yellow_reachable\":{}",
            health.status == Status::Yellow,
        )?;
        ebs::presence(out, *at_least)?;
        if let Some(warnings) = self.warnings.as_ref().and_then(|w| w.warnings()) {
            out.write_all(b",\"serverless_warnings\":")?;
            out.write_all(warnings.as_bytes())?;
        }
        if scoped {
            out.write_all(b",\"indices\":{")?;
            for (i, (name, each)) in health.indices.iter().enumerate() {
                if i > 0 {
                    out.write_all(b",")?;
                }
                write_json_str(&mut *out, name)?;
                out.write_all(b":")?;
                index(
                    out,
                    each,
                    flags.get(i).copied().unwrap_or(false),
                    ask.per_shard,
                )?;
            }
            out.write_all(b"}")?;
        }
        out.write_all(b"}")?;
        Ok(())
    }
}

/// The routes of cluster health and the cat health table.
///
/// # Errors
///
/// A route registered twice.
pub fn routes(router: Router, service: Arc<HealthService>) -> Result<Router, RouteError> {
    let table: [(&'static str, bool); 3] = [
        ("/_cluster/health", false),
        ("/_cluster/health/{index}", false),
        ("/_cat/health", true),
    ];
    let mut router = router;
    for (path, cat) in table {
        let service = Arc::clone(&service);
        router = router.route(
            Method::Get,
            path,
            if cat { CAT_PARAMS } else { CLUSTER_PARAMS },
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.handle(req, resp, cat),
        )?;
    }
    Ok(router)
}

#[cfg(feature = "reader")]
impl crate::assemble::Assembled {
    /// Registers `GET /_cluster/health[/{index}]`, `GET /_cat/health`, the
    /// nodes routes over `source`, `GET /_cat/plugins`, and `GET|HEAD /`, answering as node `node`
    /// of the cluster named `cluster`, serving HTTP on `http`. The assembly does not make a source: it needs the
    /// node's membership, which the caller has once it has enrolled.
    ///
    /// # Errors
    ///
    /// [`AssembleError::Route`](crate::assemble::AssembleError::Route) when one of these routes is registered twice.
    pub fn with_health(
        mut self,
        source: Arc<dyn HealthSource>,
        (node, cluster, http): (&str, &str, std::net::SocketAddr),
        io: crate::nodes_route::io::NodeIo,
        warnings: Option<Warnings>,
    ) -> Result<Self, crate::assemble::AssembleError> {
        let info = Arc::new(crate::info_route::InfoService::new(node, cluster));
        let (role, repair) = (Arc::clone(&self.role), Arc::clone(&self.repair));
        let (gc, holder) = (Arc::clone(&self.gc), Arc::clone(&self.holder));
        let search = Arc::clone(&self.search);
        let (quorum, writer) = (Arc::clone(&self.quorum_log), Arc::clone(&self.role));
        let (tail_writer, unlisted) = (Arc::clone(&self.role), warnings.clone());
        let nodes = Arc::new(
            crate::nodes_route::NodesService::new(Arc::clone(&source), node, cluster, Some(http))
                .with_page_cache(Arc::clone(self.search.page_cache()))
                .with_connections(self.router.connection_counters())
                .with_io(io)
                .with_search_slots({
                    let search = Arc::clone(&self.search);
                    Arc::new(move || {
                        search
                            .search_slots_report()
                            .map(|r| crate::nodes_route::gate_counts(&r))
                    })
                })
                .with_quorum_log(Box::new(move || {
                    let replica = quorum.get().and_then(|s| s.stats_json());
                    crate::quorum_peer::section(replica, writer.quorum_log_section_stats())
                }))
                .with_tail(Box::new(move || tail_writer.tail_stats_json()))
                .with_unlisted(Box::new(move || unlisted.as_ref()?.stats()))
                .with_cost(crate::cost_stats::stats_section(
                    Arc::clone(&self.cost),
                    Arc::clone(&self.search),
                ))
                .with_copies(Box::new(move || {
                    let holder_part = holder.get().and_then(|draw| draw());
                    let local = (search.local_copies())
                        .filter(|c| holder_part.is_some() || c.peer_hold().json().is_some())
                        .map(|c| c.stats().json());
                    // ALLOC: the section's few parts, once a stats call.
                    let mut parts = vec![
                        ("repair", repair.get().map(|r| r.stats().json())),
                        ("gc", gc.get().map(|draw| draw())),
                    ];
                    parts.extend(crate::copies_parts::local_parts(search.local_copies()));
                    parts.extend([("holder", holder_part), ("local", local)]);
                    parts.push(("released_runs", role.released_stats().json()));
                    copies_section(role.gating_copy_gates().map(|g| g.stats_json()), &parts)
                })),
        );
        let health =
            Arc::new(HealthService::new(Arc::clone(&source), cluster).with_warnings(warnings));
        let for_monitors = Arc::clone(&health);
        // A second node's set is not reached: the slot is set once.
        let _ = self
            .cluster_health
            .set(Box::new(move || for_monitors.cluster_body()));
        self.router = routes(self.router, health)
            .and_then(|r| crate::info_route::routes(r, info))
            .and_then(|r| crate::nodes_route::routes(r, Arc::clone(&nodes)))
            .and_then(|r| crate::cat_node_route::routes(r, source, node))
            .and_then(|r| {
                nodes.set_routes(r.registrations().collect());
                crate::plugins::cat_routes(r, node)
            })
            .map_err(crate::assemble::AssembleError::Route)?;
        Ok(self)
    }
}

/// The `serverless_copies` stats section: the publish gates' object, with
/// each of `parts` that is there under its name: the repair's under
/// `repair` (docs/specs/ebs-repair AC-6), the peer copies' under
/// `peer_reads` (docs/specs/ebs-peer-reads AC-7), the sheds' under `shed`
/// (docs/specs/ebs-disk-shed AC-8), the per-node GC's under `gc`
/// (docs/specs/ebs-node-gc), the holder's answers and fetches under
/// `holder` and its local copies' counters under `local`
/// (docs/specs/ebs-open-items).
#[cfg(feature = "reader")]
fn copies_section(gates: Option<String>, parts: &[(&str, Option<String>)]) -> Option<String> {
    let mut there = parts
        .iter()
        .filter_map(|(name, part)| part.as_deref().map(|p| (*name, p)))
        .peekable();
    if there.peek().is_none() {
        return gates;
    }
    // The gates' object without its last brace, unless it is empty.
    let open = gates
        .as_deref()
        .and_then(|g| g.trim_end().strip_suffix('}'))
        .filter(|g| g.trim_end() != "{");
    // ALLOC: one stats section a call.
    let mut out = String::with_capacity(256);
    let mut first = open.is_none();
    out.push_str(open.unwrap_or("{"));
    for (name, part) in there {
        if !first {
            out.push(',');
        }
        first = false;
        out.push('"');
        out.push_str(name);
        out.push_str("\":");
        out.push_str(part);
    }
    out.push('}');
    Some(out)
}

#[cfg(all(test, feature = "reader"))]
mod copies_section_tests;
