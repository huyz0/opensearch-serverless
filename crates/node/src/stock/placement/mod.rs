//! Where a stock manager may place shards on this member (spec
//! `docs/specs/stock-placement`, ADR 0218 decision D6).
//!
//! A member that serves `hybrid` or `ebs` indices announces the `data` role
//! and `oss_storage_<mode>: true`, so an index marked
//! `index.routing.allocation.require.oss_storage_<mode>: true` is placed on
//! it. Stock shards are kept off it by the cluster's own awareness decider:
//! the awareness list names `shard_indexing_pressure_enabled`, which every
//! Java node carries and this node never announces, so the manager answers
//! NO here for every index except one set to auto-expand to all nodes.
//! Serverless indices are such indices; a stock one must exclude the
//! storage attributes. Join validation refuses a cluster where either is
//! missing, naming the command that sets both.
//!
//! A member holding stock shards (`serverless.node.stock_shards`) announces
//! the sentinel itself, so the manager places stock copies here as on a
//! Java node, and moves them on and off it by peer recovery and relocation
//! as the balancer asks.

use oss_stock_cluster_state::{ClusterState, SettingValue, Settings};
use oss_transport::node::{DiscoveryNode, NodeRole};

/// The attribute every Java 3.10.0 node carries (`Node.java` forces it
/// after the operator's settings), and a Rust node announces only when it
/// holds stock shards.
pub(crate) const SENTINEL: &str = "shard_indexing_pressure_enabled";

/// The cluster setting listing the awareness attributes.
pub(crate) const AWARENESS: &str = "cluster.routing.allocation.awareness.attributes";

/// The index setting that makes awareness ignore an index.
const AUTO_EXPAND: &str = "index.auto_expand_replicas";

/// The prefix of the storage attributes.
pub(crate) const STORAGE_PREFIX: &str = "oss_storage_";

/// The command that sets the awareness list and the excludes.
pub(crate) const INSTALL: &str = "scripts/stock-placement/install.py --url <a node's HTTP address>";

/// The storage modes a member may serve.
const MODES: [&str; 2] = ["hybrid", "ebs"];

/// What this member serves and announces.
#[derive(Debug, Clone, Default)]
pub(crate) struct Placement {
    /// The storage modes served, in the order given.
    modes: Vec<&'static str>,
    /// The node's own attributes, `node.attr.*` as stock names them.
    attributes: Vec<(String, String)>,
    /// The exclude key of each mode served.
    excludes: Vec<String>,
    /// Whether this member holds stock shards (`serverless.node.stock_shards`):
    /// it then announces the sentinel, so the awareness decider places stock
    /// copies here as on a Java node.
    stock_shards: bool,
}

impl Placement {
    /// Reads `serverless.node.stock_storage` and `serverless.node.attributes`.
    ///
    /// # Errors
    ///
    /// As [`Placement::parse`].
    pub(crate) fn read(
        settings: &crate::boot::persisted::node_settings::NodeSettings,
    ) -> Result<Self, String> {
        let mut placement = Self::parse(
            &settings.get("OSS_NODE_STOCK_STORAGE").unwrap_or_default(),
            &settings.get("OSS_NODE_ATTRIBUTES").unwrap_or_default(),
        )?;
        let copy_dir = settings
            .get("OSS_LOCAL_COPY_DIR")
            .filter(|d| !d.trim().is_empty());
        let set = parse_stock_shards(settings.get("OSS_NODE_STOCK_SHARDS").as_deref())?;
        let (on, why) = resolve_stock_shards(set, placement.serves(), copy_dir.is_some());
        if !on && let Some(dir) = copy_dir.as_deref() {
            // Off with copies left would strand them, a shard's only copy
            // among them when it has no replica.
            let root = stock_root(dir);
            let left = holds_copies(&root).map_err(|e| {
                format!(
                    "the stock copies' directory [{}] does not read: {e}",
                    root.display()
                )
            })?;
            if left {
                let fix = if placement.serves() {
                    "move the copies off this node and delete that directory first"
                } else {
                    "set it true, or move the copies off this node and delete that directory first"
                };
                return Err(format!(
                    "[{}] holds stock copies, but [serverless.node.stock_shards] is off ({why}): {fix}",
                    root.display()
                ));
            }
        }
        if on && placement.serves_mode("ebs") {
            // An ebs index counts its zones on nodes without the sentinel.
            return Err(
                "[serverless.node.stock_shards] and the ebs mode of [serverless.node.stock_storage] are not served together yet: an ebs index counts its copies' zones on nodes without the stock sentinel".to_owned(),
            );
        }
        oss_obs::info!("stock shards on this member", on = on, why = why);
        placement.stock_shards = on;
        Ok(placement)
    }

