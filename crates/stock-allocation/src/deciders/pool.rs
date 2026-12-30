//! `RoutingPool`: local-only nodes and indices, and remote-capable ones
//! (warm nodes, remote-snapshot indices).
//!
//! Java also counts a warm index as remote-capable when the experimental
//! writable-warm feature flag is on; the flag is off by default and not
//! read here.

use std::fmt;

use oss_stock_cluster_state::metadata::index::IndexMetadata;
use oss_transport::node::DiscoveryNode;

/// A routing pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pool {
    /// `LOCAL_ONLY`.
    LocalOnly,
    /// `REMOTE_CAPABLE`.
    RemoteCapable,
}

impl fmt::Display for Pool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Pool::LocalOnly => "LOCAL_ONLY",
            Pool::RemoteCapable => "REMOTE_CAPABLE",
        })
    }
}

pub(crate) fn has_role(node: &DiscoveryNode, role: &str) -> bool {
    node.roles.iter().any(|r| r.name == role)
}

/// `getNodePool`: warm nodes are remote-capable. A node gone from the
/// cluster, which Java would not read, counts as local.
pub(crate) fn node_pool(node: Option<&DiscoveryNode>) -> Pool {
    if node.is_some_and(|n| has_role(n, "warm")) {
        Pool::RemoteCapable
    } else {
        Pool::LocalOnly
    }
}

/// `getIndexPool`: remote-snapshot indices are remote-capable.
pub(crate) fn index_pool(index: &IndexMetadata) -> Pool {
    if index.settings.get("index.store.type") == Some("remote_snapshot") {
        Pool::RemoteCapable
    } else {
        Pool::LocalOnly
    }
}
