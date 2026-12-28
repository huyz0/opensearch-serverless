//! What a shard's writes added to its mapping, kept for the descriptor, and
//! the gate that lets another party take an update first.

use std::sync::Arc;

use oss_doc::document::ParsedDocument;
use oss_doc::mapping::{Mapping, MappingError};

use super::{Refused, Shard, merge};

/// Asked for the mapping a document's update must be held in before the
/// shard takes it, such as the cluster's: that mapping when it names every
/// field of the update, `None` while it does not.
pub type GrowthGate = Arc<dyn Fn(&Mapping) -> Option<Arc<Mapping>> + Send + Sync>;

/// How the reason of a write the gate refused begins; the update's JSON
/// follows it.
pub const GROWTH_MARK: &str = "[oss:mapping_growth]";

/// The reason of a write of the same group after one the gate refused: it
/// waits for that update, so the group keeps its order.
pub const DEFERRED_MARK: &str = "[oss:mapping_growth_deferred]";

/// What a shard's writes added to its mapping, its gate, and whether its
/// current group has stopped at the gate.
#[derive(Default)]
pub(super) struct Held {
    addition: Option<Mapping>,
    gate: Option<GrowthGate>,
    deferring: bool,
}

impl Held {
    /// Refuses a write once the group stopped at a refused update.
    pub(super) fn waiting(&self) -> Result<(), Refused> {
        if self.deferring {
            return Err(Refused::Mapping(MappingError::of_kind(
                "mapping_growth_deferred_exception",
                DEFERRED_MARK,
            )));
        }
        Ok(())
    }

    /// Refuses a write whose `update` the gate does not hold, and every
    /// later write of the group.
    fn stop(&mut self, update: &Mapping) -> Refused {
        self.deferring = true;
        Refused::Mapping(MappingError::of_kind(
            "mapping_growth_needed_exception",
            // ALLOC: the update's text, bounded by the total fields limit; a refused write.
            &format!("{GROWTH_MARK}{}", update.to_json()),
        ))
    }
}

impl Shard<'_> {
    /// What documents added to the mapping since this was last called, for
    /// the descriptor to hold; none when nothing grew it.
    pub fn take_growth(&mut self) -> Option<Mapping> {
        self.growth.addition.take()
    }

    /// Takes a document's mapping update only once `gate` holds it: a
    /// write whose update it does not hold is refused with [`GROWTH_MARK`]
    /// and the update, and the group's later writes with [`DEFERRED_MARK`].
    /// No gate takes every update.
    pub fn set_growth_gate(&mut self, gate: GrowthGate) {
        self.growth.gate = Some(gate);
    }

    /// Starts a group: writes are taken again after a group that stopped.
    pub fn begin_group(&mut self) {
        self.growth.deferring = false;
    }

    /// The parse a write goes ahead with: `parsed` when there is no gate
    /// or it updates nothing. Otherwise the gate's mapping is taken into
    /// the shard's and the write parsed again against it, as Java parses a
    /// write again against the mapping its update was merged into; a write
    /// that still updates it stops the group.
    pub(super) fn admitted(
        &mut self,
        parsed: Option<ParsedDocument>,
        (id, routing, source): (&str, Option<&str>, &[u8]),
    ) -> Result<Option<ParsedDocument>, Refused> {
        let Some(gate) = self.growth.gate.clone() else {
            return Ok(parsed);
        };
        let Some(update) = parsed.as_ref().and_then(|p| p.update.as_ref()) else {
            return Ok(parsed);
        };
        let Some(held) = gate(update) else {
            return Err(self.growth.stop(update));
        };
        // ALLOC: the merged mapping, bounded by the total fields limit; once a held update.
        let merged = self
            .mapping
            .merge_with(&held, self.mapping.limits())
            .map_err(Refused::Mapping)?;
        self.enable_native_flush(merge::native_bytes_per_doc(merged.root()) != 0)
            .map_err(|e| Self::engine(&e))?;
        self.mapping = Arc::new(merged);
        self.fast.invalidate();
        let again = self.parse_new(id, routing, source)?;
        match again.update.as_ref() {
            Some(still) => Err(self.growth.stop(still)),
            None => Ok(Some(again)),
        }
    }

    /// Adds a document's dynamic update to what is pending.
    pub(super) fn note_growth(&mut self, delta: Option<&Mapping>) {
        let Some(delta) = delta else { return };
        // ALLOC: the pending addition, bounded by the total fields limit.
        self.growth.addition = Some(match self.growth.addition.take() {
            Some(pending) => pending
                .merge_with(delta, self.mapping.limits())
                .unwrap_or_else(|_| delta.clone()),
            None => delta.clone(),
        });
    }
}
