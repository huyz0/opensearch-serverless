//! The checkpoint of a detector's models: chunk blobs and the marker that
//! names them.
//!
//! The writer's order is the fence. Chunks go under keys no other writer
//! uses, the marker is read again, and one compare-and-swap (a create when
//! the writer loaded none) makes them the checkpoint. A swap that loses
//! leaves the writer's chunks unnamed, and it deletes them; a swap that wins
//! deletes the chunks of the marker it replaced. A delete swaps the marker to
//! a tombstone first, which no later create or swap beats, and then deletes
//! the chunks. Nothing here lists.

use std::sync::Arc;

use oss_blob::register::ABSENT_GENERATION;
use oss_blob::state::StateStore;
use oss_blob::{BlobError, BlobStore, ByteRange, SliceSource, SwapOutcome};
use oss_format::{
    ChunkRef, MAX_CHECKPOINT_MARKER_BYTES, Marker, checkpoint_chunk_key, checkpoint_marker_key,
};

use crate::error::MetaError;

/// How many times a delete reads the marker and swaps before giving up.
const ATTEMPTS: u32 = 8;

/// What a marker read found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Loaded {
    /// The marker's generation, [`ABSENT_GENERATION`] for none: the value to
    /// give the next [`CheckpointStore::write`].
    pub generation: u64,
    /// The marker, or `None` when there is none.
    pub marker: Option<Marker>,
}

/// How a write ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Written {
    /// The chunks are the checkpoint; this is the marker's generation.
    Applied(u64),
    /// Another writer got there, or the detector was deleted: the writer
    /// drops its model and does not retry.
    Lost,
}

/// The checkpoints of one plugin in one deployment.
pub struct CheckpointStore {
    store: Arc<dyn BlobStore>,
    /// The markers: the plugin state installed for `store`.
    state: Arc<dyn StateStore>,
    base: String,
    namespace: String,
}

impl CheckpointStore {
    /// The checkpoints of `namespace` (`ad`) under `base` (empty, or ending
    /// in `/`) of `store`.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`] for a base or namespace that is not valid.
    pub fn new(store: Arc<dyn BlobStore>, base: &str, namespace: &str) -> Result<Self, MetaError> {
        checkpoint_marker_key(base, namespace, "t", "d")?;
        Ok(Self {
            state: crate::plugin_state::plugin_state(&store),
            store,
            // ALLOC: one copy of the base and of the namespace, once a store.
            base: base.to_owned(),
            // ALLOC: as above.
            namespace: namespace.to_owned(),
        })
    }

    /// This store with its markers in `state` instead of the plugin state
    /// installed for its blob store.
    #[must_use]
    pub fn with_state(mut self, state: Arc<dyn StateStore>) -> Self {
        self.state = state;
        self
    }

    /// Reads a detector's marker: one request.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`] for an invalid id or a damaged marker;
    /// [`MetaError::Blob`].
    pub fn read_marker(&self, tenant: &str, detector: &str) -> Result<Loaded, MetaError> {
        let key = checkpoint_marker_key(&self.base, &self.namespace, tenant, detector)?;
        let mut buf = [0u8; MAX_CHECKPOINT_MARKER_BYTES];
        match self.state.read(&key, &mut buf)? {
            None => Ok(Loaded {
                generation: ABSENT_GENERATION,
                marker: None,
            }),
            Some(read) => Ok(Loaded {
                generation: read.generation,
                marker: Some(Marker::decode(buf.get(..read.len).unwrap_or_default())?),
            }),
        }
    }

