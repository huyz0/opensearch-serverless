//! A Java node's answer to `cluster:monitor/nodes/info[n]` asked for its
//! `http` and `plugins` metrics only: where it serves HTTP, the most body it
//! takes, and the plugins it runs.
//!
//! Ported from `NodeInfo(StreamInput)`, `http/HttpInfo.java`,
//! `core/common/transport/BoundTransportAddress.java`,
//! `action/admin/cluster/node/info/PluginsAndModules.java` and
//! `plugins/PluginInfo.java` at 3.10.0. A section the request did not ask
//! for is written absent by Java; one present is refused by name, so an
//! answer this reader does not fully understand is never half-read.

use oss_transport::node::{DiscoveryNode, TransportAddress};
use oss_transport::stream::{Input, Output};
use oss_transport::version::WireVersion;

use super::info::Build;
use crate::Error;
use crate::common::write_strings;
use crate::generic::GenericValue;
use crate::stats::optional;

const WHAT: &str = "a node's http and plugins info";

/// The most plugins, or modules, one answer may list.
pub const MAX_PLUGINS: usize = 1_024;

/// The sections `NodeInfo` writes between the indexing buffer and HTTP, in
/// order, each refused by name when present.
const BEFORE_HTTP: [&str; 6] = [
    "settings",
    "os",
    "process",
    "jvm",
    "thread_pool",
    "transport",
];
/// The sections after plugins.
const AFTER_PLUGINS: [&str; 3] = ["ingest", "aggregations", "search_pipelines"];

/// `HttpInfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpInfo {
    /// The addresses bound.
    pub bound: Vec<TransportAddress>,
    /// The address published to clients.
    pub publish: TransportAddress,
    /// `http.max_content_length`, in bytes.
    pub max_content_length: i64,
}

impl HttpInfo {
    /// `new HttpInfo(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let count = usize::try_from(input.int(WHAT)?)
            .map_err(|_| Error::malformed(WHAT, "a negative address count"))?;
        if count > input.remaining() {
            return Err(Error::malformed(WHAT, "more addresses than bytes"));
        }
        // ALLOC: one entry an address bound, at most one per remaining byte
        // and reserved no further than the preallocation cap.
        let mut bound = crate::common::preallocated(count);
        for _ in 0..count {
            bound.push(TransportAddress::read(input)?);
        }
        let publish = TransportAddress::read(input)?;
        let max_content_length = input.long(WHAT)?;
        Ok(Self {
            bound,
            publish,
            max_content_length,
        })
    }

    /// `HttpInfo.writeTo`.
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
        Ok(out.long(self.max_content_length)?)
    }
}

/// `PluginInfo`.
#[derive(Debug, Clone, PartialEq)]
pub struct PluginInfo {
    /// The plugin's name: `opensearch-security`, ...
    pub name: String,
    /// Its description.
    pub description: String,
    /// Its own version.
    pub version: String,
    /// The OpenSearch versions it runs on, a generic list of ranges.
    pub opensearch_versions: GenericValue,
    /// The Java version it needs.
    pub java_version: String,
    /// Its main class.
    pub classname: String,
    /// The folder it is installed in.
    pub folder: String,
    /// The plugins it extends.
    pub extended: Vec<String>,
    /// Whether it runs a native controller.
    pub native_controller: bool,
    /// The plugins it extends when present.
    pub optional_extended: Vec<String>,
}

impl PluginInfo {
    /// `new PluginInfo(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; a version range that is not a list.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let name = input.string(WHAT)?;
        let description = input.string(WHAT)?;
        let version = input.string(WHAT)?;
        let opensearch_versions = GenericValue::read(input)?;
        if !matches!(opensearch_versions, GenericValue::List(_)) {
            return Err(Error::malformed(
                WHAT,
                "plugin version ranges are not a list",
            ));
        }
        Ok(Self {
            name,
            description,
            version,
            opensearch_versions,
            java_version: input.string(WHAT)?,
            classname: input.string(WHAT)?,
            folder: input.string(WHAT)?,
            extended: input.string_array(WHAT)?,
            native_controller: input.bool(WHAT)?,
            optional_extended: input.string_array(WHAT)?,
        })
    }

    /// `PluginInfo.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.string(&self.name)?;
        out.string(&self.description)?;
        out.string(&self.version)?;
        self.opensearch_versions.write(out)?;
        out.string(&self.java_version)?;
        out.string(&self.classname)?;
        out.string(&self.folder)?;
        write_strings(out, &self.extended)?;
        out.bool(self.native_controller)?;
        write_strings(out, &self.optional_extended)
    }
}

