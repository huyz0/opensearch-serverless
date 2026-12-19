//! The cluster's record of where its catalog and its leases live: reserved
//! keys in the cluster settings register (`boot::formation` writes and
//! checks them). They are not settings: no update may name one, a snapshot
//! restore never writes one, and the settings API never shows them.

/// The reserved key for the catalog: `blob` or `group`.
pub(crate) const FORMED: &str = "serverless.state.metadata.formed";

/// The reserved key for the node leases: `blob` or `group`.
pub(crate) const MEMBERS_FORMED: &str = "serverless.state.membership.formed";

/// Whether `key` is one of the reserved records.
pub(crate) fn reserved(key: &str) -> bool {
    key == FORMED || key == MEMBERS_FORMED
}
