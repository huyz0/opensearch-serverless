//! Node settings read as stock OpenSearch reads them. Spec: docs/specs/node-settings-file/SPEC.md.
//!
//! Highest first: `-E` (and the lower-case dotted environment variables the stock
//! Docker image turns into `-E`), `opensearch.yml`, then the legacy `OSS_*` variable,
//! which still works and is warned about. The result is the `OSS_*`-named lookup
//! [`NodeConfig::from_lookup`](crate::boot::NodeConfig) reads, so no reader changes.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

mod aliases;
mod args;
pub mod list;
mod names;
mod process;
pub use process::transport_tls_key;
mod subst;
mod yaml;

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

/// The node's settings from every layer, ready to answer by `OSS_*` name.
#[derive(Debug)]
pub struct NodeSettings {
    /// The value of each `OSS_*` name a higher layer sets.
    values: BTreeMap<String, String>,
    /// The setting keys that gave each of those values.
    origin: BTreeMap<String, Vec<String>>,
    /// The process environment, for the legacy layer.
    env: Vec<(String, String)>,
    read: Mutex<BTreeSet<String>>,
    warnings: Vec<String>,
}

/// What a start gives [`NodeSettings::load`].
pub struct Inputs<'a> {
    /// The command line after the program name.
    pub args: &'a [String],
    /// The process environment.
    pub env: Vec<(String, String)>,
    /// The text of `opensearch.yml` and the name to report it by, when there is one.
    pub file: Option<(String, String)>,
    /// Whether a key is a cluster or index setting, which has one home, the register.
    pub is_persisted: &'a dyn Fn(&str) -> bool,
    /// Whether a key is a node-local boot value read under its own key (the state
    /// role's `serverless.state.*`), so a file or `-E` sets it and the register does not.
    pub is_node_local: &'a dyn Fn(&str) -> bool,
}

impl NodeSettings {
    /// Every layer, merged.
    ///
    /// # Errors
    ///
    /// What stock refuses (see the spec), and a key that is a cluster or index
    /// setting or that this node does not know under `serverless.`. A value is
    /// never in an error.
    pub fn load(inputs: &Inputs<'_>) -> Result<Self, String> {
        let merged = merge(inputs)?;
        let mut values = BTreeMap::new();
        let mut origin: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut warnings = Vec::new();
        for (key, value) in &merged {
            if let Some(name) = names::name_of(key) {
                values.insert(name.to_owned(), value.clone());
                origin.entry(name.to_owned()).or_default().push(key.clone());
            } else if let Some(name) = attribute_name(key) {
                // Stock's node attributes: read by the name the zone
                // lookup asks, and never an unread-setting warning, since a
                // node reads only the attribute the awareness names.
                values.insert(name, value.clone());
            } else if STOCK_ADDRESS_KEYS.contains(&key.as_str()) {
                // Folded into the listen addresses below.
            } else if (inputs.is_node_local)(key) {
                values.insert(key.clone(), value.clone());
                origin.entry(key.clone()).or_default().push(key.clone());
            } else if (inputs.is_persisted)(key) || key.starts_with("index.serverless.") {
                return Err(format!(
                    "[{key}] is a cluster or index setting: set it with PUT /_cluster/settings or the index settings API, not in the node's settings"
                ));
            } else if key.starts_with("serverless.") {
                return Err(format!(
                    "unknown setting [{key}] please check that any required plugins are installed, or check the breaking changes documentation for removed settings"
                ));
            } else {
                warnings.push(format!("[{key}] is ignored: this node does not use it"));
            }
        }
        listen_addresses(&merged, &mut values, &mut origin)?;
        for &(name, key) in names::table() {
            if inputs.env.iter().any(|(n, _)| n == name) {
                warnings.push(if values.contains_key(name) {
                    format!("{name} is ignored: [{key}] is set")
                } else {
                    format!("{name} is deprecated: set [{key}] in opensearch.yml or with -E")
                });
            }
        }
        warnings.extend(legacy_attributes(&inputs.env, &values));
        Ok(Self {
            values,
            origin,
            env: inputs.env.clone(),
            read: Mutex::new(BTreeSet::new()),
            warnings,
        })
    }

