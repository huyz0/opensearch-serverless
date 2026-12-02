//! What a writer's answer to a tail fetch needs to know of a shard: whether
//! this node writes it, is in doubt of owning it, keeps its tail, and how far
//! it went.

/// What the node knows of a shard that a fetch's answer depends on.
pub trait ShardFacts: Send + Sync {
    /// Whether this node writes the shard.
    fn writes(&self, uuid: &str, shard: u32) -> bool;
    /// Whether this node's ownership is in doubt: its lease is past its
    /// deadline, or a lapse or revocation has it re-reading its heads.
    fn ownership_in_doubt(&self) -> bool;
    /// Whether the tail overlay is on for the shard.
    fn overlay_on(&self, uuid: &str, shard: u32) -> bool;
    /// The highest sequence number the shard holds, or -1.
    fn max_seq_no(&self, uuid: &str, shard: u32) -> i64;
    /// Opens a shard handed here that no write opened yet: whether it is held.
    fn hold_handed(&self, _index: &str, _uuid: &str, _shard: u32) -> bool {
        false
    }
}
