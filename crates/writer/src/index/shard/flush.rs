//! Buffering and scratch admission for a shard that builds native ANN segments.

use std::sync::Arc;

use lucene_index::index_writer::{
    DISABLE_AUTO_FLUSH_MB, DocumentVector, ExplicitDocument, VectorValue,
};

use super::{Shard, message};
use crate::mapping::MappingError;

/// A shard's reservation for its pending batch and the scratch that flushes it.
pub trait FlushCredit: Send {
    /// Adds bytes to the held reservation, or leaves it unchanged.
    fn try_grow(&mut self, extra: u64) -> bool;
}

/// Reserves native writer memory on this node.
pub trait FlushGate: Send + Sync {
    /// The most bytes the pool can reserve for one batch.
    fn limit(&self) -> u64;

    /// The single-block ceiling that every eligible writer can replay.
    fn block_limit(&self) -> u64;

    /// Reserves the first block before it enters the writer.
    fn reserve(&self, bytes: u64) -> Option<Box<dyn FlushCredit>>;
}

const BUFFER_BYTES: usize = 16 << 20;

fn block_bytes(bytes: usize, vectors: &[Vec<DocumentVector>]) -> u64 {
    let bytes = u64::try_from(bytes).unwrap_or(u64::MAX);
    // Charge the buffer itself and the general segment writer's transient
    // encoding/output allocations. Each float or byte row also needs
    // codec construction scratch, including adjacency, ordinal and routing
    // state. Charge the vector rows present in the block.
    vectors
        .iter()
        .flatten()
        .fold(bytes.saturating_mul(9), |need, vector| {
            let dim = match &vector.value {
                VectorValue::Float32(row) => row.len(),
                VectorValue::Byte(row) => row.len(),
            };
            let dim = u64::try_from(dim).unwrap_or(u64::MAX);
            need.saturating_add(super::merge::DISK_GRAPH_BYTES_PER_DOC)
                .saturating_add(dim.saturating_mul(16))
        })
}

pub(super) struct NativeFlush {
    gate: Arc<dyn FlushGate>,
    active: bool,
    pending: Option<(Box<dyn FlushCredit>, u64)>,
}

fn exhausted() -> MappingError {
    MappingError::of_kind(
        "circuit_breaking_exception",
        "the write buffer pool has no room to buffer and flush the native ANN segment",
    )
}