    /// This placement, holding stock shards or not.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn with_stock_shards(mut self, on: bool) -> Self {
        self.stock_shards = on;
        self
    }

    /// Whether this member holds stock shards.
    pub(crate) fn holds_stock(&self) -> bool {
        self.stock_shards
    }

    /// The modes, a comma list of `hybrid` and `ebs`, and the attributes,
    /// a comma list of `key:value` pairs.
    ///
    /// # Errors
    ///
    /// An unknown mode; a pair without `:`, with an empty key or value, or
    /// named twice; an attribute this node must never announce (the
    /// sentinel) or that the storage modes announce (`oss_storage_*`).
    pub(crate) fn parse(modes: &str, attributes: &str) -> Result<Self, String> {
        let mut placement = Self::default();
        for mode in modes.split(',').map(str::trim).filter(|m| !m.is_empty()) {
            let Some(known) = MODES.iter().find(|m| **m == mode) else {
                return Err(format!(
                    "[serverless.node.stock_storage] names [{mode}]: the modes are hybrid and ebs"
                ));
            };
            if !placement.modes.contains(known) {
                // ALLOC: at most two modes, once at start.
                placement.modes.push(known);
                // ALLOC: as above.
                placement.excludes.push(format!(
                    "index.routing.allocation.exclude.{STORAGE_PREFIX}{known}"
                ));
            }
        }
        for pair in attributes
            .split(',')
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            let (key, value) = pair.split_once(':').ok_or_else(|| {
                format!(
                    "[serverless.node.attributes] [{pair}] is not key:value, as zone:us-east-1a"
                )
            })?;
            let (key, value) = (key.trim(), value.trim());
            if key.is_empty() || value.is_empty() {
                return Err(format!(
                    "[serverless.node.attributes] [{pair}]: key \"{key}\" and value \"{value}\" must both be named"
                ));
            }
            if key == SENTINEL {
                return Err(format!(
                    "[serverless.node.attributes] names [{SENTINEL}]: it is announced only by [serverless.node.stock_shards], as the cluster's awareness keeps stock shards off this node by its absence"
                ));
            }
            if key.starts_with(STORAGE_PREFIX) {
                return Err(format!(
                    "[serverless.node.attributes] names [{key}]: the {STORAGE_PREFIX}* attributes come from [serverless.node.stock_storage]"
                ));
            }
            if placement.attributes.iter().any(|(k, _)| k == key) {
                return Err(format!("[serverless.node.attributes] names [{key}] twice"));
            }
            // ALLOC: one key and value an attribute, a handful a node, once at start.
            placement
                .attributes
                .push((key.to_owned(), value.to_owned()));
        }
        Ok(placement)
    }

    /// Whether this member serves any storage mode, and so holds data.
    pub(crate) fn serves(&self) -> bool {
        !self.modes.is_empty()
    }

    /// Whether this member holds any data: a storage mode or stock shards.
    pub(crate) fn holds_data(&self) -> bool {
        self.serves() || self.stock_shards
    }

    /// The value of the attribute named `key` this member announces.
    pub(crate) fn attribute(&self, key: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// Whether this member serves the storage mode named `mode`.
    pub(crate) fn serves_mode(&self, mode: &str) -> bool {
        self.modes.contains(&mode)
    }

    /// Describes this member as it joins: with no mode, no role and no
    /// attribute; else the `data` role, its attributes and the storage
    /// attributes.
    pub(crate) fn announce(&self, node: &mut DiscoveryNode) {
        if !self.holds_data() {
            return;
        }
        node.roles = vec![NodeRole::data()];
        // ALLOC: the attributes, a handful, once a description.
        node.attributes.extend(self.attributes.iter().cloned());
        for mode in &self.modes {
            // ALLOC: as above.
            node.attributes
                .push((format!("{STORAGE_PREFIX}{mode}"), "true".to_owned()));
        }
        if self.stock_shards {
            // ALLOC: as above.
            node.attributes
                .push((SENTINEL.to_owned(), "true".to_owned()));
        }
        if self.serves() {
            // ALLOC: as above. Only a member with a bucket writes the mirror.
            node.attributes.push((
                super::security_mirror::MIRROR_ATTRIBUTE.to_owned(),
                "true".to_owned(),
            ));
        }
    }

    /// Refuses to join a cluster that could place a stock shard here. The
    /// same check runs on each committed state, logged when it changes
    /// (`super::applier`).
    ///
    /// # Errors
    ///
    /// The awareness list (transient over persistent) does not name the
    /// sentinel; an awareness attribute this node announces has a value no
    /// other data node has, which adds an awareness value and can leave
    /// stock copies unassigned; or an index set to auto-expand to all
    /// nodes and not marked for a storage mode does not exclude every mode
    /// served. Each names what fixes it.
    pub(crate) fn check_join(&self, state: &ClusterState) -> Result<(), String> {
        if !self.holds_data() {
            return Ok(());
        }
        let metadata = &state.metadata;
        let cluster = |key: &str| match value(&metadata.transient_settings, key) {
            Some(list) => list,
            None => value(&metadata.persistent_settings, key).unwrap_or_default(),
        };
        let listed = cluster(AWARENESS);
        // A member holding stock shards announces the sentinel: the stock
        // copies the manager places reach it as a Java node.
        if !self.stock_shards && !listed.iter().any(|a| a == SENTINEL) {
            return Err(format!(
                "[{AWARENESS}] does not name [{SENTINEL}], so the manager could place stock shards on this data node, which cannot hold them; run `{INSTALL}` once"
            ));
        }
        for (key, mine) in &self.attributes {
            if !listed.contains(key) {
                continue;
            }
            let others = state.nodes.nodes.iter().map(|(_, n)| n).filter(|n| {
                n.roles.iter().any(|r| r.can_contain_data)
                    && !n
                        .attributes
                        .iter()
                        .any(|(k, _)| k.starts_with(STORAGE_PREFIX))
            });
            let mut values =
                others.filter_map(|n| n.attributes.iter().find(|(k, _)| k == key).map(|(_, v)| v));
            if !values.any(|v| v == mine) {
                return Err(format!(
                    "this node's awareness attribute [{key}: {mine}] is a value no other data node has, which would add an awareness value and could leave stock copies unassigned; set [serverless.node.attributes] to a value the cluster's data nodes use"
                ));
            }
        }
        for (name, index) in metadata.indices.iter() {
            if !self.serves() || !to_all(&index.settings) || is_marked(&index.settings) {
                continue;
            }
            if let Some(key) = self.missing_exclude(&index.settings) {
                return Err(format!(
                    "index [{name}] auto-expands to all nodes, which awareness does not stop, and has no [{key}: true]; run `{INSTALL}` once"
                ));
            }
        }
        Ok(())
    }

    /// The exclude of a mode served that `settings` lack, if any.
    pub(crate) fn missing_exclude(&self, settings: &Settings) -> Option<&str> {
        self.excludes
            .iter()
            .find(|key| !value(settings, key).is_some_and(|v| v.iter().any(|t| t == "true")))
            .map(String::as_str)
    }

    /// The exclude settings of the modes served, each `true`.
    pub(crate) fn exclude_settings(&self) -> Vec<(String, String)> {
        // ALLOC: one pair a mode served, an update asked.
        self.excludes
            .iter()
            .map(|key| (key.clone(), "true".to_owned()))
            .collect()
    }

    /// The indices of `state` that auto-expand to all nodes, are not
    /// marked for a storage mode and lack an exclude of a mode served, by
    /// name and UUID: stock indices whose copies awareness does not keep
    /// off this node.
    pub(crate) fn unguarded(&self, state: &ClusterState) -> Vec<(String, String)> {
        if !self.serves() || self.stock_shards {
            return Vec::new();
        }
        // ALLOC: the unguarded indices, rare, once a committed state.
        state
            .metadata
            .indices
            .iter()
            .filter(|(_, index)| {
                to_all(&index.settings)
                    && !is_marked(&index.settings)
                    && self.missing_exclude(&index.settings).is_some()
            })
            .filter_map(|(name, index)| {
                let uuid = index.settings.get(UUID)?;
                Some((name.clone(), uuid.to_owned()))
            })
            .collect()
    }
}