    /// The value for an `OSS_*` name: a higher layer's, else the variable's own.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<String> {
        if let Ok(mut read) = self.read.lock() {
            read.insert(name.to_owned());
        }
        self.values.get(name).cloned().or_else(|| {
            self.env
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, v)| v.clone())
        })
    }

    /// What the start should tell the operator.
    #[must_use]
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// The keys set in a layer above the variables that nothing read, once the node is configured.
    #[must_use]
    pub fn unread(&self) -> Vec<String> {
        let read = self
            .read
            .lock()
            .map_or_else(|poisoned| poisoned.into_inner().clone(), |r| r.clone());
        let mut out: Vec<String> = self
            .origin
            .iter()
            .filter(|(name, _)| !read.contains(*name))
            .flat_map(|(_, keys)| keys.iter().cloned())
            .collect();
        out.sort();
        out
    }
}

/// Stock's `node.attr.<attribute>`, as the name the node reads it under
/// (`OSS_NODE_ATTR_<ATTRIBUTE>`); `None` for any other key or an empty
/// attribute.
fn attribute_name(key: &str) -> Option<String> {
    let attribute = key.strip_prefix("node.attr.")?;
    (!attribute.is_empty()).then(|| crate::boot::config::roles::attribute_variable(attribute))
}

/// A warning for each legacy `OSS_NODE_ATTR_*` variable: ignored where a
/// `node.attr.` key sets the same attribute, else deprecated.
fn legacy_attributes(env: &[(String, String)], values: &BTreeMap<String, String>) -> Vec<String> {
    env.iter()
        .filter(|(name, _)| name.starts_with("OSS_NODE_ATTR_"))
        // ALLOC: one line a legacy attribute variable, at start.
        .map(|(name, _)| {
            if values.contains_key(name) {
                format!("{name} is ignored: a [node.attr.] key sets the same attribute")
            } else {
                format!(
                    "{name} is deprecated: set [node.attr.<attribute>] in opensearch.yml or with -E"
                )
            }
        })
        .collect()
}

/// Stock's own address settings, which become the two listen addresses.
const STOCK_ADDRESS_KEYS: [&str; 5] = [
    "network.host",
    "http.host",
    "http.port",
    "transport.host",
    "transport.port",
];

/// The `-E` and file settings as one map: the file, then the command line over it, placeholders
/// replaced, and each `force.` key set over the key under it.
fn merge(inputs: &Inputs<'_>) -> Result<BTreeMap<String, String>, String> {
    let cli = args::parse(inputs.args)?;
    let docker = args::from_environment(&inputs.env);
    if let Some((key, _)) = docker.iter().find(|(k, _)| cli.iter().any(|(c, _)| c == k)) {
        return Err(format!(
            "setting [{key}] is already set on the command line and in the environment"
        ));
    }
    let mut merged: BTreeMap<String, String> = BTreeMap::new();
    if let Some((file, text)) = &inputs.file {
        merged.extend(yaml::flatten(text, file)?);
    }
    merged.extend(docker);
    merged.extend(cli);
    let env = |name: &str| {
        inputs
            .env
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.clone())
    };
    for (key, value) in &mut merged {
        *value = subst::replace(value, &env).map_err(|e| format!("setting [{key}]: {e}"))?;
    }
    let forced: Vec<String> = merged
        .keys()
        .filter(|k| k.starts_with("force."))
        .cloned()
        .collect();
    for key in forced {
        if let Some(value) = merged.remove(&key) {
            merged.insert(key["force.".len()..].to_owned(), value);
        }
    }
    Ok(merged)
}

/// `OSS_HTTP_ADDR` and `OSS_TRANSPORT_ADDR` from stock's host and port settings.
fn listen_addresses(
    merged: &BTreeMap<String, String>,
    values: &mut BTreeMap<String, String>,
    origin: &mut BTreeMap<String, Vec<String>>,
) -> Result<(), String> {
    let get = |key: &str| merged.get(key).map(String::as_str);
    for (name, host, port, default) in [
        ("OSS_HTTP_ADDR", "http.host", "http.port", "127.0.0.1:9200"),
        (
            "OSS_TRANSPORT_ADDR",
            "transport.host",
            "transport.port",
            "127.0.0.1:9300",
        ),
    ] {
        let host_value = get(host).or_else(|| get("network.host"));
        let found = aliases::listen(host_value, get(port), default)
            .map_err(|e| format!("[{host}], [{port}] or [network.host]: {e}"))?;
        if let Some(addr) = found {
            if values.contains_key(name) {
                let own = names::key_of(name).unwrap_or(name);
                return Err(format!(
                    "[{own}] is set together with stock's [{host}] or [{port}]"
                ));
            }
            values.insert(name.to_owned(), addr);
            let keys = origin.entry(name.to_owned()).or_default();
            for key in [host, port, "network.host"] {
                if merged.contains_key(key) {
                    keys.push(key.to_owned());
                }
            }
        }
    }
    Ok(())
}
