//! Which shards of an index on node disks this node still writes, so a
//! drain keeps their sets (docs/specs/ebs-accept EA-v-d).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, PoisonError};

use super::{Commits, Look};

/// Indices whose storage mode a drain remembers, at most; past it, the
/// memo starts again.
const MODES_KNOWN: usize = 4_096;

/// Whether this node writes a shard, by index uuid and number.
pub type Writes = Box<dyn Fn(&str, u32) -> bool + Send + Sync>;

/// The check, and the modes of the indices it looked at.
#[derive(Default)]
pub(super) struct WriterCheck {
    /// Whether this node writes a shard now, when set.
    writes: OnceLock<Writes>,
    /// Whether each index (by uuid) a shard this node writes belongs to is
    /// on node disks, once looked at.
    modes: Mutex<HashMap<String, bool>>,
}

impl WriterCheck {
    /// Reads whether this node writes a shard from `writes`; false when set
    /// already.
    pub(super) fn set(&self, writes: Writes) -> bool {
        self.writes.set(writes).is_ok()
    }

    /// Whether this node writes shard `number` of `index` (uuid `uuid`),
    /// an index on node disks: one look through `commits` the first time a
    /// shard it writes is checked, then the index's mode is remembered (a
    /// storage mode never changes); none for a shard it does not write.
    pub(super) fn on_disks(
        &self,
        commits: &dyn Commits,
        (index, uuid, number): (&str, &str, u32),
    ) -> bool {
        if !self.writes.get().is_some_and(|writes| writes(uuid, number)) {
            return false;
        }
        let modes = || self.modes.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(on_disks) = modes().get(uuid) {
            return *on_disks;
        }
        let Look::Commit { on_disks, .. } = commits.look(index, uuid, number) else {
            // Gone or waiting: its own look says so.
            return false;
        };
        let mut modes = modes();
        if modes.len() >= MODES_KNOWN {
            modes.clear();
        }
        // ALLOC: one entry an index this node writes and holds, at most
        // MODES_KNOWN.
        modes.insert(uuid.to_owned(), on_disks.is_some());
        on_disks.is_some()
    }
}
