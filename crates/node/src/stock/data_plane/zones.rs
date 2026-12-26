//! Whether an `ebs` copy may open: an ebs index keeps its writes on a
//! quorum log across three zones, so the cluster needs data nodes serving
//! `ebs` in at least three zones, read from the applied state's nodes.

use std::collections::BTreeSet;

use oss_stock_cluster_state::ClusterState;

/// The node attribute naming a node's zone (`serverless.node.attributes`,
/// as `zone:us-east-1a`).
pub(crate) const ZONE: &str = "zone";

/// The attribute a node serving `ebs` announces.
const SERVES_EBS: &str = "oss_storage_ebs";

/// The zones an ebs index's quorum log needs.
pub(crate) const EBS_ZONES: usize = 3;

/// Why an ebs copy does not open under `state`.
pub(crate) fn ebs_refusal(state: &ClusterState) -> String {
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
        if attr(SERVES_EBS) != Some("true") {
            continue;
        }
        match attr(ZONE) {
            Some(zone) => {
                zones.insert(zone.to_owned());
            }
            None => unzoned = unzoned.saturating_add(1),
        }
    }
    if zones.len() < EBS_ZONES {
        let named: Vec<&str> = zones.iter().map(String::as_str).collect();
        return format!(
            "an ebs index needs Rust nodes serving ebs in at least {EBS_ZONES} zones \
             (node attribute [{ZONE}]); the cluster has them in {} {named:?}, \
             and {unzoned} with no zone",
            zones.len()
        );
    }
    "ebs copies do not open on a stock member yet: it runs no quorum log".to_owned()
}

#[cfg(test)]
mod tests {
    use super::super::support::test_state;
    use super::*;

    fn with_ebs(zones: &[Option<&str>]) -> ClusterState {
        let mut state = test_state(20, "rust-1", &[]);
        let like = state.nodes.nodes.get("rust-1").unwrap().clone();
        for (at, zone) in zones.iter().enumerate() {
            let mut node = like.clone();
            node.id = format!("rust-{at}-ebs");
            node.attributes.push((SERVES_EBS.into(), "true".into()));
            if let Some(zone) = zone {
                node.attributes.push((ZONE.into(), (*zone).into()));
            }
            state.nodes.nodes.insert(node.id.clone(), node);
        }
        // A node with a zone that does not serve ebs counts for nothing.
        let mut other = like;
        other.id = "rust-other".into();
        other.attributes.push((ZONE.into(), "z".into()));
        state.nodes.nodes.insert(other.id.clone(), other);
        state
    }

    #[test]
    fn ebs_refuses_fewer_than_three_zones_naming_them() {
        let why = ebs_refusal(&with_ebs(&[Some("a"), Some("b"), Some("a")]));
        assert!(why.contains("at least 3 zones"), "{why}");
        assert!(why.contains("in 2 [\"a\", \"b\"]"), "{why}");
        let why = ebs_refusal(&with_ebs(&[Some("a"), Some("b"), None]));
        assert!(why.contains("1 with no zone"), "{why}");
        let why = ebs_refusal(&with_ebs(&[]));
        assert!(why.contains("in 0 []"), "{why}");
        // Three zones pass the zone check; the member still runs no quorum log.
        let why = ebs_refusal(&with_ebs(&[Some("a"), Some("b"), Some("c")]));
        assert!(!why.contains("zones"), "{why}");
        assert!(why.contains("quorum log"), "{why}");
    }
}
