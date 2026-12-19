//! The cluster's record of where its catalog, its leases and its shards'
//! registers live: reserved
//! keys in the cluster settings register (`boot::formation` writes and
//! checks them). They are not settings: no update may name one, a snapshot
//! restore never writes one, and the settings API never shows them.

/// The reserved key for the catalog: `blob` or `group`, then `+members`
/// and `+shards` for each later family on the group (`boot::formation`).
pub(crate) const FORMED: &str = "serverless.state.metadata.formed";

/// The reserved key for the node leases: `blob` or `group`.
pub(crate) const MEMBERS_FORMED: &str = "serverless.state.membership.formed";

/// The reserved key for shard heads and commits: `blob` or `group`.
pub(crate) const SHARDS_FORMED: &str = "serverless.state.shards.formed";

/// Whether `key` is one of the reserved records.
pub(crate) fn reserved(key: &str) -> bool {
    key == FORMED || key == MEMBERS_FORMED || key == SHARDS_FORMED
}
