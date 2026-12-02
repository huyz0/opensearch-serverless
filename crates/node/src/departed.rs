//! The processes this node will no longer place shards on: ones that told it
//! they are leaving, and ones whose lease it found revoked after a refused
//! forward. The next lease read drops them from the fleet; until then a
//! shard is placed as if they were not there.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How long a departed process stays out of placement when the lease read
/// has not dropped it yet.
pub const DEPARTED_FOR: Duration = Duration::from_secs(60);

/// Processes (node id, ephemeral id) left out of placement, until a stamp.
#[derive(Debug, Default)]
pub struct Departed(Mutex<HashMap<(String, String), Instant>>);

impl Departed {
    /// Leaves the process out of placement for [`DEPARTED_FOR`].
    pub fn mark(&self, node_id: &str, ephemeral_id: &str) {
        let mut set = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        set.retain(|_, until| *until > now);
        // ALLOC: one entry a departed process, expired ones dropped above.
        set.insert(
            (node_id.to_owned(), ephemeral_id.to_owned()),
            now.checked_add(DEPARTED_FOR).unwrap_or(now),
        );
    }

    /// Whether the process is left out of placement.
    pub fn is(&self, node_id: &str, ephemeral_id: &str) -> bool {
        let set = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        !set.is_empty()
            && set
                .get(&(node_id.to_owned(), ephemeral_id.to_owned()))
                .is_some_and(|until| *until > Instant::now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_marked_process_is_out_and_another_incarnation_of_the_node_is_not() {
        let departed = Departed::default();
        assert!(!departed.is("n1", "e1"));
        departed.mark("n1", "e1");
        assert!(departed.is("n1", "e1"));
        assert!(!departed.is("n1", "e2"));
        assert!(!departed.is("n2", "e1"));
    }
}
