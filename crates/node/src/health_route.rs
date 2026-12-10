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
    Health, IndexHealth, IndexInput, NodeCondition, Params, ShardState, Short, Status,
    compute_with_short, refuse,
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

mod short;
mod source;
mod store;
pub use source::{HealthSource, LiveMembers};
pub use store::StoreHealth;

/// Serves the health routes over a [`HealthSource`].
pub struct HealthService {
    source: Arc<dyn HealthSource>,
    cluster: String,
}

/// What a health request asked for, once read.
struct Ask {
    indices: Vec<String>,
    wait_for_status: Option<String>,
    wait_for_nodes: Option<NodeCondition>,
    per_shard: bool,
}

impl HealthService {
    /// A service over `source`, answering as the cluster named `cluster`.
    pub fn new(source: Arc<dyn HealthSource>, cluster: &str) -> Self {
        Self {
            source,
            // ALLOC: the name, once a node.
            cluster: cluster.to_owned(),
        }
    }

    fn compute(&self, ask: &Ask) -> Health {
        // ALLOC: one entry an index asked about.
        let (inputs, per_index): (Vec<(String, IndexInput)>, Vec<usize>) = ask
            .indices
            .iter()
            .map(|name| {
                let (input, short) = self.source.index_short(name);
                ((name.clone(), input), short)
            })
            .unzip();
        let total = if ask.indices.is_empty() {
            self.source.short_total()
        } else {
            0
        };
        let short = Short {
            total,
            per_index: &per_index,
        };
        compute_with_short(self.source.nodes().ok_or(()), &inputs, ask.per_shard, short)
    }

    /// Reads until the wait holds or `timeout` passes.
    fn await_health(&self, ask: &Ask, timeout: Duration) -> Health {
        let deadline = Instant::now().checked_add(timeout);
        let mut health = self.compute(ask);
        loop {
            if health.satisfied(ask.wait_for_status.as_deref(), ask.wait_for_nodes.as_ref()) {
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
        };
        if let Some(reason) = refuse(&params) {
            return Err(error(501, "unsupported_health_parameter", reason));
        }
        let wait_for_nodes = match req.param("wait_for_nodes") {
            None => None,
            Some(text) => Some(NodeCondition::parse(&text).ok_or_else(|| {
                // ALLOC: error path; one message.
                error(
                    400,
                    "invalid_parameter",
                    format!(
                        "wait_for_nodes must be a number, or one of >=N, >N, <=N, <N, ge(N), gt(N), \
                         le(N), lt(N); got [{text}]"
                    ),
                )
            })?),
        };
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
        let health = self.await_health(&ask, timeout);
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
        let satisfied =
            health.satisfied(ask.wait_for_status.as_deref(), ask.wait_for_nodes.as_ref());
        let status = if satisfied { 200 } else { 408 };
        // ALLOC: the body, bounded by the indices and shards asked about.
        let mut out = Vec::new();
        self.render(&mut out, &health, &ask, satisfied)?;
        resp.send(status, JSON, &out)
    }

    fn render(
        &self,
        out: &mut Vec<u8>,
        health: &Health,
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
        if scoped {
            out.write_all(b",\"indices\":{")?;
            for (i, (name, each)) in health.indices.iter().enumerate() {
                if i > 0 {
                    out.write_all(b",")?;
                }
                write_json_str(&mut *out, name)?;
                out.write_all(b":")?;
                index(out, each, ask.per_shard)?;
            }
            out.write_all(b"}")?;
        }
        out.write_all(b"}")?;
        Ok(())
    }
}

fn index(out: &mut Vec<u8>, each: &IndexHealth, per_shard: bool) -> Result<(), RestError> {
    write!(
        out,
        "{{\"status\":\"{}\",\"number_of_shards\":{},\"number_of_replicas\":0,\"active_primary_shards\":{a},\
         \"active_shards\":{a},\"relocating_shards\":0,\"initializing_shards\":0,\"unassigned_shards\":{},\
         \"dormant_shards\":{}",
        each.status.as_str(),
        each.counts.shards,
        each.counts.unservable.saturating_add(each.counts.short),
        each.counts.dormant,
        a = each.counts.active,
    )?;
    if per_shard {
        out.write_all(b",\"shards\":{")?;
        for (i, (shard, state)) in each.per_shard.iter().enumerate() {
            if i > 0 {
                out.write_all(b",")?;
            }
            let (colour, word) = match state {
                ShardState::Owned => (Status::Green, "owned"),
                ShardState::Dormant => (Status::Green, "dormant"),
                ShardState::Unservable => (Status::Red, "unservable"),
            };
            write!(
                out,
                "\"{shard}\":{{\"status\":\"{}\",\"state\":\"{word}\",\"number_of_replicas\":0}}",
                colour.as_str()
            )?;
        }
        out.write_all(b"}")?;
    }
    out.write_all(b"}")?;
    Ok(())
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
    ) -> Result<Self, crate::assemble::AssembleError> {
        let info = Arc::new(crate::info_route::InfoService::new(node, cluster));
        let (role, repair) = (Arc::clone(&self.role), Arc::clone(&self.repair));
        let gc = Arc::clone(&self.gc);
        let search = Arc::clone(&self.search);
        let (quorum, writer) = (Arc::clone(&self.quorum_log), Arc::clone(&self.role));
        let tail_writer = Arc::clone(&self.role);
        let nodes = Arc::new(
            crate::nodes_route::NodesService::new(Arc::clone(&source), node, cluster, Some(http))
                .with_quorum_log(Box::new(move || {
                    let replica = quorum.get().and_then(|s| s.stats_json());
                    crate::quorum_peer::section(replica, writer.quorum_log_stats())
                }))
                .with_tail(Box::new(move || tail_writer.tail_stats_json()))
                .with_cost(crate::cost_stats::stats_section(
                    Arc::clone(&self.cost),
                    Arc::clone(&self.search),
                ))
                .with_copies(Box::new(move || {
                    copies_section(
                        role.gating_copy_gates().map(|g| g.stats_json()),
                        &[
                            ("repair", repair.get().map(|r| r.stats().json())),
                            ("gc", gc.get().map(|draw| draw())),
                            (
                                "scrub",
                                search
                                    .local_copies()
                                    .map(|c| c.scrub_stats())
                                    .filter(|s| {
                                        s.cycles.load(std::sync::atomic::Ordering::Relaxed) > 0
                                    })
                                    .map(|s| s.json()),
                            ),
                            (
                                "peer_reads",
                                search
                                    .local_copies()
                                    .and_then(|c| c.peer_stats())
                                    .map(|s| s.json()),
                            ),
                            (
                                "read_through",
                                search
                                    .local_copies()
                                    .and_then(|c| c.read_through_stats())
                                    .map(|s| s.json()),
                            ),
                            (
                                "shed",
                                search.local_copies().and_then(|c| c.shed_stats_json()),
                            ),
                        ],
                    )
                })),
        );
        let health = Arc::new(HealthService::new(Arc::clone(&source), cluster));
        self.router = routes(self.router, health)
            .and_then(|r| crate::info_route::routes(r, info))
            .and_then(|r| crate::nodes_route::routes(r, nodes))
            .and_then(|r| crate::cat_node_route::routes(r, source, node))
            .and_then(|r| crate::plugins::cat_routes(r, node))
            .map_err(crate::assemble::AssembleError::Route)?;
        Ok(self)
    }
}

