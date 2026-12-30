//! `RemoteStoreMigrationAllocationDecider`: in mixed mode, remote-store
//! indices only on remote nodes, and while migrating to remote store a
//! replica follows its primary.

use oss_stock_cluster_state::metadata::index::IndexMetadata;
use oss_transport::node::DiscoveryNode;

use super::{Answer, Decider};
use crate::allocation::RoutingAllocation;
use crate::copy::Copy;
use crate::decision::Kind;
use crate::error::AllocationError;
use crate::nodes::RoutingNode;
use crate::settings::{COMPATIBILITY_MODE, MIGRATION_DIRECTION};

const NAME: &str = "remote_store_migration";
const SEGMENT_KEYS: [&str; 2] = [
    "remote_store.segment.repository",
    "remote_publication.segment.repository",
];
const TRANSLOG_KEYS: [&str; 2] = [
    "remote_store.translog.repository",
    "remote_publication.translog.repository",
];

/// The decider.
pub struct RemoteStoreMigration;

fn has_any(node: Option<&DiscoveryNode>, keys: &[&str]) -> bool {
    node.is_some_and(|n| n.attributes.iter().any(|(k, _)| keys.contains(&k.as_str())))
}

/// `canHostRemoteStoreIndex`.
fn can_host(index: &IndexMetadata, node: Option<&DiscoveryNode>) -> bool {
    let needs_translog = index
        .settings
        .get("index.remote_store.translog.repository")
        .is_some();
    has_any(node, &SEGMENT_KEYS) && (!needs_translog || has_any(node, &TRANSLOG_KEYS))
}

/// The lower-cased value of a setting, when it is one of `allowed`.
fn choice(
    round: &RoutingAllocation<'_>,
    key: &str,
    default: &'static str,
    allowed: [&'static str; 3],
) -> Result<&'static str, AllocationError> {
    let Some(value) = round.settings().get(key) else {
        return Ok(default);
    };
    allowed
        .into_iter()
        .find(|a| !a.is_empty() && a.eq_ignore_ascii_case(value))
        .ok_or_else(|| {
            AllocationError::setting(key, format!("[{key}] has an unknown value [{value}]"))
        })
}

impl Decider for RemoteStoreMigration {
    fn can_allocate_on(
        &self,
        copy: &Copy,
        node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        let target = node.node.as_ref();
        let direction = choice(
            round,
            MIGRATION_DIRECTION,
            "none",
            ["remote_store", "none", "docrep"],
        )?;
        let details = |yes: bool, reason: &str| {
            let reason = reason.to_owned();
            move || {
                format!(
                    "[{direction} migration_direction]: {} shard copy {} be {} to a {} node{reason}",
                    if copy.primary() { "primary" } else { "replica" },
                    if yes { "can" } else { "can not" },
                    if copy.assigned() {
                        "relocated"
                    } else {
                        "allocated"
                    },
                    if has_any(target, &SEGMENT_KEYS) {
                        "remote"
                    } else {
                        "non-remote"
                    },
                )
            }
        };
        let decide = |yes: bool, reason: &str| {
            round.decision(
                if yes { Kind::Yes } else { Kind::No },
                NAME,
                details(yes, reason),
            )
        };
        if choice(round, COMPATIBILITY_MODE, "strict", ["strict", "mixed", ""])? == "strict" {
            return Ok(decide(true, " for strict compatibility mode"));
        }
        let index = round.index(&copy.shard)?;
        let remote_index = index.settings.get("index.remote_store.enabled") == Some("true");
        let hostable = can_host(index, target);
        match direction {
            "none" => {
                let yes = remote_index == hostable;
                let reason = format!(
                    " for {}remote store backed index",
                    if remote_index { "" } else { "non " }
                );
                Ok(decide(yes, &reason))
            }
            "docrep" => Ok(decide(true, " for DOCREP direction")),
            _ => {
                if remote_index && !hostable {
                    let how = if copy.assigned() {
                        "relocated"
                    } else {
                        "allocated"
                    };
                    let reason = format!(
                        " because a remote store backed index's shard copy can only be {how} to a remote node"
                    );
                    return Ok(decide(false, &reason));
                }
                if copy.primary() {
                    return Ok(decide(hostable, ""));
                }
                if !hostable {
                    return Ok(decide(true, ""));
                }
                let primary_on_remote = round
                    .routing_nodes()
                    .active_primary(&copy.shard)
                    .and_then(|p| p.node())
                    .is_some_and(|id| can_host(index, round.state().nodes.nodes.get(id)));
                Ok(if primary_on_remote {
                    decide(
                        true,
                        " since primary shard copy has been migrated to remote",
                    )
                } else {
                    decide(
                        false,
                        " since primary shard copy is not yet migrated to remote",
                    )
                })
            }
        }
    }
}
