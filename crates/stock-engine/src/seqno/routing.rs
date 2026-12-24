//! What a replication tracker needs of `IndexShardRoutingTable`: the
//! copies of one shard, by allocation id, node and state.

/// The state of one assigned copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyState {
    /// Recovering, a relocation's target included.
    Initializing,
    /// Active.
    Started,
    /// Active and moving to the copy with this allocation id, which the
    /// table lists as initializing.
    Relocating {
        /// The target's allocation id.
        target: String,
    },
}

/// One assigned copy of the shard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardCopy {
    /// Its allocation id.
    pub allocation_id: String,
    /// The node it is on.
    pub node_id: String,
    /// Whether it is the primary (a primary's relocation target is too).
    pub primary: bool,
    /// Its state.
    pub state: CopyState,
}

impl ShardCopy {
    /// An initializing copy.
    pub fn initializing(allocation_id: &str, node_id: &str, primary: bool) -> Self {
        Self::with(allocation_id, node_id, primary, CopyState::Initializing)
    }

    /// A started copy.
    pub fn started(allocation_id: &str, node_id: &str, primary: bool) -> Self {
        Self::with(allocation_id, node_id, primary, CopyState::Started)
    }

    fn with(allocation_id: &str, node_id: &str, primary: bool, state: CopyState) -> Self {
        Self {
            allocation_id: allocation_id.to_owned(),
            node_id: node_id.to_owned(),
            primary,
            state,
        }
    }
}

/// The routing of one shard: its assigned copies, and how many replicas
/// are unassigned.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShardRoutingTable {
    /// The assigned copies; a relocation lists its source (relocating) and
    /// its target (initializing).
    pub copies: Vec<ShardCopy>,
    /// Replicas with no node.
    pub unassigned: usize,
}

impl ShardRoutingTable {
    /// `primaryShard`: the active primary, or the initializing one.
    pub(crate) fn primary(&self) -> Option<&ShardCopy> {
        let mut primaries = self.copies.iter().filter(|c| c.primary);
        let first = primaries.next();
        first
            .filter(|c| c.state != CopyState::Initializing)
            .or_else(|| primaries.find(|c| c.state != CopyState::Initializing))
            .or(first)
    }

    /// The copies Java's `IndexShardRoutingTable` iterates: every assigned
    /// copy but relocation targets.
    pub(crate) fn shards(&self) -> impl Iterator<Item = &ShardCopy> {
        self.copies
            .iter()
            .filter(|c| !self.is_relocation_target(&c.allocation_id))
    }

    /// The relocation target of `copy`, if it is relocating.
    pub(crate) fn target_of(&self, copy: &ShardCopy) -> Option<&ShardCopy> {
        match &copy.state {
            CopyState::Relocating { target } => self.get(target),
            _ => None,
        }
    }

    fn is_relocation_target(&self, allocation_id: &str) -> bool {
        self.copies.iter().any(
            |c| matches!(&c.state, CopyState::Relocating { target } if target == allocation_id),
        )
    }

    /// `getAllInitializingShards`, relocation targets included.
    pub(crate) fn initializing_ids(&self) -> impl Iterator<Item = &str> {
        self.copies
            .iter()
            .filter(|c| c.state == CopyState::Initializing)
            .map(|c| c.allocation_id.as_str())
    }

    /// `allShardsStarted`: no copy initializing, relocating or unassigned.
    pub(crate) fn all_started(&self) -> bool {
        self.unassigned == 0 && self.copies.iter().all(|c| c.state == CopyState::Started)
    }

    /// The copy with `allocation_id`.
    pub(crate) fn get(&self, allocation_id: &str) -> Option<&ShardCopy> {
        self.copies
            .iter()
            .find(|c| c.allocation_id == allocation_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_primary_is_the_active_one_and_its_target_is_named() {
        let mut t = ShardRoutingTable {
            copies: vec![
                ShardCopy::initializing("t", "n2", true),
                ShardCopy {
                    state: CopyState::Relocating { target: "t".into() },
                    ..ShardCopy::started("p", "n1", true)
                },
                ShardCopy::started("r", "n3", false),
            ],
            unassigned: 0,
        };
        assert_eq!(t.primary().map(|p| p.allocation_id.as_str()), Some("p"));
        assert_eq!(t.initializing_ids().collect::<Vec<_>>(), ["t"]);
        assert!(!t.all_started());
        let shards: Vec<&str> = t.shards().map(|c| c.allocation_id.as_str()).collect();
        assert_eq!(shards, ["p", "r"]);
        assert_eq!(
            t.target_of(&t.copies[1]).map(|c| c.allocation_id.as_str()),
            Some("t")
        );
        assert!(t.target_of(&t.copies[2]).is_none());
        assert_eq!(t.get("r").map(|c| c.node_id.as_str()), Some("n3"));
        assert!(t.get("x").is_none());
        t.copies.remove(1);
        assert_eq!(t.primary().map(|p| p.allocation_id.as_str()), Some("t"));
        t.copies = vec![ShardCopy::started("p", "n1", true)];
        assert!(t.all_started());
        t.unassigned = 1;
        assert!(!t.all_started());
        assert!(ShardRoutingTable::default().primary().is_none());
    }
}
