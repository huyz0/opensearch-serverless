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
pub struct GroupSet {
    map: RwLock<HashMap<u64, GroupEntry>>,
    joiner: RwLock<Option<Arc<dyn super::handlers::Joiner>>>,
    first: std::sync::atomic::AtomicU64,
    exporter: Arc<super::backup::ExporterSlot>,
    gate: std::sync::OnceLock<Arc<super::process_gate::ProcessGate>>,
}

impl Default for GroupSet {
    fn default() -> Self {
        Self {
            map: RwLock::default(),
            joiner: RwLock::default(),
            first: std::sync::atomic::AtomicU64::new(super::FIRST_RANGE),
            exporter: Arc::default(),
            gate: std::sync::OnceLock::new(),
        }
    }
}

impl GroupSet {
    /// The group the root's first range must name.
    #[must_use]
    pub fn first_range(&self) -> u64 {
        self.first.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Names another first range (a test's).
    pub fn set_first_range(&self, group: u64) {
        self.first
            .store(group, std::sync::atomic::Ordering::Relaxed);
    }

    /// Where this node's backup exporter sits once its target is known
    /// ([ADR 0909] P7): the backup action's handler reads it.
    ///
    /// [ADR 0909]: ../../../../docs/adr/0909-state-groups-sit-on-subsets-and-idle-groups-go-quiet.md
    #[must_use]
    pub fn exporter(&self) -> Arc<super::backup::ExporterSlot> {
        Arc::clone(&self.exporter)
    }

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

    /// Lets a message for an unknown group start it through `joiner`.
    pub fn set_joiner(&self, joiner: Arc<dyn super::handlers::Joiner>) {
        *self.joiner.write().unwrap_or_else(PoisonError::into_inner) = Some(joiner);
    }

    /// What starts unknown groups, if anything.
    #[must_use]
    pub fn joiner(&self) -> Option<Arc<dyn super::handlers::Joiner>> {
        self.joiner
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Takes a listed voter's messages only from the process confirmed at
    /// its address, from now on (the first gate set stays).
    pub fn set_gate(&self, gate: Arc<super::process_gate::ProcessGate>) {
        let _ = self.gate.set(gate);
    }

    /// The gate on listed voters' processes, once set.
    #[must_use]
    pub fn gate(&self) -> Option<&Arc<super::process_gate::ProcessGate>> {
        self.gate.get()
    }

    /// Forgets `group`.
    pub fn remove(&self, group: u64) {
        self.map
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&group);
    }

    /// Whether `group` is held with this very slot.
    #[must_use]
    pub fn has_slot(&self, group: u64, slot: &Arc<ServiceSlot>) -> bool {
        self.get(group).is_some_and(|e| Arc::ptr_eq(&e.slot, slot))
    }

    /// How many groups are held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.map
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// Whether no group is held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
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
