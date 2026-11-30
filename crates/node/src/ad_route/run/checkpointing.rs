//! A runner's checkpoints: what it reads when it takes a detector over and
//! when it writes its model back.
//!
//! The rules are the spec's: a node that wins a slot with no model of its
//! own reads the marker and the chunks instead of searching the history;
//! the owner writes a checkpoint every `interval_slots` slots by one
//! compare-and-swap conditioned on the marker it loaded, and a write that
//! loses drops the model and is not retried.

use std::collections::HashMap;
use std::sync::Arc;

use oss_anomaly::{Model, Params};
use oss_blob::BlobStore;
use oss_blob::register::ABSENT_GENERATION;
use oss_format::{MAX_CHECKPOINT_CHUNK_BYTES, MAX_CHECKPOINT_CHUNKS, Marker};
use oss_meta::{CheckpointStore, MetaError, Written};

use super::{NAMESPACE, TENANT};

/// What a load of an entity detector found: a model for each entity key,
/// and the marker's generation to give the first write.
pub(super) struct LoadedEntities {
    pub(super) models: HashMap<String, Model>,
    pub(super) generation: u64,
}

/// One record: the key and the model checkpoint, each behind a 4-byte length.
fn push_record(out: &mut Vec<u8>, key: &str, model: &[u8]) {
    for part in [key.as_bytes(), model] {
        out.extend_from_slice(&u32::try_from(part.len()).unwrap_or(u32::MAX).to_le_bytes());
        out.extend_from_slice(part);
    }
}

/// Packs `models` into chunks of at most `MAX_CHECKPOINT_CHUNK_BYTES`, a
/// record never split across two; what does not fit in `MAX_CHECKPOINT_CHUNKS`
/// is left out, and so is a model larger than one chunk.
pub(super) fn pack<'a>(models: impl Iterator<Item = (&'a str, &'a Model)>) -> Vec<Vec<u8>> {
    // ALLOC: at most MAX_CHECKPOINT_CHUNKS chunks of MAX_CHECKPOINT_CHUNK_BYTES, built from held models.
    let mut chunks: Vec<Vec<u8>> = Vec::new();
    for (key, model) in models {
        let mut record = Vec::new();
        push_record(&mut record, key, &model.checkpoint());
        if record.len() > MAX_CHECKPOINT_CHUNK_BYTES {
            continue;
        }
        let fits = chunks
            .last()
            .is_some_and(|l| l.len().saturating_add(record.len()) <= MAX_CHECKPOINT_CHUNK_BYTES);
        if fits && let Some(last) = chunks.last_mut() {
            last.extend_from_slice(&record);
        } else if chunks.len() < MAX_CHECKPOINT_CHUNKS {
            chunks.push(record);
        }
    }
    chunks
}

/// The records of `bytes`, as far as they are whole.
pub(super) fn records(bytes: &[u8]) -> Vec<(&str, &[u8])> {
    let mut out = Vec::new();
    let mut rest = bytes;
    loop {
        let mut part = || -> Option<&[u8]> {
            let (len, tail) = rest.split_first_chunk::<4>()?;
            let n = usize::try_from(u32::from_le_bytes(*len)).ok()?;
            let (part, tail) = (tail.get(..n)?, tail.get(n..)?);
            rest = tail;
            Some(part)
        };
        let (Some(key), Some(model)) = (part(), part()) else {
            return out;
        };
        let Ok(key) = std::str::from_utf8(key) else {
            return out;
        };
        out.push((key, model));
    }
}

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

    /// The checkpoint of an entity detector: every record of a live marker
    /// whose model restores with the parameters `params`; anything else
    /// leaves that entity to a cold start.
    pub(super) fn load_entities(&self, id: &str, params: &Params) -> LoadedEntities {
        let Ok(found) = self.store.read_marker(TENANT, id) else {
            return LoadedEntities {
                models: HashMap::new(),
                generation: ABSENT_GENERATION,
            };
        };
        let mut models = HashMap::new();
        if let Some(Marker::Live { chunks, .. }) = &found.marker {
            for (index, chunk) in chunks.iter().enumerate() {
                let Ok(len) = usize::try_from(chunk.len) else {
                    continue;
                };
                // ALLOC: one chunk, at most the marker's bound of 8 MiB, freed per chunk.
                let mut buf = vec![0u8; len];
                let Ok(n) = self.store.read_chunk(TENANT, id, *chunk, index, &mut buf) else {
                    continue;
                };
                for (key, bytes) in records(buf.get(..n).unwrap_or_default()) {
                    if let Ok(model) = Model::restore(bytes)
                        && model.params() == params
                    {
                        models.insert(key.to_owned(), model);
                    }
                }
            }
        }
        LoadedEntities {
            models,
            generation: found.generation,
        }
    }

    /// Writes the checkpoint of an entity detector's `chunks`, fed up to
    /// `slot`, over the marker `generation`.
    pub(super) fn save_entities(
        &self,
        id: &str,
        chunks: &[Vec<u8>],
        slot: u64,
        generation: u64,
    ) -> Result<Written, MetaError> {
        // ALLOC: one slice a chunk, at most MAX_CHECKPOINT_CHUNKS.
        let parts: Vec<&[u8]> = chunks.iter().map(Vec::as_slice).collect();
        self.store.write(
            TENANT,
            id,
            generation,
            slot,
            &self.node,
            self.nonce(slot),
            &parts,
        )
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

#[cfg(test)]
mod tests {
    use super::{push_record, records};

    #[test]
    fn records_come_back_whole_and_stop_at_a_torn_one() {
        let mut bytes = Vec::new();
        push_record(&mut bytes, "a", b"xyz");
        push_record(&mut bytes, "bc", b"");
        assert_eq!(records(&bytes), vec![("a", &b"xyz"[..]), ("bc", &b""[..])]);
        // a record cut anywhere is left out, the whole ones before it kept
        let whole = bytes.len();
        push_record(&mut bytes, "d", b"123456");
        for cut in whole..bytes.len() {
            assert_eq!(records(&bytes[..cut]).len(), 2, "cut at {cut}");
        }
        assert_eq!(records(&bytes).len(), 3);
        assert!(records(&[]).is_empty());
    }

    #[test]
    fn a_key_that_is_not_text_ends_the_records() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.push(0xff);
        bytes.extend_from_slice(&0u32.to_le_bytes());
        push_record(&mut bytes, "ok", b"");
        assert!(records(&bytes).is_empty());
    }
}
