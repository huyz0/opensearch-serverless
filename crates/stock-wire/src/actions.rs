//! Action names shared by more than one family.
//!
//! A family's own names live in its module (`bulk::actions`, and so on),
//! so the families never edit this file.

/// The suffix `TransportSingleShardAction` and `TransportShardBulkAction`
/// add to an action for its shard-level request.
pub const SHARD_SUFFIX: &str = "[s]";
/// The suffix `TransportReplicationAction` adds for the primary phase.
pub const PRIMARY_SUFFIX: &str = "[p]";
/// The suffix `TransportReplicationAction` adds for the replica phase.
pub const REPLICA_SUFFIX: &str = "[r]";
