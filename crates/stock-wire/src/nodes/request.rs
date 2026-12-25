//! The per-node requests of the nodes-level actions.
//!
//! Ported from `server/src/main/java/org/opensearch/action/support/nodes/BaseNodesRequest.java`,
//! `action/admin/cluster/node/info/NodesInfoRequest.java` with
//! `TransportNodesInfoAction.NodeInfoRequest`, `node/stats/NodesStatsRequest.java`
//! with `TransportNodesStatsAction.NodeStatsRequest`, `node/usage/NodesUsageRequest.java`
//! with `TransportNodesUsageAction.NodeUsageRequest`, and
//! `node/hotthreads/NodesHotThreadsRequest.java` with
//! `TransportNodesHotThreadsAction.NodeRequest`, all at 3.10.0. A per-node
//! request is a `TransportRequest` (its parent task) wrapping the whole
//! nodes request, itself a `TransportRequest` with a parent task of its own.

use oss_transport::node::DiscoveryNode;
use oss_transport::stream::{Input, Output, TaskId};

use crate::Error;
use crate::common::{TimeValue, preallocated, write_strings};
use crate::stats::CommonStatsFlags;

const WHAT: &str = "a nodes request";

/// What every per-node request starts with: the two parent tasks and
/// `BaseNodesRequest`'s fields.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NodesHeader {
    /// The per-node request's parent task.
    pub parent: TaskId,
    /// The wrapped nodes request's own parent task.
    pub inner_parent: TaskId,
    /// The node ids or selectors asked for; empty for all.
    pub node_ids: Vec<String>,
    /// The resolved nodes, when the sender kept them (3.10.0 sends none).
    pub concrete_nodes: Option<Vec<DiscoveryNode>>,
    /// The request's timeout, when it has one.
    pub timeout: Option<TimeValue>,
}

impl NodesHeader {
    /// Reads the parent tasks and `BaseNodesRequest`'s fields.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let parent = TaskId::read(input)?;
        let inner_parent = TaskId::read(input)?;
        let node_ids = input.string_array(WHAT)?;
        let concrete_nodes = if input.bool(WHAT)? {
            // A node is at least five strings, an address and a version.
            let count = input.count(16, WHAT)?;
            let mut nodes = preallocated(count);
            for _ in 0..count {
                // ALLOC: one node per 16 bytes left at most, checked by `count`.
                nodes.push(DiscoveryNode::read(input)?);
            }
            Some(nodes)
        } else {
            None
        };
        let timeout = if input.bool(WHAT)? {
            Some(TimeValue::read(input)?)
        } else {
            None
        };
        Ok(Self {
            parent,
            inner_parent,
            node_ids,
            concrete_nodes,
            timeout,
        })
    }

    /// Writes them back.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.parent.write(out)?;
        self.inner_parent.write(out)?;
        write_strings(out, &self.node_ids)?;
        match &self.concrete_nodes {
            None => out.bool(false)?,
            Some(nodes) => {
                out.bool(true)?;
                out.count(nodes.len())?;
                for node in nodes {
                    node.write(out, false)?;
                }
            }
        }
        match &self.timeout {
            None => out.bool(false)?,
            Some(timeout) => {
                out.bool(true)?;
                timeout.write(out)?;
            }
        }
        Ok(())
    }
}

/// `cluster:monitor/nodes/info[n]`'s request.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NodesInfoRequest {
    /// The parent tasks and nodes request fields.
    pub header: NodesHeader,
    /// The metrics asked for, by stock's names (`os`, `jvm`, `ingest`...),
    /// in the order the sender's set iterated them.
    pub metrics: Vec<String>,
}

impl NodesInfoRequest {
    /// `new NodeInfoRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let header = NodesHeader::read(input)?;
        let metrics = input.string_array(WHAT)?;
        input.finish(WHAT)?;
        Ok(Self { header, metrics })
    }

    /// `NodeInfoRequest.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.header.write(out)?;
        write_strings(out, &self.metrics)
    }

    /// Whether `metric` is asked for.
    pub fn wants(&self, metric: &str) -> bool {
        self.metrics.iter().any(|m| m == metric)
    }
}

/// `cluster:monitor/nodes/stats[n]`'s request.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NodesStatsRequest {
    /// The parent tasks and nodes request fields.
    pub header: NodesHeader,
    /// The indices sections asked for; none set when indices are not.
    pub indices: CommonStatsFlags,
    /// The other metrics asked for, by stock's names.
    pub metrics: Vec<String>,
    /// `fileCacheDetailed`.
    pub file_cache_detailed: bool,
}

impl NodesStatsRequest {
    /// `new NodeStatsRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let header = NodesHeader::read(input)?;
        let indices = CommonStatsFlags::read(input)?;
        let metrics = input.string_array(WHAT)?;
        let file_cache_detailed = input.bool(WHAT)?;
        input.finish(WHAT)?;
        Ok(Self {
            header,
            indices,
            metrics,
            file_cache_detailed,
        })
    }

    /// `NodeStatsRequest.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.header.write(out)?;
        self.indices.write(out)?;
        write_strings(out, &self.metrics)?;
        Ok(out.bool(self.file_cache_detailed)?)
    }

    /// Whether `metric` is asked for.
    pub fn wants(&self, metric: &str) -> bool {
        self.metrics.iter().any(|m| m == metric)
    }
}

/// `cluster:monitor/nodes/usage[n]`'s request.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NodesUsageRequest {
    /// The parent tasks and nodes request fields.
    pub header: NodesHeader,
    /// Whether REST action counts are asked for.
    pub rest_actions: bool,
    /// Whether aggregation counts are asked for.
    pub aggregations: bool,
}

impl NodesUsageRequest {
    /// `new NodeUsageRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let header = NodesHeader::read(input)?;
        let rest_actions = input.bool(WHAT)?;
        let aggregations = input.bool(WHAT)?;
        input.finish(WHAT)?;
        Ok(Self {
            header,
            rest_actions,
            aggregations,
        })
    }

    /// `NodeUsageRequest.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.header.write(out)?;
        out.bool(self.rest_actions)?;
        Ok(out.bool(self.aggregations)?)
    }
}

/// `cluster:monitor/nodes/hot_threads[n]`'s request.
#[derive(Debug, Clone, PartialEq)]
pub struct HotThreadsRequest {
    /// The parent tasks and nodes request fields.
    pub header: NodesHeader,
    /// How many threads to report.
    pub threads: i32,
    /// Whether idle threads are left out.
    pub ignore_idle: bool,
    /// What to sample: `cpu`, `wait` or `block`.
    pub kind: String,
    /// The time between samples.
    pub interval: TimeValue,
    /// How many samples.
    pub snapshots: i32,
}

impl HotThreadsRequest {
    /// `new NodeRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let header = NodesHeader::read(input)?;
        let threads = input.int(WHAT)?;
        let ignore_idle = input.bool(WHAT)?;
        let kind = input.string(WHAT)?;
        let interval = TimeValue::read(input)?;
        let snapshots = input.int(WHAT)?;
        input.finish(WHAT)?;
        Ok(Self {
            header,
            threads,
            ignore_idle,
            kind,
            interval,
            snapshots,
        })
    }

    /// `NodeRequest.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.header.write(out)?;
        out.int(self.threads)?;
        out.bool(self.ignore_idle)?;
        out.string(&self.kind)?;
        self.interval.write(out)?;
        Ok(out.int(self.snapshots)?)
    }
}
