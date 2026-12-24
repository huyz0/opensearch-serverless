//! Unit splits on the writer: the fences every writer keeps while a split
//! of an adaptive index may be pending or a unit retired (ADR 0110).
//!
//! - A unit the layout neither holds live nor reserves for a pending split's
//!   halves is not opened: it was retired by a split, and a write for it
//!   was routed by a stale layout.
//! - A node that opens the unit a pending split would retire drops that
//!   split before serving a write, so a splitter that lost the unit can no
//!   longer switch the layout over writes it never saw.

mod context;
mod forward;
mod layout_cas;
mod mover;
mod reserve;
mod trigger;

pub use context::{SplitContext, SplitDone};
pub(super) use forward::Forwards;
pub use trigger::{
    INDEX_SPLIT_MAX_UNIT_BYTES, SETTINGS as SPLIT_SETTINGS, SPLIT_ENABLED, SplitSwitch,
};

use oss_cluster::routing::UnitLayout;
use oss_meta::DescriptorStore;

use layout_cas::{Swapped, swap_layout};

/// Whether unit `unit` of `layout` may be opened as a writer: a live unit,
/// or a half a pending split reserved.
pub(crate) fn openable(layout: &UnitLayout, unit: u32) -> bool {
    layout.units().iter().any(|u| u.id == unit)
        || layout
            .pending()
            .is_some_and(|p| p.left.id == unit || p.right.id == unit)
}

/// The layout in a descriptor's `bytes` for a writer opening `unit` of
/// `index`, none for an index without a shard mode.
///
/// # Errors
///
/// An unreadable layout, or one where `unit` is not [`openable`]: a write
/// for a unit a split retired was routed by a stale layout.
pub(crate) fn fence(
    bytes: Option<&[u8]>,
    index: &str,
    unit: u32,
) -> Result<Option<UnitLayout>, String> {
    let Some(bytes) = bytes else {
        return Ok(None);
    };
    // ALLOC: error path; one message.
    let layout = UnitLayout::parse(bytes).map_err(|e| e.to_string())?;
    if !openable(&layout, unit) {
        // ALLOC: error path; one message.
        return Err(format!(
            "[{index}][{unit}] is not a live unit of the index: its layout changed"
        ));
    }
    Ok(Some(layout))
}

