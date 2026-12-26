//! Whether an `ebs` copy may open on a stock member. An ebs index keeps its
//! writes on a quorum log whose epochs span three zones; with two it runs
//! permanently degraded, so a stock member asks for Rust nodes serving
//! `ebs` in three zones, read from the applied state's nodes, when an ebs
//! index is created. A member that runs no quorum log refuses every ebs
//! copy.

use std::collections::BTreeSet;

use oss_cluster::zones::{DEFAULT_ATTRIBUTE, normalise};
use oss_stock_cluster_state::ClusterState;

use super::super::placement::{AWARENESS, SENTINEL, STORAGE_PREFIX, value};

/// The zones an ebs index's quorum log spans when not degraded.
pub(crate) const EBS_ZONES: usize = 3;

/// The node attribute naming a zone, as the serverless mode reads it: the
/// first awareness attribute (transient over persistent), the Java nodes'
/// sentinel aside, else `zone`.
fn zone_attribute(state: &ClusterState) -> String {
    let metadata = &state.metadata;
    let listed = value(&metadata.transient_settings, AWARENESS)
        .or_else(|| value(&metadata.persistent_settings, AWARENESS))
        .unwrap_or_default();
    listed
        .into_iter()
        .find(|name| name != SENTINEL)
        .unwrap_or_else(|| DEFAULT_ATTRIBUTE.to_owned())
}

/// Why Rust nodes serving ebs are in too few zones under `state`, if they
/// are.
pub(crate) fn zone_shortfall(state: &ClusterState) -> Option<String> {
    let attribute = zone_attribute(state);
    // ALLOC: the attribute's name, once a call.
    let serves = format!("{STORAGE_PREFIX}ebs");
    // ALLOC: one name a zone, a handful.
    let mut zones = BTreeSet::new();
    let mut unzoned = 0usize;
    for (_, node) in state.nodes.nodes.iter() {
        let attr = |key: &str| {
            node.attributes
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
        };
        // A Java node carries the sentinel; only a Rust node holds ebs.
        if attr(&serves) != Some("true") || attr(SENTINEL).is_some() {
            continue;
        }
        match normalise(attr(&attribute)) {
            Some(zone) => {
                zones.insert(zone.to_owned());
            }
            None => unzoned = unzoned.saturating_add(1),
        }
    }
    if zones.len() >= EBS_ZONES {
        return None;
    }
    let found: Vec<&str> = zones.iter().map(String::as_str).collect();
    let none = if unzoned == 0 {
        String::new()
    } else {
        format!(", {unzoned} with no zone")
    };
    Some(format!(
        "an ebs index needs Rust nodes serving ebs in at least {EBS_ZONES} zones \
         (node attribute [{attribute}], set by [serverless.node.attributes] as \
         {attribute}:<zone>); found {} [{}]{none}",
        zones.len(),
        found.join(", ")
    ))
}

/// Why an ebs copy does not open under `state` on a member that runs the
/// quorum log, if it does not: the zones its epochs span are the members'
/// leases' `zone`, so the cluster's awareness must name that attribute.
pub(crate) fn attribute_refusal(state: &ClusterState) -> Option<String> {
    let attribute = zone_attribute(state);
    (attribute != DEFAULT_ATTRIBUTE).then(|| {
        format!(
            "an ebs index's copies span the zones Rust members name in node attribute \
             [{DEFAULT_ATTRIBUTE}], but the cluster's awareness names [{attribute}]"
        )
    })
}

/// Why an ebs copy does not open under `state` on a member that runs no
/// quorum log.
pub(crate) fn ebs_refusal(state: &ClusterState) -> String {
    const NO_LOG: &str = "ebs copies do not open on this stock member: it runs no quorum log";
    match zone_shortfall(state) {
        Some(short) => format!("{short}; and {NO_LOG}"),
        None => NO_LOG.to_owned(),
    }
}

#[cfg(test)]
#[path = "zones_tests.rs"]
mod tests;
