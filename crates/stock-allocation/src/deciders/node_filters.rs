//! `DiscoveryNodeFilters` and the glob it matches with.
//!
//! Ported from `cluster/node/DiscoveryNodeFilters.java` and
//! `common/Glob.java` at 3.10.0: filters built from `<prefix><key>`
//! settings (values split on commas, `_tier` keys dropped), matched as
//! all (`require`) or any (`include`, `exclude`), printed as Java prints
//! them in decider explanations.

use std::fmt;

use oss_stock_cluster_state::wire::settings::{SettingValue, Settings};
use oss_transport::node::DiscoveryNode;

use crate::java_hash::JavaHashSet;

/// `DiscoveryNodeFilters.OpType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    /// Every filter must match (`require`).
    And,
    /// One filter must match (`include`, `exclude`).
    Or,
}

/// Node filters, in Java's map order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeFilters {
    op: Op,
    filters: Vec<(String, Vec<String>)>,
}

impl NodeFilters {
    /// `trimTier(buildOrUpdateFromKeyValue(null, op, getAsMap))` over the
    /// settings under `prefix`; `None` when no filter is left.
    pub fn from_settings(settings: &Settings, prefix: &str, op: Op) -> Option<Self> {
        let mut entries: Vec<(String, Vec<String>)> = Vec::new();
        for (key, value) in settings.0.iter() {
            let Some(attribute) = key.strip_prefix(prefix) else {
                continue;
            };
            let raw = match value {
                SettingValue::String(s) => s.clone(),
                SettingValue::List(items) => items.join(","),
                SettingValue::Null => continue,
            };
            // Strings.tokenizeToStringArray(value, ","): trimmed, no empties.
            let values: Vec<String> = raw
                .split(',')
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
                .collect();
            if !values.is_empty() && !attribute.starts_with("_tier") {
                // ALLOC: one entry per filter setting.
                entries.push((attribute.to_owned(), values));
            }
        }
        if entries.is_empty() {
            return None;
        }
        // Built into one HashMap, then copied into another by trimTier.
        let mut built = JavaHashSet::new();
        for (key, _) in &entries {
            built.insert(key);
        }
        let mut trimmed = JavaHashSet::new();
        for key in built.ordered() {
            trimmed.insert(key);
        }
        let filters = trimmed
            .ordered()
            .into_iter()
            .filter_map(|key| entries.iter().find(|(k, _)| k == key).cloned())
            .collect();
        Some(Self { op, filters })
    }

    /// `match(node)`.
    pub fn matches(&self, node: &DiscoveryNode) -> bool {
        let publish = node.address.ip.to_string();
        for (attribute, values) in &self.filters {
            let hit = match attribute.as_str() {
                "_ip" => Some(any_ip(values, &node.host_address, Some(&publish))),
                "_host_ip" => Some(any_ip(values, &node.host_address, None)),
                "_publish_ip" => Some(any_ip(values, &publish, None)),
                _ => None,
            };
            if let Some(hit) = hit {
                match (self.op, hit) {
                    (Op::And, false) => return false,
                    (Op::Or, true) => return true,
                    _ => continue,
                }
            }
            let each: Box<dyn Fn(&str) -> bool> = match attribute.as_str() {
                "_host" => {
                    Box::new(|v: &str| glob(v, &node.host_name) || glob(v, &node.host_address))
                }
                "_id" => Box::new(|v: &str| node.id == v),
                "_name" | "name" => Box::new(|v: &str| glob(v, &node.name)),
                other => {
                    let Some((_, actual)) = node.attributes.iter().find(|(k, _)| k == other) else {
                        if self.op == Op::And {
                            return false;
                        }
                        continue;
                    };
                    let actual = actual.clone();
                    Box::new(move |v: &str| glob(v, &actual))
                }
            };
            for value in values {
                match (self.op, each(value)) {
                    (Op::Or, true) => return true,
                    (Op::And, false) => return false,
                    _ => {}
                }
            }
        }
        self.op == Op::And
    }
}

/// `matchByIP`: any value matches the host or the publish address.
fn any_ip(values: &[String], host: &str, publish: Option<&str>) -> bool {
    values
        .iter()
        .any(|v| glob(v, host) || publish.is_some_and(|p| glob(v, p)))
}

impl fmt::Display for NodeFilters {
    /// `toString()`: `key:"v1 OR v2",key2:"v"`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let op = match self.op {
            Op::And => "AND",
            Op::Or => "OR",
        };
        for (at, (attribute, values)) in self.filters.iter().enumerate() {
            if at > 0 {
                f.write_str(",")?;
            }
            write!(f, "{attribute}:\"{}\"", values.join(&format!(" {op} ")))?;
        }
        Ok(())
    }
}

/// `Glob.globMatch`: `*` matches any run of characters, greedily backed
/// off, over UTF-16 units as Java compares them.
pub fn glob(pattern: &str, text: &str) -> bool {
    let p: Vec<u16> = pattern.encode_utf16().collect();
    let s: Vec<u16> = text.encode_utf16().collect();
    let star = u16::from(b'*');
    let (mut si, mut pi, mut mark) = (0usize, 0usize, 0usize);
    let mut wildcard: Option<usize> = None;
    while si < s.len() {
        if p.get(pi).is_some_and(|c| Some(c) == s.get(si)) {
            si = si.saturating_add(1);
            pi = pi.saturating_add(1);
        } else if p.get(pi) == Some(&star) {
            wildcard = Some(pi);
            mark = si;
            pi = pi.saturating_add(1);
        } else if let Some(w) = wildcard {
            pi = w.saturating_add(1);
            mark = mark.saturating_add(1);
            si = mark;
        } else {
            return false;
        }
    }
    while p.get(pi) == Some(&star) {
        pi = pi.saturating_add(1);
    }
    pi == p.len()
}

#[cfg(test)]
#[path = "node_filters_tests.rs"]
mod tests;
