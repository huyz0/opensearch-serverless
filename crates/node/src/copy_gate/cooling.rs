//! Holders that refused or failed a shard's commit, not asked first for
//! that shard's next commits until their cooldown passes.

use std::time::Instant;

use super::{COOLDOWN, ShardGate};

impl ShardGate {
    /// The holders cooling down now.
    pub(super) fn cooling(&self, now: Instant) -> Vec<String> {
        let mut state = self.state();
        state.cooling.retain(|(_, until)| *until > now);
        // ALLOC: at most the holders that refused within the cooldown.
        state.cooling.iter().map(|(n, _)| n.clone()).collect()
    }

    pub(super) fn cool(&self, node: &str) {
        let until = Instant::now().checked_add(COOLDOWN);
        let mut state = self.state();
        state.cooling.retain(|(n, _)| n != node);
        if let Some(until) = until {
            // ALLOC: one entry a holder refusing within the cooldown, at
            // most the ranking's few.
            state.cooling.push((node.to_owned(), until));
        }
    }
}
