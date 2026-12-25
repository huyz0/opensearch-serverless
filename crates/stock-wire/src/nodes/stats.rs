//! A node's answer to `cluster:monitor/nodes/stats[n]`.
//!
//! Ported from `server/src/main/java/org/opensearch/action/admin/cluster/node/stats/NodeStats.java`
//! and, for its parts, `monitor/os/OsStats.java`, `monitor/process/ProcessStats.java`,
//! `monitor/fs/FsInfo.java`, `transport/TransportStats.java`,
//! `threadpool/ThreadPoolStats.java`, `script/ScriptStats.java` and
//! `libs/core/.../indices/breaker/AllCircuitBreakerStats.java`, at 3.10.0.
//! The sections this node has nothing to report for (JVM, HTTP,
//! discovery, ingest, adaptive selection, the pressure and backpressure
//! trackers, caches, remote store and the rest) are written absent.

use oss_transport::node::DiscoveryNode;
use oss_transport::stream::Output;

use super::indices::NodeIndicesStats;
use super::{double, short};
use crate::Error;
use crate::stats::optional;

/// `OsStats`, without cgroup figures.
#[derive(Debug, Clone, PartialEq)]
pub struct OsStats {
    /// When it was read, in epoch milliseconds.
    pub timestamp: i64,
    /// The host's CPU use, 0 to 100.
    pub cpu_percent: i16,
    /// The 1, 5 and 15 minute load averages, when the host has them.
    pub load_average: Option<[f64; 3]>,
    /// Memory: total and free bytes.
    pub mem: (i64, i64),
    /// Swap: total and free bytes.
    pub swap: (i64, i64),
}

impl OsStats {
    /// `OsStats.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.vlong(self.timestamp)?;
        short(out, self.cpu_percent)?;
        optional(out, self.load_average.as_ref(), |load, out| {
            out.count(load.len())?;
            load.iter().try_for_each(|value| double(out, *value))
        })?;
        out.long(self.mem.0)?;
        out.long(self.mem.1)?;
        out.long(self.swap.0)?;
        out.long(self.swap.1)?;
        // No cgroup figures.
        Ok(out.bool(false)?)
    }
}

/// `ProcessStats`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessStats {
    /// When it was read, in epoch milliseconds.
    pub timestamp: i64,
    /// Open file descriptors.
    pub open_file_descriptors: i64,
    /// The most it may open.
    pub max_file_descriptors: i64,
    /// CPU: the process's share, 0 to 100, and its total time in
    /// milliseconds.
    pub cpu: Option<(i16, i64)>,
    /// Virtual memory in bytes.
    pub total_virtual: Option<i64>,
}

impl ProcessStats {
    /// `ProcessStats.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.vlong(self.timestamp)?;
        out.long(self.open_file_descriptors)?;
        out.long(self.max_file_descriptors)?;
        optional(out, self.cpu.as_ref(), |(percent, total), out| {
            short(out, *percent)?;
            Ok(out.long(*total)?)
        })?;
        optional(out, self.total_virtual.as_ref(), |bytes, out| {
            Ok(out.long(*bytes)?)
        })
    }
}

/// One path of `FsInfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsPath {
    /// The directory.
    pub path: String,
    /// Its mount. Stock writes the JVM's file store, `point (device)`; a
    /// caller may give the mount point alone.
    pub mount: String,
    /// The file system type.
    pub kind: String,
    /// Total bytes.
    pub total: i64,
    /// Free bytes.
    pub free: i64,
    /// Bytes available to this process.
    pub available: i64,
}

/// `FsInfo`, without I/O stats.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsInfo {
    /// When it was read, in epoch milliseconds.
    pub timestamp: i64,
    /// The node's paths.
    pub paths: Vec<FsPath>,
}

impl FsInfo {
    /// `FsInfo.writeTo` with `FsInfo.Path.writeTo`; the file cache figures
    /// are stock's defaults for a node without one (-1 reserved, 0 used).
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.vlong(self.timestamp)?;
        // No I/O stats.
        out.bool(false)?;
        out.count(self.paths.len())?;
        for path in &self.paths {
            out.optional_string(Some(&path.path))?;
            out.optional_string(Some(&path.mount))?;
            out.optional_string(Some(&path.kind))?;
            out.long(path.total)?;
            out.long(path.free)?;
            out.long(path.available)?;
            out.long(-1)?;
            out.long(0)?;
        }
        Ok(())
    }
}

