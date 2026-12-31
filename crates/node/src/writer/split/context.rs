//! What a split on this node reads and writes besides the role: the store
//! the halves are built in, the descriptors whose layout it switches, and
//! how long the retired unit's writes are re-planned here.

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_cluster::routing::{Split, UnitLayout};
use oss_meta::{DeleteMode, DescriptorStore, Target};
use oss_writer::bulk::IndexInfo;
use oss_writer::index::{MergeGate, MergeGuard};
use oss_writer::mapping::Mapping;

/// The most a descriptor register holds.
const MAX_REGISTER_BYTES: usize = 4 << 20;

/// How long after its switch a retired unit's writes are re-planned onto
/// its halves here, beyond the index cache's confirm window: senders
/// route by a layout at most that old, and a margin covers a slow one.
pub const FORWARD_MARGIN_MILLIS: u64 = 300_000;

/// The parts a split needs that the writer role does not hold.
pub struct SplitContext {
    pub(super) store: Arc<dyn BlobStore>,
    pub(super) base: String,
    pub(super) descriptors: DescriptorStore,
    /// This node's id: the reader of its own log, and where a retired
    /// unit's waiting writes are told they went.
    pub(super) node: String,
    /// How long a retired unit's writes are re-planned here.
    pub(super) forward_millis: u64,
    /// Held while a split runs: one at a time on a node.
    pub(super) running: std::sync::Mutex<()>,
    /// The cluster's split settings in force: how long a split may hold.
    pub(super) switch: super::SplitSwitch,
}

impl SplitContext {
    /// A context over `store` under `base`, for node `node`, re-planning a
    /// retired unit's writes for `confirm_millis` (the index cache's
    /// confirm window) and a five-minute margin.
    ///
    /// # Errors
    ///
    /// The store refusing the base.
    pub fn new(
        (registers, store): (&crate::meta_registers::MetaRegisters, Arc<dyn BlobStore>),
        base: &str,
        deletes: DeleteMode,
        node: &str,
        confirm_millis: u64,
    ) -> Result<Self, String> {
        // The switch is recorded in the index's change stripe: a cache
        // confirming the index sees the new layout within its window.
        let stripes = (registers.stripes(Arc::clone(&store), base)).map_err(|e| e.to_string())?;
        let descriptors = (registers.descriptors(Arc::clone(&store), base, deletes))
            .map_err(|e| e.to_string())?
            .record_changes_in(stripes);
        Ok(Self {
            store,
            // ALLOC: startup only.
            base: base.to_owned(),
            descriptors,
            node: node.to_owned(),
            forward_millis: confirm_millis.saturating_add(FORWARD_MARGIN_MILLIS),
            running: std::sync::Mutex::new(()),
            switch: super::SplitSwitch::default(),
        })
    }

    /// The same context reading its hold deadline from `switch`.
    #[must_use]
    pub fn with_switch(mut self, switch: super::SplitSwitch) -> Self {
        self.switch = switch;
        self
    }

    /// The cluster's split settings this context reads.
    pub fn switch(&self) -> &super::SplitSwitch {
        &self.switch
    }

    /// The layout and mapping of `index` in its descriptor: one GET.
    ///
    /// # Errors
    ///
    /// The store's failure, or the index gone, recreated or without a
    /// layout.
    pub(super) fn read(
        &self,
        index: &IndexInfo,
    ) -> Result<(UnitLayout, Mapping, oss_writer::index::knn::WriterFormat), String> {
        // ALLOC: one descriptor read a split, at most a register.
        let mut buf = vec![0u8; MAX_REGISTER_BYTES];
        let found = self
            .descriptors
            .resolve(&index.name, &mut buf)
            .map_err(|e| e.to_string())?;
        let Target::Index(record) = found.target else {
            // ALLOC: error path; one message.
            return Err(format!("no such index [{}]", index.name));
        };
        let Some(bytes) = record.unit_layout.filter(|_| record.uuid == index.uuid) else {
            // ALLOC: error path; one message.
            return Err(format!(
                "[{}] has no unit layout: only an adaptive index splits",
                index.name
            ));
        };
        let layout = UnitLayout::parse(bytes).map_err(|e| e.to_string())?;
        let mapping = Mapping::from_descriptor(record.mapping.as_deref())
            .map_err(|e| e.to_string())?
            .with_limits(oss_writer::mapping::Limits::of_settings(record.settings));
        Ok((
            layout,
            mapping,
            super::super::stored_codec::of(record.settings),
        ))
    }
}