    /// Reads chunk `index` of the marker's `chunk` into the front of `buf`
    /// and returns its length: one request.
    ///
    /// # Errors
    ///
    /// [`MetaError::Blob`] for a missing chunk, or one that is not the length
    /// the marker says or does not fit `buf`.
    pub fn read_chunk(
        &self,
        tenant: &str,
        detector: &str,
        chunk: ChunkRef,
        index: usize,
        buf: &mut [u8],
    ) -> Result<usize, MetaError> {
        let key = self.chunk_key(tenant, detector, chunk.nonce, index)?;
        let want = usize::try_from(chunk.len).unwrap_or(usize::MAX);
        let mut scratch = [0u8; 8192];
        let mut filled = 0usize;
        let mut sink = |part: &[u8]| -> Result<(), BlobError> {
            let end = filled.saturating_add(part.len());
            let to = buf.get_mut(filled..end).filter(|_| end <= want).ok_or(
                BlobError::InvalidArgument("a checkpoint chunk is longer than its marker says"),
            )?;
            to.copy_from_slice(part);
            filled = end;
            Ok(())
        };
        self.store
            .get(&key, ByteRange::Full, &mut scratch, &mut sink)?;
        if filled != want {
            return Err(MetaError::Blob(BlobError::InvalidArgument(
                "a checkpoint chunk is shorter than its marker says",
            )));
        }
        Ok(filled)
    }

    /// Makes `chunks` the detector's checkpoint if the marker is still the
    /// one this writer loaded (`held`, [`ABSENT_GENERATION`] when it loaded
    /// none, so a first checkpoint is a create). The chunks are written under
    /// `nonce`, which must differ between writers. `last_fed_slot` is the
    /// last slot the models were fed.
    ///
    /// The marker is read again before the swap, and the write is `Lost`
    /// without a swap when it is a tombstone, is not the one `held`, or was
    /// written with a last fed slot at or past this one, so a writer cannot
    /// roll a newer checkpoint back. The chunks written are deleted on a
    /// loss; the replaced marker's are on a win.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`] for an invalid id, a node id, a chunk count or a
    /// chunk past its limit (nothing written); [`MetaError::Blob`].
    #[allow(clippy::too_many_arguments)] // ARGS: one write's inputs, none optional
    pub fn write(
        &self,
        tenant: &str,
        detector: &str,
        held: u64,
        last_fed_slot: u64,
        node: &str,
        nonce: u64,
        chunks: &[&[u8]],
    ) -> Result<Written, MetaError> {
        // ALLOC: one ref a chunk, at most MAX_CHECKPOINT_CHUNKS (the encode refuses more).
        let mut refs = Vec::with_capacity(chunks.len());
        for chunk in chunks {
            let len = u32::try_from(chunk.len()).unwrap_or(u32::MAX);
            refs.push(ChunkRef { nonce, len });
        }
        let mine = Marker::Live {
            last_fed_slot,
            // ALLOC: one node id, at most 64 bytes (the encode refuses more).
            node: node.to_owned(),
            chunks: refs,
        };
        let value = mine.encode()?;
        // ALLOC: one key a chunk, at most MAX_CHECKPOINT_CHUNKS.
        let mut keys = Vec::with_capacity(chunks.len());
        for (i, _) in chunks.iter().enumerate() {
            keys.push(self.chunk_key(tenant, detector, nonce, i)?);
        }
        let mut scratch = [0u8; 8192];
        for (key, chunk) in keys.iter().zip(chunks) {
            self.store
                .put(key, &mut SliceSource::new(chunk), &mut scratch)?;
        }
        let lost = |keys: &[String]| -> Result<Written, MetaError> {
            self.drop_keys(keys.iter().map(String::as_str));
            Ok(Written::Lost)
        };
        let now = self.read_marker(tenant, detector)?;
        let old = match &now.marker {
            Some(Marker::Tombstone) => return lost(&keys),
            Some(Marker::Live {
                last_fed_slot: there,
                chunks,
                ..
            }) => {
                if *there >= last_fed_slot || now.generation != held {
                    return lost(&keys);
                }
                Some(chunks.clone())
            }
            None => {
                if held != ABSENT_GENERATION {
                    return lost(&keys);
                }
                None
            }
        };
        let marker_key = checkpoint_marker_key(&self.base, &self.namespace, tenant, detector)?;
        let outcome = if held == ABSENT_GENERATION {
            self.state.create(&marker_key, &value)?
        } else {
            self.state.swap(&marker_key, held, &value)?
        };
        let outcome = match outcome {
            // Refused without a generation: after a lost answer the swap may
            // have applied, so the marker, read again, tells before the
            // chunks go.
            SwapOutcome::Conflict(None) => {
                let again = self.read_marker(tenant, detector)?;
                if again.marker.as_ref() != Some(&mine) {
                    return lost(&keys);
                }
                SwapOutcome::Applied(again.generation)
            }
            other => other,
        };
        match outcome {
            SwapOutcome::Applied(generation) => {
                if let Some(old) = old {
                    // ALLOC: one key a chunk of the replaced marker, at most 8.
                    let mut gone = Vec::with_capacity(old.len());
                    for (i, c) in old.iter().enumerate() {
                        gone.push(self.chunk_key(tenant, detector, c.nonce, i)?);
                    }
                    self.drop_keys(gone.iter().map(String::as_str));
                }
                Ok(Written::Applied(generation))
            }
            SwapOutcome::Conflict(_) => lost(&keys),
        }
    }

