//! Changing an index's unit layout in its descriptor by compare-and-swap,
//! as the Java's `MetadataPlane.updateDescriptor` loops do.

use oss_cluster::routing::UnitLayout;
use oss_meta::{DescriptorStore, Target};

/// Swaps a descriptor at most this many times before giving up.
pub(super) const ATTEMPTS: u32 = 20;

/// The most a descriptor register holds.
const MAX_REGISTER_BYTES: usize = 4 << 20;

/// What a layout change did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Swapped {
    /// The descriptor now holds the changed layout.
    Applied(UnitLayout),
    /// `change` declined: the layout it was shown, unchanged.
    Declined(UnitLayout),
    /// The index is gone, recreated, or has no layout.
    NoLayout,
}

/// The layout's record bytes, as the Java writes them.
pub(crate) fn layout_bytes(layout: &UnitLayout) -> Result<Vec<u8>, String> {
    // ALLOC: one layout record a layout change: a unit is written in at
    // most 70 bytes, so 80 a unit (three more for a pending split) and 128
    // hold it, under MAX_UNIT_LAYOUT_BYTES.
    let bound = layout
        .unit_count()
        .saturating_add(3)
        .saturating_mul(80)
        .saturating_add(128)
        .min(oss_format::MAX_UNIT_LAYOUT_BYTES);
    let mut buf = vec![0u8; bound];
    let n = layout
        .to_record()
        .write(&mut buf)
        // ALLOC: error path; one message.
        .map_err(|e| e.to_string())?;
    buf.truncate(n);
    Ok(buf)
}

/// Reads index `name` (of `uuid`), hands its layout to `change`, and swaps
/// in what `change` answers, until a swap lands or [`ATTEMPTS`] are spent.
/// `change` answering `None` declines, and nothing is written.
///
/// # Errors
///
/// The store's failure, a layout that does not read, or the descriptor
/// changing under every attempt.
pub(crate) fn swap_layout(
    descriptors: &DescriptorStore,
    name: &str,
    uuid: &str,
    change: &dyn Fn(&UnitLayout) -> Result<Option<UnitLayout>, String>,
) -> Result<Swapped, String> {
    for _ in 0..ATTEMPTS {
        // ALLOC: one descriptor read an attempt, at most a register.
        let mut buf = vec![0u8; MAX_REGISTER_BYTES];
        // ALLOC: error path; one message.
        let found = descriptors
            .resolve(name, &mut buf)
            .map_err(|e| e.to_string())?;
        let Target::Index(record) = found.target else {
            return Ok(Swapped::NoLayout);
        };
        let Some(bytes) = record.unit_layout.filter(|_| record.uuid == uuid) else {
            return Ok(Swapped::NoLayout);
        };
        // ALLOC: error path; one message.
        let layout = UnitLayout::parse(bytes).map_err(|e| e.to_string())?;
        let Some(next) = change(&layout)? else {
            return Ok(Swapped::Declined(layout));
        };
        let written = layout_bytes(&next)?;
        // ALLOC: one copy of the record to change its layout, a swap.
        let at = oss_meta::HeldAt::of(&record, found.generation);
        let mut updated = record.clone();
        updated.unit_layout = Some(&written);
        // The shard count is the layout's slots: a reserved half is a
        // shard a reader may be asked to open.
        updated.number_of_shards = next.next_unit_id();
        // ALLOC: the written record, at most a register, a swap.
        let mut out = vec![0u8; MAX_REGISTER_BYTES];
        let swapped = descriptors
            .update(at, &updated, &mut out)
            // ALLOC: error path; one message.
            .map_err(|e| e.to_string())?;
        if swapped.is_some() {
            return Ok(Swapped::Applied(next));
        }
    }
    // ALLOC: error path; one message.
    Err(format!("the layout of [{name}] kept changing"))
}