impl SplitContext {
    /// Whether the head of `unit` of `index` still names this node at
    /// `term`: one GET. A node that took the head before the split was
    /// reserved holds writes this node never saw; one that takes it after
    /// sees the split pending and drops it.
    ///
    /// # Errors
    ///
    /// The store's failure, or a head that does not read.
    pub(super) fn holds(&self, index: &IndexInfo, unit: u32, term: i64) -> Result<bool, String> {
        let key = oss_cluster::heads::shard_head_key(&self.base, &index.name, unit);
        // ALLOC: one head read a split, a head's bytes.
        let mut buf = vec![0u8; 1 << 16];
        let Some(read) = self
            .descriptors
            .shard_registers()
            .read(&key, &mut buf)
            .map_err(|e| e.to_string())?
        else {
            return Ok(false);
        };
        let head = buf
            .get(..read.len)
            .ok_or("a head longer than its read")
            .and_then(|b| {
                oss_format::ShardHead::parse(b).map_err(|_| "a head that does not read")
            })?;
        Ok(head.term == term
            && head.owner_node_id.as_deref() == Some(self.node.as_str())
            && head.index_uuid.as_deref().is_none_or(|u| u == index.uuid))
    }
}

/// What a split did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SplitDone {
    /// The split the layout now holds applied.
    pub split: Split,
    /// The documents the lower half was built with.
    pub left_docs: u64,
    /// The documents the upper half was built with.
    pub right_docs: u64,
    /// The unit's records past the build's commit replayed into the
    /// halves, over both reads of the tail.
    pub tail_records: u64,
}

/// A gate that grants every build, for a node that does not merge.
pub(super) struct Unbounded;

impl MergeGate for Unbounded {
    fn try_start(&self, _bytes: u64) -> Option<Box<dyn MergeGuard>> {
        Some(Box::new(()))
    }
}

#[cfg(test)]
mod tests {
    use oss_blob::Emulator;
    use oss_blob::state::{MemState, StateStore};
    use oss_format::ShardHead;

    use super::*;

    /// docs/specs/metadata-on-state/SPEC.md AC-19: the hold check reads the
    /// head from the catalog's register store.
    #[test]
    fn the_hold_check_reads_the_head_from_the_catalogs_register_store() {
        let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
        let state: Arc<dyn StateStore> = Arc::new(MemState::new(1 << 20));
        let mut ctx = SplitContext::new(
            (
                &crate::meta_registers::MetaRegisters::default(),
                Arc::clone(&store),
            ),
            "",
            DeleteMode::Conditional,
            "n1",
            0,
        )
        .expect("context");
        let head = ShardHead {
            index: "i".to_owned(),
            shard: 0,
            term: 3,
            owner_node_id: Some("n1".to_owned()),
            owner_ephemeral_id: Some("e1".to_owned()),
            lease_expires_at_millis: 1,
            index_uuid: Some("u".to_owned()),
            writers: Vec::new(),
            sealed: false,
        };
        let key = oss_cluster::heads::shard_head_key("", "i", 0);
        state
            .create(&key, &head.to_bytes().expect("head"))
            .expect("held");
        let index = IndexInfo {
            name: "i".into(),
            uuid: "u".into(),
            shards: 1,
            layout: None,
            partition_size: 1,
            routing_shards: 1,
            routing_required: false,
            default_pipeline: None,
            final_pipeline: None,
            write_block: Default::default(),
            read_block: false,
            split_max_bytes: None,
            min_copies: None,
            spare: None,
            copy_gate: None,
            quorum_logged: false,
            caps: oss_format::EngineCaps::HYBRID,
            merge: Default::default(),
        };
        assert!(
            !ctx.holds(&index, 0, 3).expect("reads"),
            "the bucket holds none"
        );
        ctx.descriptors = DescriptorStore::new(store, "", DeleteMode::Conditional)
            .expect("catalog")
            .with_state(state);
        assert!(ctx.holds(&index, 0, 3).expect("reads"));
    }
}