/// Settles the layout of `index` for `unit`, whose head this node just
/// won, from a descriptor read made after the claim: refuses a unit a split
/// retired since the read [`fence`] judged (its `layout`), and drops a
/// pending split that would retire `unit`. True when a pending split was
/// dropped; nothing is read for an index without a mode (`layout` none).
///
/// One descriptor GET an open of a moded unit, and one conditional PUT when
/// a pending split is dropped.
///
/// # Errors
///
/// `unit` is no longer [`openable`]: the layout changed while the head was
/// claimed, and the write is refused so its sender re-reads the descriptor.
/// Otherwise as [`swap_layout`].
pub(crate) fn settle_claimed(
    layout: Option<&UnitLayout>,
    descriptors: &DescriptorStore,
    index: &oss_writer::bulk::IndexInfo,
    unit: u32,
) -> Result<bool, String> {
    if layout.is_none() {
        return Ok(false);
    }
    let swapped = swap_layout(descriptors, &index.name, &index.uuid, &|layout| {
        if !openable(layout, unit) {
            // ALLOC: error path; one message.
            return Err(format!(
                "[{}][{unit}] is not a live unit of the index: its layout changed while it opened",
                index.name
            ));
        }
        Ok(layout
            .pending()
            .is_some_and(|p| p.retired.id == unit)
            .then(|| layout.without_pending()))
    })?;
    Ok(matches!(swapped, Swapped::Applied(_)))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use oss_blob::{BlobStore, Emulator, S3Op};
    use oss_cluster::routing::{ShardMode, UnitLayout};
    use oss_format::IndexRecord;
    use oss_meta::{DeleteMode, DescriptorStore, Target};
    use oss_writer::bulk::IndexInfo;

    use super::{fence, openable, settle_claimed};

    fn bytes(layout: &UnitLayout) -> Vec<u8> {
        let mut out = vec![0u8; 4096];
        let n = layout.to_record().write(&mut out).expect("write");
        out.truncate(n);
        out
    }

    /// A store holding index `sp` of uuid `u1` with `layout`.
    fn holding(layout: &UnitLayout) -> (Arc<dyn BlobStore>, DescriptorStore) {
        let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
        let descriptors =
            DescriptorStore::new(Arc::clone(&store), "", DeleteMode::Conditional).expect("store");
        let written = bytes(layout);
        let mut record = IndexRecord::new("sp", "u1", layout.next_unit_id());
        record.unit_layout = Some(&written);
        descriptors
            .create(&record, 1, &mut vec![0u8; 8192])
            .expect("creates");
        (store, descriptors)
    }

    fn layout_in(descriptors: &DescriptorStore) -> UnitLayout {
        let mut buf = vec![0u8; 8192];
        let found = descriptors.resolve("sp", &mut buf).expect("resolves");
        let Target::Index(record) = found.target else {
            panic!("an index")
        };
        UnitLayout::parse(record.unit_layout.expect("a layout")).expect("layout")
    }

    fn info() -> IndexInfo {
        IndexInfo {
            name: "sp".into(),
            uuid: "u1".into(),
            shards: 1,
            layout: None,
            partition_size: 1,
            routing_shards: 1,
            routing_required: false,
            write_block: Default::default(),
            read_block: false,
            split_max_bytes: None,
            min_copies: None,
            spare: None,
            copy_gate: None,
            quorum_logged: false,
            caps: oss_format::EngineCaps::HYBRID,
            default_pipeline: None,
            final_pipeline: None,
            merge: Default::default(),
        }
    }

    fn gets_and_puts(store: &Arc<dyn BlobStore>) -> (u64, u64) {
        let meter = store.meter();
        (
            [S3Op::Get, S3Op::GetRange, S3Op::Head]
                .into_iter()
                .map(|op| meter.count(op))
                .sum(),
            meter.count(S3Op::Put),
        )
    }

    #[test]
    fn live_units_and_a_pending_splits_halves_open_and_a_retired_unit_does_not() {
        let whole = UnitLayout::initial(ShardMode::Adaptive, 1).expect("layout");
        let split = whole.plan_split(0).expect("plan");
        assert!(openable(&whole, 0));
        assert!(!openable(&whole, 1));
        let pending = whole.with_pending(split).expect("pending");
        assert!(openable(&pending, 0));
        assert!(openable(&pending, split.left.id) && openable(&pending, split.right.id));
        let applied = whole.apply(split).expect("applied");
        assert!(!openable(&applied, 0), "the retired parent");
        assert!(openable(&applied, split.left.id) && openable(&applied, split.right.id));
        assert!(!openable(&applied, 3), "an id never given");
    }

    #[test]
    fn the_fence_refuses_a_retired_unit_and_passes_a_half_and_an_index_without_a_mode() {
        let whole = UnitLayout::initial(ShardMode::Adaptive, 1).expect("layout");
        let split = whole.plan_split(0).expect("plan");
        let applied = bytes(&whole.apply(split).expect("applied"));
        let refused = fence(Some(&applied), "sp", 0).expect_err("the retired parent");
        assert!(refused.contains("[sp][0] is not a live unit"), "{refused}");
        assert!(
            fence(Some(&applied), "sp", split.left.id)
                .expect("a half")
                .is_some()
        );
        assert!(fence(None, "sp", 0).expect("no mode").is_none());
        assert!(fence(Some(b"not a layout"), "sp", 0).is_err());
    }

    #[test]
    fn settling_drops_a_pending_split_of_the_unit_with_one_get_and_one_put() {
        let whole = UnitLayout::initial(ShardMode::Adaptive, 1).expect("layout");
        let pending = whole
            .with_pending(whole.plan_split(0).expect("plan"))
            .expect("pending");
        let (store, descriptors) = holding(&pending);
        let before = gets_and_puts(&store);
        assert!(settle_claimed(Some(&whole), &descriptors, &info(), 0).expect("settles"));
        let after = gets_and_puts(&store);
        assert_eq!(
            (
                after.0.saturating_sub(before.0),
                after.1.saturating_sub(before.1)
            ),
            (1, 1)
        );
        let now = layout_in(&descriptors);
        assert!(now.pending().is_none());
        assert_eq!(now.units(), pending.units());
        assert_eq!(now.next_unit_id(), pending.next_unit_id());
    }

    #[test]
    fn settling_a_unit_with_nothing_pending_reads_once_and_an_index_without_a_mode_reads_nothing() {
        let whole = UnitLayout::initial(ShardMode::Adaptive, 1).expect("layout");
        let (store, descriptors) = holding(&whole);
        let before = gets_and_puts(&store);
        assert!(!settle_claimed(Some(&whole), &descriptors, &info(), 0).expect("settles"));
        assert!(!settle_claimed(None, &descriptors, &info(), 0).expect("no mode"));
        let after = gets_and_puts(&store);
        assert_eq!(
            (
                after.0.saturating_sub(before.0),
                after.1.saturating_sub(before.1)
            ),
            (1, 0)
        );
    }

    #[test]
    fn a_split_applied_while_the_head_was_claimed_refuses_the_open() {
        // The open's first read saw the split pending; the splitter switched
        // before this node won the head.
        let whole = UnitLayout::initial(ShardMode::Adaptive, 1).expect("layout");
        let split = whole.plan_split(0).expect("plan");
        let (_, descriptors) = holding(&whole.apply(split).expect("applied"));
        let refused = settle_claimed(Some(&whole), &descriptors, &info(), 0).expect_err("refused");
        assert!(refused.contains("changed while it opened"), "{refused}");
        assert!(
            !settle_claimed(Some(&whole), &descriptors, &info(), split.left.id).expect("a half")
        );
    }
}