/// The index setting holding an index's UUID.
pub(crate) const UUID: &str = "index.uuid";

/// Whether an index is set to auto-expand to all nodes, which awareness
/// ignores.
pub(crate) fn to_all(settings: &Settings) -> bool {
    settings
        .get(AUTO_EXPAND)
        .is_some_and(|v| v.trim().ends_with("-all"))
}

/// The require markers of the storage modes.
const MARKERS: [&str; 2] = [
    "index.routing.allocation.require.oss_storage_hybrid",
    "index.routing.allocation.require.oss_storage_ebs",
];

/// Whether an index is marked for a storage mode.
pub(crate) fn is_marked(settings: &Settings) -> bool {
    MARKERS
        .iter()
        .any(|key| settings.get(key).is_some_and(|v| v.trim() == "true"))
}

/// The comma-separated or list value of `key`, trimmed, when it is set.
pub(crate) fn value(settings: &Settings, key: &str) -> Option<Vec<String>> {
    let (_, found) = settings.0.iter().find(|(k, _)| k == key)?;
    // ALLOC: the list's items, a handful, once a committed state.
    let items: Vec<String> = match found {
        SettingValue::Null => return None,
        SettingValue::String(s) => s.split(',').map(|t| t.trim().to_owned()).collect(),
        SettingValue::List(l) => l.iter().map(|t| t.trim().to_owned()).collect(),
    };
    Some(items.into_iter().filter(|t| !t.is_empty()).collect())
}