/// `PluginsAndModules`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PluginsAndModules {
    /// The plugins installed.
    pub plugins: Vec<PluginInfo>,
    /// The modules the distribution ships.
    pub modules: Vec<PluginInfo>,
}

impl PluginsAndModules {
    /// `new PluginsAndModules(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; more than [`MAX_PLUGINS`] in either list.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        Ok(Self {
            plugins: plugin_list(input)?,
            modules: plugin_list(input)?,
        })
    }

    /// `PluginsAndModules.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        for list in [&self.plugins, &self.modules] {
            out.count(list.len())?;
            for plugin in list {
                plugin.write(out)?;
            }
        }
        Ok(())
    }

    /// Whether a plugin named `name` is installed.
    pub fn has_plugin(&self, name: &str) -> bool {
        self.plugins.iter().any(|p| p.name == name)
    }
}

fn plugin_list(input: &mut Input<'_>) -> Result<Vec<PluginInfo>, Error> {
    // A plugin is at least ten bytes: seven empty strings, a one-byte
    // generic list header and count, a boolean and an empty list.
    let count = input.count(10, WHAT)?;
    if count > MAX_PLUGINS {
        return Err(Error::malformed(
            WHAT,
            "more plugins than an answer may list",
        ));
    }
    // ALLOC: one entry a plugin, at most MAX_PLUGINS, reserved no further
    // than the preallocation cap.
    let mut list = crate::common::preallocated(count);
    for _ in 0..count {
        list.push(PluginInfo::read(input)?);
    }
    Ok(list)
}

/// A Java node's `NodeInfo` for the `http` and `plugins` metrics.
#[derive(Debug, Clone, PartialEq)]
pub struct PeerInfo {
    /// The node.
    pub node: DiscoveryNode,
    /// The version it runs.
    pub version: WireVersion,
    /// Its build.
    pub build: Build,
    /// Where it serves HTTP, absent on a node without an HTTP transport.
    pub http: Option<HttpInfo>,
    /// Its plugins, absent when not asked for.
    pub plugins: Option<PluginsAndModules>,
}

impl PeerInfo {
    /// `new NodeInfo(StreamInput)`, for an answer that holds no section but
    /// `http` and `plugins`.
    ///
    /// # Errors
    ///
    /// As the stream reads; [`Error::Unsupported`] naming a section that is
    /// present but was not asked for; bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let node = DiscoveryNode::read(input)?;
        let version = WireVersion::read(input)?;
        let build = Build::read(input)?;
        if input.bool(WHAT)? {
            return Err(Error::unsupported("a node info section", "indices"));
        }
        for section in BEFORE_HTTP {
            if input.bool(WHAT)? {
                return Err(Error::unsupported("a node info section", section));
            }
        }
        let http = if input.bool(WHAT)? {
            Some(HttpInfo::read(input)?)
        } else {
            None
        };
        let plugins = if input.bool(WHAT)? {
            Some(PluginsAndModules::read(input)?)
        } else {
            None
        };
        for section in AFTER_PLUGINS {
            if input.bool(WHAT)? {
                return Err(Error::unsupported("a node info section", section));
            }
        }
        input.finish(WHAT)?;
        Ok(Self {
            node,
            version,
            build,
            http,
            plugins,
        })
    }

    /// `NodeInfo.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.node.write(out, true)?;
        self.version.write(out)?;
        self.build.write(out)?;
        for _ in 0..=BEFORE_HTTP.len() {
            out.bool(false)?;
        }
        optional(out, self.http.as_ref(), HttpInfo::write)?;
        optional(out, self.plugins.as_ref(), PluginsAndModules::write)?;
        for _ in AFTER_PLUGINS {
            out.bool(false)?;
        }
        Ok(())
    }
}
