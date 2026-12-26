//! Holding a write's new fields in the index's descriptor, or gating them
//! on a mapping held elsewhere.

use std::sync::Arc;

#[cfg(feature = "reader")]
use oss_blob::BlobStore;
use oss_format::WalRecord;

use oss_writer::bulk::IndexInfo;
use oss_writer::mapping::Mapping;
use oss_writer::mapping_growth::MappingGrowth;

use super::WriterRole;
use super::slot::ShardSlot;

/// Gives the mapping an index's writes must wait for, such as the
/// cluster's, once it holds a document's update.
pub trait GrowthGate: Send + Sync {
    /// The mapping of `index` (uuid `uuid`) when it names every field of
    /// `addition`, which the shard takes before it parses the write again;
    /// `None` while it does not.
    fn held(&self, index: &str, uuid: &str, addition: &Mapping) -> Option<Arc<Mapping>>;
}

/// Where a write's new fields are held before the write is logged.
pub(super) enum Growth {
    /// Written to the index's descriptor after the group applied.
    Descriptor(MappingGrowth),
    /// Held by the gate before a shard takes them: a write whose fields it
    /// does not hold is refused, for its sender to put them there first.
    Gate(Arc<dyn GrowthGate>),
}

impl WriterRole {
    /// Takes a write's new fields only once `gate` holds them, in every
    /// shard this role opens from now on; false when a growth is set
    /// already. A refused write fails with
    /// [`oss_writer::index::GROWTH_MARK`] and the update, the group's later
    /// writes with [`oss_writer::index::DEFERRED_MARK`].
    pub fn set_growth_gate(&self, gate: Arc<dyn GrowthGate>) -> bool {
        self.growth.set(Growth::Gate(gate)).is_ok()
    }

    /// Gives a shard of `index` opened here the role's gate, when it has one.
    pub(super) fn gate_growth(&self, slot: &mut ShardSlot, index: &IndexInfo) {
        let Some(Growth::Gate(gate)) = self.growth.get() else {
            return;
        };
        let gate = Arc::clone(gate);
        // ALLOC: the index's name and uuid, once a shard opened.
        let (name, uuid) = (index.name.clone(), index.uuid.clone());
        slot.set_growth_gate(Arc::new(move |addition: &Mapping| {
            gate.held(&name, &uuid, addition)
        }));
    }

    #[cfg(feature = "reader")]
    /// Grows the descriptors of this role's indexes with a descriptor store over `store`;
    /// false when a growth is set already.
    ///
    /// # Errors
    ///
    /// The descriptor store refusing the config's base.
    pub fn set_mapping_growth(
        &self,
        store: &Arc<dyn BlobStore>,
        config: &crate::assemble::Config,
    ) -> Result<bool, crate::assemble::AssembleError> {
        let descriptors = config
            .registers
            .descriptors(Arc::clone(store), &config.base, config.delete_mode)
            .map_err(|e| crate::assemble::AssembleError::Store(e.to_string()))?;
        let growth = MappingGrowth::new(Arc::new(descriptors));
        Ok(self.growth.set(Growth::Descriptor(growth)).is_ok())
    }

    /// Stages `records` in the log once the descriptor holds the fields the
    /// group added, so a reader never finds a document whose field it cannot
    /// map.
    pub(super) fn commit_group(
        &self,
        slot: &mut ShardSlot,
        index: &IndexInfo,
        records: &[WalRecord<'_>],
    ) -> Result<(), String> {
        self.hold_growth(slot, index)?;
        self.committer_for(slot)?
            .commit(slot.key(), slot.term(), records)
            .map(|_| ())
            .map_err(|e| format!("the write could not be made durable: {e}"))
    }

    /// Writes to the descriptor of `index` what the writes applied to `slot`
    /// added to its mapping; nothing when they added none, or when no growth
    /// is set.
    ///
    /// # Errors
    ///
    /// Why the descriptor could not hold it: the writes are then not logged.
    pub(super) fn hold_growth(
        &self,
        slot: &mut ShardSlot,
        index: &IndexInfo,
    ) -> Result<(), String> {
        let Some(addition) = slot.take_growth() else {
            return Ok(());
        };
        // A gated shard took only what its gate held.
        let Some(Growth::Descriptor(growth)) = self.growth.get() else {
            return Ok(());
        };
        growth
            .grow(&index.name, &index.uuid, &addition)
            .map(|_| ())
            .map_err(|e| format!("the mapping update could not be made durable: {e}"))
    }
}