/// The `serverless_copies` stats section: the publish gates' object, with
/// each of `parts` that is there under its name: the repair's under
/// `repair` (docs/specs/ebs-repair AC-6), the peer copies' under
/// `peer_reads` (docs/specs/ebs-peer-reads AC-7), the sheds' under `shed`
/// (docs/specs/ebs-disk-shed AC-8), the per-node GC's under `gc`
/// (docs/specs/ebs-node-gc).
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
mod copies_section_tests {
    use super::copies_section;

    // docs/specs/ebs-repair AC-6
    #[test]
    fn the_repair_joins_the_gates_section_or_stands_alone() {
        let repair = || Some("{\"pending\":1}".to_owned());
        let none = [("repair", None), ("peer_reads", None)];
        assert_eq!(copies_section(None, &none), None);
        let gates = Some("{\"mode\":\"off\"}".to_owned());
        assert_eq!(copies_section(gates.clone(), &none), gates);
        let one = [("repair", repair()), ("peer_reads", None)];
        assert_eq!(
            copies_section(Some("{\"mode\":\"off\",\"x\":{}}".to_owned()), &one).as_deref(),
            Some("{\"mode\":\"off\",\"x\":{},\"repair\":{\"pending\":1}}")
        );
        assert_eq!(
            copies_section(None, &one).as_deref(),
            Some("{\"repair\":{\"pending\":1}}")
        );
        assert_eq!(
            copies_section(Some("{}".to_owned()), &one).as_deref(),
            Some("{\"repair\":{\"pending\":1}}")
        );
    }

    // docs/specs/ebs-peer-reads AC-7
    #[test]
    fn the_peer_reads_join_the_section_beside_the_repair() {
        let both = [
            ("repair", Some("{\"pending\":1}".to_owned())),
            ("peer_reads", Some("{\"calls\":2}".to_owned())),
        ];
        assert_eq!(
            copies_section(Some("{\"mode\":\"off\"}".to_owned()), &both).as_deref(),
            Some("{\"mode\":\"off\",\"repair\":{\"pending\":1},\"peer_reads\":{\"calls\":2}}")
        );
        assert_eq!(
            copies_section(None, &both[1..]).as_deref(),
            Some("{\"peer_reads\":{\"calls\":2}}")
        );
    }
}
