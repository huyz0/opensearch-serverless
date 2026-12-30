//! The nodes-level actions a Java node fans out to every member: node
//! info, node stats, node usage and hot threads, answered on the transport
//! worker from what the member is and reads of its host, and the security
//! plugin's reload broadcast, which a member answers as reloaded: it holds
//! no security configuration, and an unanswered broadcast fails the change
//! that sent it.
//!
//! A member reports the metrics it can say truthfully and leaves the rest
//! absent, as stock leaves out a metric it was not asked for. A Java
//! manager validates a new ingest or search pipeline by asking every node
//! for that one metric and reading each answer's processors, so a member
//! answering it, absent or empty, would fail every pipeline put. Asked for
//! those metrics alone, a member refuses by name and is left out of the
//! check, as it runs no pipeline; asked for them among others (`GET
//! _nodes`), it answers with them absent, which every reader of a full
//! answer allows. The cluster stats action stays unanswered for the
//! same reason: stock's aggregation reads JVM figures of every node that
//! answers, and a member has none.

use std::sync::Arc;

use oss_stock_wire::Error as WireError;
use oss_stock_wire::nodes::config_update::{
    self, ConfigUpdateNodeRequest, ConfigUpdateNodeResponse,
};
use oss_stock_wire::nodes::{
    HotThreadsRequest, HttpInfo, NodeHotThreads, NodeIndicesStats, NodeInfo, NodeStats, NodeUsage,
    NodesInfoRequest, NodesStatsRequest, NodesUsageRequest, ScriptStats, TransportInfo, actions,
};
use oss_stock_wire::stats::Flag;
use oss_transport::exception::RemoteException;
use oss_transport::node::{DiscoveryNode, TransportAddress};
use oss_transport::server::{Handler, Handlers, Request};
use oss_transport::stream::{Input, Output};
use oss_transport::traffic::Traffic;
use oss_transport::version::WireVersion;

use super::errors;
use super::host::{Host, now_millis};

/// The info metrics a member has nothing for, which a pipeline put asks
/// for alone.
const PIPELINE_INFO: [&str; 2] = ["ingest", "search_pipelines"];

/// What a member answers from: itself, its settings and its host.
pub(crate) struct Local {
    node: DiscoveryNode,
    /// The node settings reported, sorted by key.
    settings: Vec<(String, String)>,
    host: Host,
    /// Where the member serves HTTP, once its listener is up.
    http: std::sync::OnceLock<HttpInfo>,
    /// Wakes the security mirror's writer on the plugin's reload broadcast.
    pub(crate) mirror: super::security_mirror::Nudge,
}

impl Local {
    /// The member `node` of `cluster`, its traffic counted in `traffic`.
    pub(crate) fn new(node: DiscoveryNode, cluster: &str, traffic: Arc<Traffic>) -> Self {
        let mut settings = vec![
            ("cluster.name".to_owned(), cluster.to_owned()),
            ("node.name".to_owned(), node.name.clone()),
        ];
        settings.sort();
        Self {
            node,
            settings,
            host: Host::new(traffic),
            http: std::sync::OnceLock::new(),
            mirror: super::security_mirror::Nudge::default(),
        }
    }

