//! What a group's driver hands to the node: messages, configurations,
//! splits, and questions about the fleet.

use oss_state::NodeId;

/// Where a replica's messages go: fire and forget. An implementation never
/// blocks the driver; it drops a message it cannot queue.
pub trait Outbound: Send + Sync {
    /// Sends `body` (the wire form of one message) to voter `to`.
    fn send(&self, to: NodeId, body: Vec<u8>);

    /// The group's configuration changed (`own` is this replica's id): a
    /// sender for each new peer.
    fn members(&self, _members: &oss_state::members::Members, _own: NodeId) {}

    /// The group applied a split: start group `child` on `replicas` from
    /// `kv`. Called from the driver, so it must not block; it may be called
    /// again for the same child after a restart.
    #[allow(clippy::boxed_local)]
    fn split(&self, _child: u64, _replicas: Vec<NodeId>, _kv: Box<oss_state::Kv>) {}

    /// The split that made `child` was taken back: drop it.
    fn split_cancelled(&self, _child: u64) {}

    /// Whether the node voter `id` runs on is in this node's fleet view;
    /// `None` when this node cannot name it.
    fn present(&self, _id: NodeId) -> Option<bool> {
        Some(true)
    }
}