impl Shard<'_> {
    /// Uses `gate` before flushing a segment with a native ANN field.
    ///
    /// # Errors
    /// The writer cannot move automatic flushes under the shard's control.
    pub fn set_native_flush(&mut self, gate: Arc<dyn FlushGate>) -> Result<(), String> {
        if self.native_flush.is_some() {
            // ALLOC: error path; one fixed message.
            return Err("the native flush gate is already installed".to_owned());
        }
        self.native_flush = Some(NativeFlush {
            gate,
            active: false,
            pending: None,
        });
        self.enable_native_flush(super::merge::native_bytes_per_doc(self.mapping.root()) != 0)
    }

    pub(super) fn enable_native_flush(&mut self, native: bool) -> Result<(), String> {
        let Some(flush) = self
            .native_flush
            .as_mut()
            .filter(|flush| native && !flush.active)
        else {
            return Ok(());
        };
        // A mapping that introduces the first native field can have older
        // ordinary documents already buffered. Finish their segment before
        // switching to native buffer admission.
        if self.writer.pending_doc_count() != 0 {
            oss_doc::substring_reserve::writing(|| self.writer.flush()).map_err(|e| message(&e))?;
        }
        // Capacity cannot fail after the engine assigns the block a sequence.
        self.writer
            .set_max_buffered_docs(i32::MAX)
            .map_err(|e| message(&e))?;
        self.writer
            .set_ram_buffer_size_mb(DISABLE_AUTO_FLUSH_MB)
            .map_err(|e| message(&e))?;
        flush.active = true;
        Ok(())
    }

    pub(super) fn before_native_block(
        &mut self,
        docs: &[ExplicitDocument],
        vectors: &[Vec<DocumentVector>],
    ) -> Result<(), MappingError> {
        let Some(flush) = self.native_flush.as_mut().filter(|flush| flush.active) else {
            return Ok(());
        };
        let incoming = docs.iter().enumerate().fold(0usize, |bytes, (i, doc)| {
            let vectors = vectors.get(i).map_or(&[][..], Vec::as_slice);
            // The engine may add its own parent marker before buffering.
            bytes
                .saturating_add(doc.buffered_bytes(vectors))
                .saturating_add(128)
        });
        let need = block_bytes(incoming, vectors);
        if incoming > BUFFER_BYTES || need > flush.gate.block_limit() {
            return Err(MappingError::illegal_argument(
                "the native ANN document block cannot fit the writer's flush budget",
            ));
        }
        let bytes = self.writer.ram_bytes_used().saturating_add(incoming);
        if let Some((held, charged)) = &mut flush.pending {
            let combined = charged.saturating_add(need);
            if bytes <= BUFFER_BYTES && combined <= flush.gate.limit() {
                if !held.try_grow(need) {
                    return Err(exhausted());
                }
                *charged = combined;
                return Ok(());
            }
            // This older batch already holds its flush scratch. Finish it
            // before trying the new block on its own.
            self.flush_native()?;
        }
        if let Some(flush) = &mut self.native_flush {
            flush.pending = Some((flush.gate.reserve(need).ok_or_else(exhausted)?, need));
        }
        Ok(())
    }

    pub(super) fn flush_native(&mut self) -> Result<(), MappingError> {
        let Some(flush) = self.native_flush.as_mut().filter(|flush| flush.active) else {
            return Ok(());
        };
        if self.writer.pending_doc_count() != 0 {
            oss_doc::substring_reserve::writing(|| self.writer.flush())
                .map_err(|e| MappingError::illegal_state(&message(&e)))?;
        }
        flush.pending = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::Expect;
    use crate::mapping::{Mapping, ParseOptions};
    use lucene_store::ByteBuffersDirectory;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    struct Gate {
        allow: Arc<AtomicBool>,
        held: Arc<AtomicU64>,
    }

    impl FlushGate for Gate {
        fn limit(&self) -> u64 {
            u64::MAX
        }

        fn block_limit(&self) -> u64 {
            self.limit()
        }

        fn reserve(&self, bytes: u64) -> Option<Box<dyn FlushCredit>> {
            self.allow.load(Ordering::Relaxed).then(|| {
                self.held.fetch_add(bytes, Ordering::Relaxed);
                Box::new(Credit {
                    allow: Arc::clone(&self.allow),
                    held: Arc::clone(&self.held),
                    bytes,
                }) as Box<dyn FlushCredit>
            })
        }
    }

    struct Credit {
        allow: Arc<AtomicBool>,
        held: Arc<AtomicU64>,
        bytes: u64,
    }

    impl FlushCredit for Credit {
        fn try_grow(&mut self, extra: u64) -> bool {
            if !self.allow.load(Ordering::Relaxed) {
                return false;
            }
            self.held.fetch_add(extra, Ordering::Relaxed);
            self.bytes = self.bytes.saturating_add(extra);
            true
        }
    }

    impl Drop for Credit {
        fn drop(&mut self) {
            self.held.fetch_sub(self.bytes, Ordering::Relaxed);
        }
    }

    #[test]
    fn refused_flush_leaves_the_buffer_retryable_and_existing_credit_refreshes() {
        let dir = ByteBuffersDirectory::new();
        let mapping = Mapping::parse_with(
            br#"{"properties":{"v":{"type":"knn_vector","dimension":3,"method":{"engine":"extended","name":"ivf"}},"label":{"type":"keyword"}}}"#,
            ParseOptions { knn: Some(true), ..ParseOptions::default() },
        )
        .unwrap();
        let (writer, derived) = crate::index::knn::open_writer(&dir, &mapping).unwrap();
        let mut shard = Shard::new(&dir, writer, mapping, 1, Box::new(|| 0))
            .unwrap()
            .with_derived_source(derived);
        let gate = Arc::new(Gate {
            allow: Arc::new(AtomicBool::new(true)),
            held: Arc::new(AtomicU64::new(0)),
        });
        shard.set_native_flush(gate.clone()).unwrap();
        let body = format!(r#"{{"v":[1,2,3],"label":"{}"}}"#, "x".repeat(1_024));
        let first = shard
            .index("first", body.as_bytes(), false, &Expect::default())
            .unwrap();
        let generation = shard.commit_generation();
        assert!(gate.held.load(Ordering::Relaxed) > 0);
        gate.allow.store(false, Ordering::Relaxed);
        let Err(super::super::Refused::Mapping(error)) =
            shard.index("second", body.as_bytes(), false, &Expect::default())
        else {
            panic!("a new block needs its own flush reservation");
        };
        assert_eq!(error.ty, "circuit_breaking_exception");
        assert_eq!(shard.max_seq_no(), first.seq_no);
        assert_eq!(shard.commit_generation(), generation);
        assert_eq!(shard.writer.pending_doc_count(), 1);
        assert!(gate.held.load(Ordering::Relaxed) > 0);
        shard.refresh().unwrap();
        assert_eq!(shard.live_docs(), Some(1));
        assert_eq!(gate.held.load(Ordering::Relaxed), 0);
        gate.allow.store(true, Ordering::Relaxed);
        let second = shard
            .index("second", body.as_bytes(), false, &Expect::default())
            .unwrap();
        assert_eq!(second.seq_no, first.seq_no.saturating_add(1));
        assert!(gate.held.load(Ordering::Relaxed) > 0);
        gate.allow.store(false, Ordering::Relaxed);
        shard.refresh().unwrap();
        assert_eq!(shard.live_docs(), Some(2));
        assert_eq!(gate.held.load(Ordering::Relaxed), 0);
    }
}