    /// [`Self::new`], reporting the stock copies' directory `stock_dir` of
    /// a member holding them as its data path, made at start so the
    /// node's fs statistics report its disk before the first copy lands.
    ///
    /// # Errors
    ///
    /// The directory not made.
    pub(crate) fn of_member(
        node: DiscoveryNode,
        cluster: &str,
        traffic: Arc<Traffic>,
        stock_dir: Option<&std::path::Path>,
    ) -> Result<Self, String> {
        let local = Self::new(node, cluster, traffic);
        let Some(dir) = stock_dir else {
            return Ok(local);
        };
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("the stock copies' directory [{}]: {e}", dir.display()))?;
        // ALLOC: the path, once a start.
        Ok(local.with_data_path(dir.to_path_buf()))
    }

    /// This member reporting the volume under `dir` as its one data path:
    /// the stock copies' directory of a member holding them, which Java's
    /// disk threshold decider reads to keep copies off a full disk.
    #[must_use]
    pub(crate) fn with_data_path(mut self, dir: std::path::PathBuf) -> Self {
        self.host.set_dir(dir);
        self
    }

    /// Reports the HTTP listener bound at `bound`, taking bodies up to
    /// `max_content_length` bytes. A listener on every address publishes the
    /// member's transport address with the listener's port. Set once; a later
    /// call changes nothing.
    pub(crate) fn serving_http(&self, bound: std::net::SocketAddr, max_content_length: u64) {
        let ip = if bound.ip().is_unspecified() {
            self.node.address.ip
        } else {
            bound.ip()
        };
        let address = |ip: std::net::IpAddr| TransportAddress {
            ip,
            // ALLOC: one address's text, once.
            host: ip.to_string(),
            port: i32::from(bound.port()),
        };
        let _ = self.http.set(HttpInfo {
            // ALLOC: one address, once.
            bound: vec![address(bound.ip())],
            publish: address(ip),
            max_content_length: i64::try_from(max_content_length).unwrap_or(i64::MAX),
        });
    }

    /// `NodeService.info` for `request`.
    ///
    /// # Errors
    ///
    /// Ingest or search pipeline info asked for alone, refused by name.
    pub(crate) fn info(&self, request: &NodesInfoRequest) -> Result<NodeInfo, RemoteException> {
        let pipelines_only = !request.metrics.is_empty()
            && request
                .metrics
                .iter()
                .all(|m| PIPELINE_INFO.contains(&m.as_str()));
        if pipelines_only {
            return Err(errors::illegal_argument(&format!(
                // ALLOC: one message per refused request.
                "node [{}] does not report {:?} info: it runs no pipeline processor, and an empty list would fail every pipeline put",
                self.node.name, request.metrics
            )));
        }
        // ALLOC: the answer's node, settings and addresses, a few hundred
        // bytes, dropped once written.
        Ok(NodeInfo {
            node: self.node.clone(),
            version: WireVersion::SHELL,
            build: Host::build(),
            total_indexing_buffer: None,
            settings: request.wants("settings").then(|| self.settings.clone()),
            os: request.wants("os").then(|| self.host.os_info()),
            process: request.wants("process").then(Host::process_info),
            thread_pools: request.wants("thread_pool"),
            transport: request.wants("transport").then(|| TransportInfo {
                bound: vec![self.node.address.clone()],
                publish: self.node.address.clone(),
            }),
            http: request
                .wants("http")
                .then(|| self.http.get().cloned())
                .flatten(),
            plugins: request.wants("plugins"),
        })
    }

    /// `NodeService.stats` for `request`.
    ///
    /// # Errors
    ///
    /// A stats level stock does not know, refused by name as stock does.
    pub(crate) fn stats(&self, request: &NodesStatsRequest) -> Result<NodeStats, RemoteException> {
        let indices = if !Flag::ALL.iter().any(|f| request.indices.has(*f)) {
            None
        } else {
            Some(NodeIndicesStats::empty(&request.indices).map_err(malformed)?)
        };
        let (os, process) = if request.wants("os") || request.wants("process") {
            let (os, process) = self.host.os_and_process();
            (
                request.wants("os").then_some(os),
                request.wants("process").then_some(process),
            )
        } else {
            (None, None)
        };
        // ALLOC: the answer's node and readings, a few KiB, dropped once
        // written.
        Ok(NodeStats {
            node: self.node.clone(),
            timestamp: now_millis(),
            indices,
            os,
            process,
            thread_pools: request.wants("thread_pool"),
            fs: request.wants("fs").then(|| self.host.fs()),
            transport: request.wants("transport").then(|| self.host.transport()),
            breakers: request.wants("breaker"),
            script: request.wants("script").then(ScriptStats::default),
        })
    }

    /// `NodeService.usage`: this node counts no REST action or
    /// aggregation, so each asked map is empty.
    pub(crate) fn usage(&self, request: &NodesUsageRequest) -> NodeUsage {
        // ALLOC: the answer's node, dropped once written.
        NodeUsage {
            node: self.node.clone(),
            timestamp: now_millis(),
            since: self.host.started,
            rest: request.rest_actions.then(Vec::new),
            aggregations: request.aggregations,
        }
    }

    /// Hot threads: this node does not sample its threads, and says so in
    /// the report's text. The Java node that asked heads it with the node.
    pub(crate) fn hot_threads(&self, request: &HotThreadsRequest) -> NodeHotThreads {
        // ALLOC: the answer's node and a one-line report.
        NodeHotThreads {
            node: self.node.clone(),
            text: format!(
                "Hot threads at {}, interval={}ms, busiestThreads={}, ignoreIdleThreads={}:\n   \n   [{}] threads are not sampled on this node\n",
                now_millis(),
                interval_millis(request),
                request.threads,
                request.ignore_idle,
                request.kind,
            ),
        }
    }
}

