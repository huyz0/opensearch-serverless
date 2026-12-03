//! What the scheduler tells a node about the document counts its indices wait on.

use super::Scheduler;
use crate::ism_run::state_of;

impl Scheduler {
    /// The document count the managed index `index`, which this node owns,
    /// waits on in its current state: the smallest `min_doc_count` of the
    /// state's transitions. None for an index this node does not own, or
    /// whose state waits on no count.
    #[must_use]
    pub fn wanted_count(&self, index: &str) -> Option<u64> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let owned = state.owned.iter().find(|o| o.index == index)?;
        let name = owned.record["state"]["name"].as_str()?;
        state_of(&owned.policy, name)?["transitions"]
            .as_array()?
            .iter()
            .filter_map(|t| t["conditions"]["min_doc_count"].as_u64())
            .min()
    }
}
