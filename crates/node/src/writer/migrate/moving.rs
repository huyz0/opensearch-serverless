//! Writes into a slot whose move to another serverless cluster is frozen
//! (`serverless.clusters.slots`, `<owner>><target>!`), or that another
//! cluster owns: a writer answers them `503`, before it opens or wakes the
//! shard, to be sent again once the move ends at its target. The map is
//! this node's own, read in memory; a writer whose map is behind keeps
//! writing until the source's seal stops it.

use std::sync::{Arc, OnceLock};

use crate::settings::clusters_live::LiveClusters;

/// The reason's prefix, which names the refusal's type in a bulk answer.
pub(in crate::writer) const FROZEN: &str = "serverless_slot_frozen";

/// The map a writer reads frozen slots from, once set.
#[derive(Default)]
pub(in crate::writer) struct Frozen {
    live: OnceLock<Arc<LiveClusters>>,
}

impl Frozen {
    /// Why a write into index `name` is refused, or `None` while its slot
    /// is not frozen here. A writer with no map set refuses nothing.
    pub(in crate::writer) fn refusal(&self, name: &str) -> Option<String> {
        let live = self.live.get()?;
        live.frozen_here(name).then(|| {
            // ALLOC: error path; one message.
            format!(
                "{FROZEN}: [{name}] is moving or moved to another serverless cluster; send the \
                 write again once the move ends"
            )
        })
    }
}

impl super::super::WriterRole {
    /// Refuses writes into slots `live`'s map freezes. `false` when a map
    /// was set already.
    pub(crate) fn set_slot_freezes(&self, live: Arc<LiveClusters>) -> bool {
        self.splits.guards.frozen.live.set(live).is_ok()
    }
}