/// The request's sampling interval in milliseconds, for the report.
fn interval_millis(request: &HotThreadsRequest) -> i64 {
    const MILLIS_PER_UNIT: [i64; 7] = [0, 0, 1, 1_000, 60_000, 3_600_000, 86_400_000];
    let per = MILLIS_PER_UNIT
        .get(usize::from(request.interval.unit))
        .copied()
        .unwrap_or(0);
    request.interval.duration.saturating_mul(per)
}

/// A request or answer that breaks the encoding, as the Java's
/// `IllegalArgumentException`.
fn malformed(error: WireError) -> RemoteException {
    errors::illegal_argument(&error.to_string())
}

/// Which nodes-level action a handler answers.
#[derive(Clone, Copy)]
enum Action {
    Info,
    Stats,
    Usage,
    HotThreads,
    /// The security plugin's reload broadcast after a change to its
    /// configuration: answered at once, as the member holds none of it.
    SecurityConfigUpdate,
}

struct NodesHandler {
    local: Arc<Local>,
    action: Action,
}

impl Handler for NodesHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let input = &mut Input::new(request.message);
        let local = &self.local;
        let written = match self.action {
            Action::Info => {
                let asked = NodesInfoRequest::read(input).map_err(malformed)?;
                local.info(&asked)?.write(out)
            }
            Action::Stats => {
                let asked = NodesStatsRequest::read(input).map_err(malformed)?;
                local.stats(&asked)?.write(out)
            }
            Action::Usage => {
                let asked = NodesUsageRequest::read(input).map_err(malformed)?;
                local.usage(&asked).write(out)
            }
            Action::HotThreads => {
                let asked = HotThreadsRequest::read(input).map_err(malformed)?;
                local.hot_threads(&asked).write(out)
            }
            Action::SecurityConfigUpdate => {
                let asked =
                    ConfigUpdateNodeRequest::read(input, request.version).map_err(malformed)?;
                oss_obs::info!(
                    "the stock cluster's security configuration changed",
                    types = asked.config_types.join(",").as_str()
                );
                local.mirror.nudge();
                ConfigUpdateNodeResponse {
                    node: local.node.clone(),
                    updated: asked.config_types,
                    message: None,
                }
                .write(out)
            }
        };
        written.map_err(malformed)
    }
}

/// Adds the nodes-level actions' handlers, answering from `local`.
pub(crate) fn add_handlers(handlers: &mut Handlers, local: &Arc<Local>) {
    for (name, action) in [
        (actions::INFO, Action::Info),
        (actions::STATS, Action::Stats),
        (actions::USAGE, Action::Usage),
        (actions::HOT_THREADS, Action::HotThreads),
        (config_update::ACTION, Action::SecurityConfigUpdate),
    ] {
        handlers.insert(
            name.to_owned(),
            Arc::new(NodesHandler {
                local: Arc::clone(local),
                action,
            }) as Arc<dyn Handler>,
        );
    }
}

#[cfg(test)]
#[path = "nodes_tests.rs"]
mod tests;