    /// Deletes a detector's checkpoint: the marker is swapped to a tombstone,
    /// which nothing created or swapped later can beat, and then the chunks
    /// it named are deleted. Deleting twice is safe.
    ///
    /// # Errors
    ///
    /// [`MetaError::Contended`] after eight attempts; [`MetaError::Format`];
    /// [`MetaError::Blob`].
    pub fn delete(&self, tenant: &str, detector: &str) -> Result<(), MetaError> {
        let marker_key = checkpoint_marker_key(&self.base, &self.namespace, tenant, detector)?;
        let tombstone = Marker::Tombstone.encode()?;
        // The chunks of the live marker the last refused swap replaced: a
        // refusal after a lost answer may hide this delete's own tombstone,
        // and once any tombstone is there nothing names them.
        let mut replaced: Option<Vec<ChunkRef>> = None;
        for _ in 0..ATTEMPTS {
            let now = self.read_marker(tenant, detector)?;
            if now.marker == Some(Marker::Tombstone) {
                if let Some(chunks) = replaced {
                    self.drop_chunks(tenant, detector, &chunks)?;
                }
                return Ok(());
            }
            let outcome = if now.generation == ABSENT_GENERATION {
                self.state.create(&marker_key, &tombstone)?
            } else {
                self.state.swap(&marker_key, now.generation, &tombstone)?
            };
            let chunks = match now.marker {
                Some(Marker::Live { chunks, .. }) => Some(chunks),
                _ => None,
            };
            if let SwapOutcome::Applied(_) = outcome {
                if let Some(chunks) = chunks {
                    self.drop_chunks(tenant, detector, &chunks)?;
                }
                return Ok(());
            }
            replaced = chunks;
        }
        Err(MetaError::Contended)
    }

    /// Deletes the chunks a marker named, once nothing names them.
    fn drop_chunks(
        &self,
        tenant: &str,
        detector: &str,
        chunks: &[ChunkRef],
    ) -> Result<(), MetaError> {
        // ALLOC: one key a chunk of the marker, at most 8.
        let mut keys = Vec::with_capacity(chunks.len());
        for (i, c) in chunks.iter().enumerate() {
            keys.push(self.chunk_key(tenant, detector, c.nonce, i)?);
        }
        // ALLOC: one reference a key, at most 8.
        let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
        Ok(self.store.delete_many(&refs)?)
    }

    fn chunk_key(
        &self,
        tenant: &str,
        detector: &str,
        nonce: u64,
        index: usize,
    ) -> Result<String, MetaError> {
        Ok(checkpoint_chunk_key(
            &self.base,
            &self.namespace,
            tenant,
            detector,
            nonce,
            index,
        )?)
    }

    /// Deletes blobs no marker names. A failure costs storage and nothing
    /// else: an unnamed chunk is never read.
    fn drop_keys<'a>(&self, keys: impl Iterator<Item = &'a str>) {
        // ALLOC: one reference a key, at most 8.
        let keys: Vec<&str> = keys.collect();
        if !keys.is_empty() {
            let _ = self.store.delete_many(&keys);
        }
    }
}
