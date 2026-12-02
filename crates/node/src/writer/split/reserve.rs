//! Whether a split goes ahead once its build knows what each half keeps,
//! and its reserve in the descriptor.

use oss_cluster::routing::Split;
use oss_writer::bulk::IndexInfo;

use super::super::WriterRole;
use super::context::SplitContext;
use super::layout_cas::{Swapped, swap_layout};

/// Why a split by size was declined: a half would hold no document.
pub(super) const ONE_SIDED: &str =
    "a half would hold no document: the unit's documents sit under routing values one half covers";

impl WriterRole {
    /// Admits `split`, planned from the layout the split read, once its
    /// build knows the documents each half keeps: with `whole_halves`, one
    /// that leaves a half empty is declined, with no request; otherwise it
    /// is reserved, and one the layout no longer plans is dropped again.
    pub(super) fn admit(
        &self,
        ctx: &SplitContext,
        index: &IndexInfo,
        split: Split,
        whole_halves: bool,
        (left, right): (u64, u64),
    ) -> Result<(), String> {
        if whole_halves && (left == 0 || right == 0) {
            return Err(ONE_SIDED.to_owned());
        }
        let got = self.reserve(ctx, index, split.retired.id)?;
        if got != split {
            // ALLOC: error path; one message.
            let why = format!("[{}] changed its layout while it split", index.name);
            return Err(self.abandon(ctx, index, got, None, &why));
        }
        Ok(())
    }

    /// Reserves the split of `unit` in the descriptor: one GET and one PUT.
    fn reserve(&self, ctx: &SplitContext, index: &IndexInfo, unit: u32) -> Result<Split, String> {
        let swapped = swap_layout(&ctx.descriptors, &index.name, &index.uuid, &|layout| {
            if layout.pending().is_some() {
                // ALLOC: error path; one message.
                return Err(format!("a split of [{}] is pending already", index.name));
            }
            let split = layout.plan_split(unit).map_err(|e| e.to_string())?;
            layout
                .with_pending(split)
                .map(Some)
                .map_err(|e| e.to_string())
        })?;
        match swapped {
            Swapped::Applied(layout) => layout
                .pending()
                .copied()
                .ok_or_else(|| "the reserved split is not pending".to_owned()),
            // ALLOC: error path; one message.
            _ => Err(format!("[{}] has no unit layout", index.name)),
        }
    }
}
