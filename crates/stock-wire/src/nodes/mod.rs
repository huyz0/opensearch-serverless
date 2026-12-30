//! The nodes-level actions every member of a stock cluster answers: node
//! info, node stats, node usage and hot threads.
//!
//! A Java node fans `GET _nodes`, `_nodes/stats`, `_cat/nodes` and the
//! cluster info service's disk poll out to every node as one per-node
//! request each (`cluster:monitor/nodes/info[n]` and so on). The requests
//! are read and written; the responses are only written, since this node
//! answers them, except a Java node's `http` and `plugins` info, which a
//! member asks for to find where to forward HTTP requests (`peer`). A response carries what this node can say
//! truthfully and leaves the rest absent, as stock leaves out a metric it
//! was not asked for.

pub mod config_update;
pub mod indices;
pub mod info;
pub mod peer;
pub mod request;
pub mod stats;
pub mod usage;

pub use indices::{Level, NodeIndicesStats, StatusCounters};
pub use info::{Build, NodeInfo, OsInfo, ProcessInfo, TransportInfo};
pub use peer::{HttpInfo, PeerInfo, PluginInfo, PluginsAndModules};
pub use request::{
    HotThreadsRequest, NodesHeader, NodesInfoRequest, NodesStatsRequest, NodesUsageRequest,
};
pub use stats::{FsInfo, FsPath, NodeStats, OsStats, ProcessStats, ScriptStats, TransportStats};
pub use usage::{NodeHotThreads, NodeUsage};

use oss_transport::stream::Output;

use crate::Error;

/// The per-node action names (`TransportNodesAction` adds `[n]`).
pub mod actions {
    /// `NodesInfoAction.NAME` plus `[n]`.
    pub const INFO: &str = "cluster:monitor/nodes/info[n]";
    /// `NodesStatsAction.NAME` plus `[n]`.
    pub const STATS: &str = "cluster:monitor/nodes/stats[n]";
    /// `NodesUsageAction.NAME` plus `[n]`.
    pub const USAGE: &str = "cluster:monitor/nodes/usage[n]";
    /// `NodesHotThreadsAction.NAME` plus `[n]`.
    pub const HOT_THREADS: &str = "cluster:monitor/nodes/hot_threads[n]";
    /// `ClusterStatsAction.NAME` plus `[n]`.
    pub const CLUSTER_STATS: &str = "cluster:monitor/stats[n]";
}

/// `writeShort`: two bytes, big-endian.
fn short(out: &mut Output<'_>, value: i16) -> Result<(), Error> {
    Ok(out.bytes(&value.to_be_bytes())?)
}

/// `writeDouble`: the IEEE bits as a long.
fn double(out: &mut Output<'_>, value: f64) -> Result<(), Error> {
    Ok(out.bytes(&value.to_bits().to_be_bytes())?)
}
