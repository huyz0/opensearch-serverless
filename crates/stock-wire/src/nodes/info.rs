//! A node's answer to `cluster:monitor/nodes/info[n]`.
//!
//! Ported from `server/src/main/java/org/opensearch/action/admin/cluster/node/info/NodeInfo.java`
//! and, for its parts, `monitor/os/OsInfo.java`, `monitor/process/ProcessInfo.java`,
//! `transport/TransportInfo.java`, `threadpool/ThreadPoolInfo.java`,
//! `action/admin/cluster/node/info/PluginsAndModules.java`,
//! `common/settings/Settings.java` (`writeSettingsToStream`) and
//! `StreamOutput.writeBuild`, at 3.10.0. JVM, ingest, aggregation and
//! search pipeline info are written absent: a caller that asks for them
//! learns this node has none of them to report. HTTP info is written when
//! the node serves HTTP.

use oss_transport::node::{DiscoveryNode, TransportAddress};
use oss_transport::stream::Output;
use oss_transport::version::WireVersion;

use crate::Error;
use crate::stats::optional;

/// The build a node reports (`Build`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Build {
    /// The distribution's name.
    pub distribution: String,
    /// The build type's display name: `tar`, `zip`, `deb`, `rpm`, `docker`
    /// or `unknown`.
    pub kind: String,
    /// The source hash.
    pub hash: String,
    /// The build date.
    pub date: String,
    /// Whether it is a snapshot build.
    pub snapshot: bool,
    /// The full version, qualifier included.
    pub version: String,
}

impl Build {
    /// `readBuild`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut oss_transport::stream::Input<'_>) -> Result<Self, Error> {
        const WHAT: &str = "a build";
        Ok(Self {
            distribution: input.string(WHAT)?,
            kind: input.string(WHAT)?,
            hash: input.string(WHAT)?,
            date: input.string(WHAT)?,
            snapshot: input.bool(WHAT)?,
            version: input.string(WHAT)?,
        })
    }

    /// `writeBuild`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.string(&self.distribution)?;
        out.string(&self.kind)?;
        out.string(&self.hash)?;
        out.string(&self.date)?;
        out.bool(self.snapshot)?;
        Ok(out.string(&self.version)?)
    }
}

/// `OsInfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsInfo {
    /// How often the stats refresh, in milliseconds.
    pub refresh_interval: i64,
    /// Processors the host has.
    pub available_processors: i32,
    /// Processors this node uses.
    pub allocated_processors: i32,
    /// The OS's name.
    pub name: Option<String>,
    /// Its pretty name (`PRETTY_NAME` of `os-release`).
    pub pretty_name: Option<String>,
    /// The architecture.
    pub arch: Option<String>,
    /// The kernel version.
    pub version: Option<String>,
}

impl OsInfo {
    /// `OsInfo.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.long(self.refresh_interval)?;
        out.int(self.available_processors)?;
        out.int(self.allocated_processors)?;
        out.optional_string(self.name.as_deref())?;
        out.optional_string(self.pretty_name.as_deref())?;
        out.optional_string(self.arch.as_deref())?;
        Ok(out.optional_string(self.version.as_deref())?)
    }
}

/// `ProcessInfo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessInfo {
    /// How often the stats refresh, in milliseconds.
    pub refresh_interval: i64,
    /// The process id.
    pub id: i64,
    /// Whether memory is locked.
    pub mlockall: bool,
}

impl ProcessInfo {
    /// `ProcessInfo.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.long(self.refresh_interval)?;
        out.long(self.id)?;
        Ok(out.bool(self.mlockall)?)
    }
}

/// `TransportInfo`: the bound and publish addresses, no extra profiles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportInfo {
    /// The addresses bound.
    pub bound: Vec<TransportAddress>,
    /// The address published to the cluster.
    pub publish: TransportAddress,
}

impl TransportInfo {
    /// `TransportInfo.writeTo` with `BoundTransportAddress.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit, or more addresses than an int counts.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        let count = i32::try_from(self.bound.len())
            .map_err(|_| Error::malformed("bound addresses", "more than an int counts"))?;
        out.int(count)?;
        for address in &self.bound {
            address.write(out)?;
        }
        self.publish.write(out)?;
        // No transport profiles beyond the default.
        Ok(out.count(0)?)
    }
}

/// `NodeInfo`, for the metrics this node reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeInfo {
    /// This node.
    pub node: DiscoveryNode,
    /// The version it runs.
    pub version: WireVersion,
    /// Its build.
    pub build: Build,
    /// The indexing buffer's size in bytes, when `indices` is asked for.
    pub total_indexing_buffer: Option<i64>,
    /// The node's settings, sorted by key as stock's settings are, when
    /// `settings` is asked for.
    pub settings: Option<Vec<(String, String)>>,
    /// When `os` is asked for.
    pub os: Option<OsInfo>,
    /// When `process` is asked for.
    pub process: Option<ProcessInfo>,
    /// When `thread_pool` is asked for: an empty list, as this node runs
    /// none of stock's thread pools.
    pub thread_pools: bool,
    /// When `transport` is asked for.
    pub transport: Option<TransportInfo>,
    /// When `http` is asked for and the node serves HTTP.
    pub http: Option<super::HttpInfo>,
    /// When `plugins` is asked for: empty lists, as this node loads no
    /// stock plugin or module.
    pub plugins: bool,
}

impl NodeInfo {
    /// `NodeInfo.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.node.write(out, true)?;
        self.version.write(out)?;
        self.build.write(out)?;
        match self.total_indexing_buffer {
            None => out.bool(false)?,
            Some(bytes) => {
                out.bool(true)?;
                out.long(bytes)?;
            }
        }
        optional(out, self.settings.as_ref(), |settings, out| {
            out.count(settings.len())?;
            for (key, value) in settings {
                out.string(key)?;
                // A generic value of type 0, a string.
                out.byte(0)?;
                out.string(value)?;
            }
            Ok(())
        })?;
        optional(out, self.os.as_ref(), OsInfo::write)?;
        optional(out, self.process.as_ref(), ProcessInfo::write)?;
        // No JVM.
        out.bool(false)?;
        // Thread pools: an empty list.
        optional(out, self.thread_pools.then_some(&()), |(), out| {
            Ok(out.count(0)?)
        })?;
        optional(out, self.transport.as_ref(), TransportInfo::write)?;
        optional(out, self.http.as_ref(), super::HttpInfo::write)?;
        // Plugins and modules: two empty lists.
        optional(out, self.plugins.then_some(&()), |(), out| {
            out.count(0)?;
            Ok(out.count(0)?)
        })?;
        // No ingest, aggregation or search pipeline info.
        out.bool(false)?;
        out.bool(false)?;
        Ok(out.bool(false)?)
    }
}
