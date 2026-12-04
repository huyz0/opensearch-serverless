//! The processes this node will no longer place shards on: ones that told it
//! they are leaving, and ones whose lease it found revoked after a refused
//! forward. The next lease read drops them from the fleet; until then a
//! shard is placed as if they were not there.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How long a departed process stays out of placement when the lease read
/// has not dropped it yet.
pub const DEPARTED_FOR: Duration = Duration::from_secs(60);

/// Processes (node id, ephemeral id) left out of placement, until a stamp.
#[derive(Debug, Default)]
pub struct Departed {
    set: Mutex<HashMap<(String, String), Instant>>,
    /// Entries held, expired or not: zero lets a lookup skip the lock.
    held: AtomicUsize,
    /// How many times a process was marked.
    marks: AtomicU64,
}

impl Departed {
    /// Leaves the process out of placement for [`DEPARTED_FOR`].
    pub fn mark(&self, node_id: &str, ephemeral_id: &str) {
        let mut set = self.set.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        set.retain(|_, until| *until > now);
        // ALLOC: one entry a departed process, expired ones dropped above.
        set.insert(
            (node_id.to_owned(), ephemeral_id.to_owned()),
            now.checked_add(DEPARTED_FOR).unwrap_or(now),
        );
        self.held.store(set.len(), Ordering::Release);
        self.marks.fetch_add(1, Ordering::AcqRel);
    }

    /// How many times a process has been marked; a placement computed under
    /// one value is stale under another.
    pub fn marks(&self) -> u64 {
        self.marks.load(Ordering::Acquire)
    }

    /// Whether no process is left out of placement now: nothing held, or
    /// only entries whose time has passed.
    pub fn quiet(&self) -> bool {
        if self.held.load(Ordering::Acquire) == 0 {
            return true;
        }
        let set = self.set.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        set.values().all(|until| *until <= now)
    }

    /// Whether the process is left out of placement.
    pub fn is(&self, node_id: &str, ephemeral_id: &str) -> bool {
        if self.held.load(Ordering::Acquire) == 0 {
            return false;
        }
        let set = self.set.lock().unwrap_or_else(PoisonError::into_inner);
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

    // docs/specs/owner-cache AC-6
    #[test]
    fn quiet_is_false_only_while_an_unexpired_entry_is_held() {
        let departed = Departed::default();
        assert!(departed.quiet());
        assert_eq!(departed.marks(), 0);
        departed.mark("n1", "e1");
        assert!(!departed.quiet());
        assert_eq!(departed.marks(), 1);
        let mut set = departed.set.lock().unwrap();
        for until in set.values_mut() {
            *until = Instant::now();
        }
        drop(set);
        assert!(
            departed.quiet(),
            "an entry whose time has passed is not departed"
        );
    }
}
