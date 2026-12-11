//! The nodes a holder copies an `ebs` commit from (docs/specs/ebs-accept,
//! EA-ii-c design): this node first (the writer, or a draining node, holds
//! the commit's sets), then the holders it last saw confirm this commit or
//! an earlier one, newest first, while that same process is live; never the
//! object store.

use oss_transport::actions::copy_confirm::{MAX_CONFIRM_SOURCE_BYTES, MAX_CONFIRM_SOURCES};

use super::plan::Key;
use super::{ShardGate, lease_of};

impl ShardGate {
    /// The sources a holder of this shard's commit copies from, when its
    /// index is on node disks: at most [`MAX_CONFIRM_SOURCES`], each id at
    /// most [`MAX_CONFIRM_SOURCE_BYTES`] (a longer one is left out), never
    /// `holder` itself, nor a holder remembered for a later commit than
    /// `key` or whose process has changed or left. `None` for a shard copied
    /// from the object store.
    pub(super) fn sources(&self, holder: &str, key: Key) -> Option<Vec<String>> {
        if !self.on_disks() {
            return None;
        }
        let leases = self.gates.leases.current();
        let state = self.state();
        let remembered = state
            .remembered
            .iter()
            .rev()
            .filter(|(node, held)| {
                held.key <= key
                    && lease_of(&leases, node).is_some_and(|l| l.ephemeral_id == held.ephemeral)
            })
            .map(|(node, _)| node);
        let named = std::iter::once(&self.gates.node_id)
            .chain(remembered)
            .filter(|id| id.as_str() != holder && !id.is_empty())
            .filter(|id| id.len() <= MAX_CONFIRM_SOURCE_BYTES);
        // ALLOC: at most MAX_CONFIRM_SOURCES ids of at most 64 bytes.
        let mut sources: Vec<String> = Vec::with_capacity(MAX_CONFIRM_SOURCES);
        for id in named {
            if sources.len() == MAX_CONFIRM_SOURCES {
                break;
            }
            if !sources.contains(id) {
                // ALLOC: as above.
                sources.push(id.clone());
            }
        }
        Some(sources)
    }
}
