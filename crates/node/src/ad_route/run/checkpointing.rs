//! A runner's checkpoints: what it reads when it takes a detector over and
//! when it writes its model back.
//!
//! The rules are the spec's: a node that wins a slot with no model of its
//! own reads the marker and the chunks instead of searching the history;
//! the owner writes a checkpoint every `interval_slots` slots by one
//! compare-and-swap conditioned on the marker it loaded, and a write that
//! loses drops the model and is not retried.

use std::sync::Arc;

use oss_anomaly::{Model, Params};
use oss_blob::BlobStore;
use oss_blob::register::ABSENT_GENERATION;
use oss_format::Marker;
use oss_meta::{CheckpointStore, MetaError, Written};

use super::{NAMESPACE, TENANT};

/// What a load found: the model, if one could be restored, and the marker's
/// generation to give the first write.
pub(super) struct Loaded {
    pub(super) model: Option<Model>,
    pub(super) generation: u64,
}

pub(super) struct Checkpointing {
    store: CheckpointStore,
    node: String,
    interval_ms: i64,
}

impl Checkpointing {
    pub(super) fn new(
        store: &Arc<dyn BlobStore>,
        base: &str,
        node: &str,
        interval_ms: i64,
    ) -> Result<Self, MetaError> {
        Ok(Self {
            store: CheckpointStore::new(Arc::clone(store), base, NAMESPACE)?,
            // ALLOC: one node id, once a runner.
            node: node.to_owned(),
            interval_ms,
        })
    }

    /// Whether a checkpoint is due at `slot`, the last having been at `last`,
    /// for slots `period_ms` long: at least one slot after the last.
    pub(super) fn due(&self, slot: u64, last: u64, period_ms: i64) -> bool {
        let gap = i64::try_from(slot.saturating_sub(last)).unwrap_or(i64::MAX);
        gap >= 1 && gap.saturating_mul(period_ms) >= self.interval_ms
    }

    /// The detector's checkpoint, restored when it is a live one of one chunk
    /// whose model has the parameters `params`; a marker that cannot be read
    /// or used leaves the model to a cold start and the generation as read.
    pub(super) fn load(&self, id: &str, params: &Params) -> Loaded {
        let Ok(found) = self.store.read_marker(TENANT, id) else {
            return Loaded {
                model: None,
                generation: ABSENT_GENERATION,
            };
        };
        let model = match &found.marker {
            Some(Marker::Live { chunks, .. }) if chunks.len() == 1 => {
                self.restore(id, chunks.first().copied(), params)
            }
            _ => None,
        };
        Loaded {
            model,
            generation: found.generation,
        }
    }

    fn restore(
        &self,
        id: &str,
        chunk: Option<oss_format::ChunkRef>,
        params: &Params,
    ) -> Option<Model> {
        let chunk = chunk?;
        // ALLOC: one chunk, at most the marker's bound of 8 MiB.
        let mut buf = vec![0u8; usize::try_from(chunk.len).ok()?];
        let n = self.store.read_chunk(TENANT, id, chunk, 0, &mut buf).ok()?;
        let model = Model::restore(buf.get(..n)?).ok()?;
        (model.params() == params).then_some(model)
    }

    /// Writes `model`'s checkpoint, fed up to `slot`, over the marker
    /// `generation`.
    pub(super) fn save(
        &self,
        id: &str,
        model: &Model,
        slot: u64,
        generation: u64,
    ) -> Result<Written, MetaError> {
        let bytes = model.checkpoint();
        self.store.write(
            TENANT,
            id,
            generation,
            slot,
            &self.node,
            self.nonce(slot),
            &[&bytes],
        )
    }

    /// A key no other node's write of this slot shares.
    fn nonce(&self, slot: u64) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for b in self.node.bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        h ^ slot.wrapping_mul(0x9e37_79b9_7f4a_7c15)
    }
}
