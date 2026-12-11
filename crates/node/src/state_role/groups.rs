//! The groups a node runs ([ADR 0906]): the root, the data ranges, and the
//! children a split starts. The two handlers look a frame's group up here.
//!
//! [ADR 0906]: ../../../../docs/adr/0906-the-state-role-splits-its-keys-into-ranges.md

use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};

use super::handlers::{Members, ServiceSlot};

/// What the handlers need of one group.
#[derive(Clone)]
pub struct GroupEntry {
    /// Who may speak for the group; `None` for a group set up without a
    /// member list (no range operation is accepted on it).
    pub members: Option<Members>,
    /// The group's running service.
    pub slot: Arc<ServiceSlot>,
}

/// Every group this node holds a replica of.
#[derive(Default)]
pub struct GroupSet {
    map: RwLock<HashMap<u64, GroupEntry>>,
}

impl GroupSet {
    /// A set holding one group.
    #[must_use]
    pub fn single(group: u64, members: Option<Members>, slot: Arc<ServiceSlot>) -> Arc<Self> {
        let set = Arc::new(Self::default());
        set.add(group, GroupEntry { members, slot });
        set
    }

    /// Adds `group`, or replaces its entry.
    pub fn add(&self, group: u64, entry: GroupEntry) {
        self.map
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(group, entry);
    }

    /// The entry of `group`.
    #[must_use]
    pub fn get(&self, group: u64) -> Option<GroupEntry> {
        self.map
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&group)
            .cloned()
    }

    /// The groups held, in no order.
    #[must_use]
    pub fn ids(&self) -> Vec<u64> {
        self.map
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .keys()
            .copied()
            .collect()
    }
}
