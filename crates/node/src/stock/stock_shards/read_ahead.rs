//! Reading a shard bulk's sources before its copy is locked: the copy
//! indexes what was read, so the next bulk's reading overlaps this one's
//! indexing. The read is bounded by bytes; past the bound, and for any
//! source the plan does not cover, the copy reads in place as before.

use oss_stock_engine::engine::{Fast, FastPlan, LocalShard};
use oss_transport::actions::write::BulkOperation;

/// The most source bytes a bulk reads before its copy is locked. A read
/// document holds about twice its source's bytes at peak, so a bulk holds
/// at most twice this outside the lock, whatever its frame size.
pub(super) const READ_AHEAD_BYTES: usize = 8 << 20;

/// Whether any operation could be read ahead: a source with no custom
/// routing. Only then is the plan worth taking, since taking it may
/// compile one.
pub(super) fn wanted(operations: &[BulkOperation<'_>]) -> bool {
    operations
        .iter()
        .any(|op| !op.deletion && op.routing.is_none())
}

/// Each operation's source read against `plan`, in order, `None` where the
/// copy reads it in place: no plan, a deletion, a routed or declined source,
/// or one at or after the source that passes [`READ_AHEAD_BYTES`].
pub(super) fn read(plan: Option<&FastPlan>, operations: &[BulkOperation<'_>]) -> Vec<Option<Fast>> {
    let mut left = Some(READ_AHEAD_BYTES);
    // ALLOC: one slot an operation of the request; the documents in them
    // hold at most about twice READ_AHEAD_BYTES.
    operations
        .iter()
        .map(|op| {
            let plan = plan.filter(|_| !op.deletion)?;
            let source = op.source.as_bytes();
            // Past the bound, every later source is read in place too.
            left = left?.checked_sub(source.len());
            left?;
            LocalShard::read_ahead(plan, &op.id, source, op.routing.as_deref())
        })
        .collect()
}