/// `TransportStats`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TransportStats {
    /// Inbound channels open.
    pub server_open: i64,
    /// Outbound connections opened.
    pub total_outbound_connections: i64,
    /// Messages received.
    pub rx_count: i64,
    /// Bytes received.
    pub rx_size: i64,
    /// Messages sent.
    pub tx_count: i64,
    /// Bytes sent.
    pub tx_size: i64,
}

impl TransportStats {
    /// `TransportStats.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.vlong(self.server_open)?;
        out.vlong(self.total_outbound_connections)?;
        out.vlong(self.rx_count)?;
        out.vlong(self.rx_size)?;
        out.vlong(self.tx_count)?;
        Ok(out.vlong(self.tx_size)?)
    }
}

/// `ScriptStats`, without per-context stats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScriptStats {
    /// Scripts compiled.
    pub compilations: i64,
    /// Scripts evicted from the cache.
    pub cache_evictions: i64,
    /// Times the compilation limit refused one.
    pub compilation_limit_triggered: i64,
}

impl ScriptStats {
    /// `ScriptStats.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.vlong(self.compilations)?;
        out.vlong(self.cache_evictions)?;
        out.vlong(self.compilation_limit_triggered)?;
        Ok(out.count(0)?)
    }
}

/// How many absent optional sections `NodeStats` writes after the script
/// stats at 3.10.0: discovery, ingest, adaptive selection, indexing
/// pressure, shard indexing pressure, search backpressure, cluster manager
/// throttling, weighted routing, file cache, file cache only, block cache
/// only, task cancellation, search pipeline, resource usage, segment
/// replication rejections, repositories, admission control, node cache,
/// remote store, native allocator, analytics native memory and the
/// concurrency limiter.
const ABSENT_TAIL: usize = 22;

/// `NodeStats`, for the metrics this node reports.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeStats {
    /// This node.
    pub node: DiscoveryNode,
    /// When it was read, in epoch milliseconds.
    pub timestamp: i64,
    /// When `indices` is asked for.
    pub indices: Option<NodeIndicesStats>,
    /// When `os` is asked for.
    pub os: Option<OsStats>,
    /// When `process` is asked for.
    pub process: Option<ProcessStats>,
    /// When `thread_pool` is asked for: an empty list, as this node runs
    /// none of stock's thread pools.
    pub thread_pools: bool,
    /// When `fs` is asked for.
    pub fs: Option<FsInfo>,
    /// When `transport` is asked for.
    pub transport: Option<TransportStats>,
    /// When `breaker` is asked for: no breakers, as this node runs none of
    /// stock's.
    pub breakers: bool,
    /// When `script` is asked for.
    pub script: Option<ScriptStats>,
}

impl NodeStats {
    /// `NodeStats.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.node.write(out, true)?;
        out.vlong(self.timestamp)?;
        optional(out, self.indices.as_ref(), NodeIndicesStats::write)?;
        optional(out, self.os.as_ref(), OsStats::write)?;
        optional(out, self.process.as_ref(), ProcessStats::write)?;
        // No JVM.
        out.bool(false)?;
        optional(out, self.thread_pools.then_some(&()), |(), out| {
            Ok(out.count(0)?)
        })?;
        optional(out, self.fs.as_ref(), FsInfo::write)?;
        optional(out, self.transport.as_ref(), TransportStats::write)?;
        // No HTTP.
        out.bool(false)?;
        optional(out, self.breakers.then_some(&()), |(), out| {
            Ok(out.count(0)?)
        })?;
        optional(out, self.script.as_ref(), ScriptStats::write)?;
        for _ in 0..ABSENT_TAIL {
            out.bool(false)?;
        }
        // `totalEstimatedNativeBytes`.
        Ok(out.long(0)?)
    }
}