pub(crate) mod guard;

#[cfg(test)]
mod tests;

/// `serverless.node.stock_shards`: `true` or `false`, absent or empty is
/// unset ([`resolve_stock_shards`] decides).
///
/// # Errors
///
/// Any other value.
pub(crate) fn parse_stock_shards(value: Option<&str>) -> Result<Option<bool>, String> {
    match value.map(str::trim) {
        None | Some("") => Ok(None),
        Some("false") => Ok(Some(false)),
        Some("true") => Ok(Some(true)),
        Some(other) => Err(format!(
            "[serverless.node.stock_shards] is [{other}]: it is true or false"
        )),
    }
}

/// Whether a member holds stock shards, and why: as set, else on where it
/// can be, a member serving no storage mode that names a copy directory.
pub(crate) fn resolve_stock_shards(
    set: Option<bool>,
    serves_a_mode: bool,
    copy_dir: bool,
) -> (bool, &'static str) {
    match set {
        Some(true) => (true, "set true"),
        Some(false) => (false, "set false"),
        None if serves_a_mode => (false, "unset, and the member serves a storage mode"),
        None if copy_dir => (true, "unset, and the member names a copy directory"),
        None => (false, "unset, and the member names no copy directory"),
    }
}

/// Where a member keeps its stock copies under its copy directory `dir`.
pub(crate) fn stock_root(dir: &str) -> std::path::PathBuf {
    std::path::Path::new(dir.trim()).join("stock")
}

/// Whether the stock copies' directory `root` holds a copy: a non-empty
/// `<index uuid>/<shard>` directory. A missing `root` holds none; the
/// empty index directories a copy moved off leaves do not count.
///
/// # Errors
///
/// `root` or an index directory under it not reading.
fn holds_copies(root: &std::path::Path) -> std::io::Result<bool> {
    let indices = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    for index in indices {
        let index = index?.path();
        if !index.is_dir() {
            continue;
        }
        for shard in std::fs::read_dir(&index)? {
            let shard = shard?.path();
            if shard.is_dir() && std::fs::read_dir(&shard)?.next().is_some() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
