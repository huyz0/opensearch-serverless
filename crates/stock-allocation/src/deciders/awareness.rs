//! `AwarenessAllocationDecider`: spread a shard's copies over the values
//! of the awareness attributes.
//!
//! Ported from `routing/allocation/decider/AwarenessAllocationDecider.java`
//! at 3.10.0. For each attribute the node must carry it, and the copies
//! on nodes with the node's value (counting the copy as moved there) may
//! not pass the ceiling of copies over values, the values being those of
//! the round's nodes the cluster exclude filter leaves (with forced
//! values added). An index auto-expanded to all nodes is not judged.

use std::collections::HashSet;

use oss_stock_cluster_state::wire::settings::{SettingValue, Settings};

use super::{Answer, Decider};
use crate::allocation::RoutingAllocation;
use crate::copy::Copy;
use crate::decision::Kind;
use crate::metadata_update::NUMBER_OF_REPLICAS;
use crate::nodes::RoutingNode;

const NAME: &str = "awareness";
const ATTRIBUTES: &str = "cluster.routing.allocation.awareness.attributes";
const FORCE: &str = "cluster.routing.allocation.awareness.force.";

/// The awareness decider.
pub struct Awareness;

impl Decider for Awareness {
    fn can_allocate_on(
        &self,
        copy: &Copy,
        node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        under_capacity(copy, node, round, true)
    }

    fn can_remain(&self, copy: &Copy, node: &RoutingNode, round: &RoutingAllocation<'_>) -> Answer {
        under_capacity(copy, node, round, false)
    }
}

/// A list setting: a list value, or a string split on commas.
pub(crate) fn list(settings: &Settings, key: &str) -> Vec<String> {
    match settings.0.get(key) {
        Some(SettingValue::List(items)) => items.clone(),
        Some(SettingValue::String(s)) => s
            .split(',')
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

/// The forced values of `attribute`, when any are set.
fn forced(settings: &Settings, attribute: &str) -> Option<Vec<String>> {
    let values = list(settings, &format!("{FORCE}{attribute}.values"));
    (!values.is_empty()).then_some(values)
}

/// `AutoExpandReplicas.autoExpandToAll()` of `index.auto_expand_replicas`.
fn expands_to_all(settings: &Settings) -> bool {
    settings
        .get("index.auto_expand_replicas")
        .and_then(|v| v.split_once('-'))
        .is_some_and(|(_, max)| max == "all")
}

fn int_setting(settings: &Settings, key: &str) -> i32 {
    settings.get(key).and_then(|v| v.parse().ok()).unwrap_or(0)
}

/// The attribute's value on a node of the round. Java's `equals` on a
/// copy's node without the attribute throws; here it simply does not count.
fn attribute_of<'n>(
    round: &'n RoutingAllocation<'_>,
    node: &str,
    attribute: &str,
) -> Option<&'n str> {
    attribute_on(round.routing_nodes().node(node)?, attribute)
}

/// The attribute's value on the routing node's own node (Java's `node.node()`).
fn attribute_on<'n>(node: &'n RoutingNode, attribute: &str) -> Option<&'n str> {
    node.node
        .as_ref()?
        .attributes
        .iter()
        .find(|(k, _)| k == attribute)
        .map(|(_, v)| v.as_str())
}

fn under_capacity(
    copy: &Copy,
    node: &RoutingNode,
    round: &RoutingAllocation<'_>,
    moving: bool,
) -> Answer {
    let attributes = list(round.settings(), ATTRIBUTES);
    if attributes.is_empty() {
        return Ok(round.decision(Kind::Yes, NAME, || {
            format!("allocation awareness is not enabled, set cluster setting [{ATTRIBUTES}] to enable it")
        }));
    }
    let index = round.index(&copy.shard)?;
    if expands_to_all(&index.settings) {
        return Ok(round.decision(Kind::Yes, NAME, || {
            "allocation awareness is ignored, this index is set to auto-expand to all".to_owned()
        }));
    }
    let shard_count = if copy.search_only() {
        int_setting(&index.settings, "index.number_of_search_replicas")
    } else {
        int_setting(&index.settings, NUMBER_OF_REPLICAS).saturating_add(1)
    };
    for attribute in &attributes {
        let Some(value) = attribute_on(node, attribute) else {
            return Ok(round.decision(Kind::No, NAME, || {
                format!(
                    "node does not contain the awareness attribute [{attribute}]; required attributes cluster setting [{ATTRIBUTES}={}]",
                    attributes.join(",")
                )
            }));
        };
        let current = count_on_value(copy, node, round, moving, attribute, value);
        let mut values: HashSet<String> = round.awareness_values(attribute, copy.search_only());
        if let Some(full) = forced(round.settings(), attribute) {
            values.extend(full);
        }
        let Ok(spread) = i32::try_from(values.len()) else {
            continue;
        };
        if spread == 0 {
            continue;
        }
        // ceil(shard_count / spread); both are small positive counts.
        let maximum = shard_count
            .saturating_add(spread)
            .saturating_sub(1)
            .checked_div(spread)
            .unwrap_or(0);
        if current > maximum {
            return Ok(round.decision(Kind::No, NAME, || {
                format!(
                    "there are too many copies of the shard allocated to nodes with attribute [{attribute}], there are [{shard_count}] total configured shard copies for this shard id and [{spread}] total attribute values, expected the allocated shard count per attribute [{current}] to be less than or equal to the upper bound of the required number of shards per attribute [{maximum}]"
                )
            }));
        }
    }
    Ok(round.decision(Kind::Yes, NAME, || {
        "node meets all awareness attribute requirements".to_owned()
    }))
}

/// `getCurrentNodeCountForAttribute`: started or initializing copies of
/// the shard (of the copy's kind) on nodes with `value`, then the copy
/// counted as moved to `node`.
fn count_on_value(
    copy: &Copy,
    node: &RoutingNode,
    round: &RoutingAllocation<'_>,
    moving: bool,
    attribute: &str,
    value: &str,
) -> i32 {
    let mut count: i32 = 0;
    for other in round.routing_nodes().assigned_copies(&copy.shard) {
        if other.search_only() != copy.search_only() || !(other.started() || other.initializing()) {
            continue;
        }
        let on = other.node().and_then(|n| attribute_of(round, n, attribute));
        if on == Some(value) {
            count = count.saturating_add(1);
        }
    }
    if moving {
        if copy.assigned() {
            let from = if copy.relocating() {
                copy.relocating_node()
            } else {
                copy.node()
            };
            if from != Some(node.id.as_str()) {
                let from_value = from.and_then(|n| attribute_of(round, n, attribute));
                if from_value == Some(value) && count > 0 {
                    count = count.saturating_sub(1);
                }
                count = count.saturating_add(1);
            }
        } else {
            count = count.saturating_add(1);
        }
    }
    count
}
