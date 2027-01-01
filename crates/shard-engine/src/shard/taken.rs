//! Segment flushes the caller builds without holding the shard: the writer
//! defers its automatic flush, the caller takes the buffered documents
//! while it holds the shard, builds their segment with the shard let go,
//! and publishes it holding the shard again. Documents keep arriving in a
//! fresh buffer meanwhile (`DocumentsWriter`'s flush on the indexing thread
//! with the others still adding).

pub use lucene_index::index_writer::{BuiltFlush, FailedFlush, TakenFlush};

use super::{Shard, message};

impl Shard<'_> {
    /// The heap the shard's indexing buffer holds: the writer's buffered
    /// documents, those of a flush in flight, and the version map. A caller refreshes the shard when it
    /// passes the node's indexing buffer.
    pub fn indexing_buffer_bytes(&self) -> usize {
        self.writer
            .ram_bytes_used()
            .saturating_add(self.versions.ram_bytes())
    }

    /// Whether this shard's automatic flushes can be taken: a shard that
    /// may build native ANN segments budgets them itself and flushes in
    /// place, and one that flushes by document count alone has no
    /// buffer to stall on.
    fn takes_flushes(&self) -> bool {
        self.native_flush.is_none() && self.writer.ram_buffer_size_mb() > 0.0
    }

    /// Defers the writer's automatic flush while `on`, so that
    /// [`Self::take_flush`] can take it. Off, the next add past the
    /// thresholds flushes in place again.
    pub fn defer_flush(&mut self, on: bool) {
        self.deferring = on && self.takes_flushes();
        self.writer.set_defer_flush(self.deferring);
    }

    /// The buffered documents, when the writer defers its flushes
    /// ([`Self::defer_flush`]), one is due and none is in flight: the caller builds them with [`TakenFlush::build`] over
    /// this shard's directory and hands the result to
    /// [`Self::publish_flush`]. A buffer the writer cannot hand over (one
    /// split by partition) is flushed in place instead.
    ///
    /// # Errors
    ///
    /// The writer refusing the take or the flush in place.
    pub fn take_flush(&mut self) -> Result<Option<TakenFlush>, String> {
        if !self.deferring || !self.writer.flush_wanted() || self.writer.flush_in_flight() {
            return Ok(None);
        }
        let taken = self.writer.take_flush().map_err(|e| message(&e))?;
        if taken.is_none() {
            oss_doc::substring_reserve::writing(|| self.writer.flush()).map_err(|e| message(&e))?;
        }
        Ok(taken)
    }

    /// Publishes the segment built from the documents taken, or abandons a
    /// failed build and deletes its files.
    ///
    /// # Errors
    ///
    /// The build failing, or the writer refusing the segment.
    pub fn publish_flush(
        &mut self,
        built: Result<BuiltFlush, Box<FailedFlush>>,
    ) -> Result<(), String> {
        match built {
            Ok(built) => self.writer.publish_flush(built).map_err(|e| message(&e)),
            Err(failed) => Err(message(&self.writer.abandon_flush(failed))),
        }
    }

    /// Sets the RAM the writer buffers before an automatic flush, in MiB
    /// (`IndexWriterConfig.setRAMBufferSizeMB`, which Java's engine sets
    /// from `indices.memory.index_buffer_size`).
    ///
    /// # Errors
    ///
    /// A size the writer refuses, or a shard that buffers native ANN
    /// segments by its own budget.
    pub fn set_ram_buffer_mb(&mut self, mb: f64) -> Result<(), String> {
        if self.native_flush.is_some() {
            // ALLOC: error path; one fixed message.
            return Err("the shard buffers by its native flush budget".to_owned());
        }
        self.writer
            .set_ram_buffer_size_mb(mb)
            .map_err(|e| message(&e))
    }

    /// Whether a flush is in flight and the documents buffered since,
    /// with those it holds, reach twice the writer's RAM buffer: the
    /// caller waits for the flush before adding more
    /// (`DocumentsWriterFlushControl`'s stall).
    pub fn flush_stalled(&self) -> bool {
        self.writer.flush_stalled()
    }

    /// Whether a taken flush is not yet published or abandoned.
    pub fn flush_in_flight(&self) -> bool {
        self.writer.flush_in_flight()
    }
}

/// Builds `taken` over `dir`, under the node's write reserve as a flush in
/// place is.
///
/// # Errors
///
/// The build failing: what it wrote is deleted when it is handed to
/// [`Shard::publish_flush`].
pub fn build_flush(
    taken: TakenFlush,
    dir: &dyn lucene_store::Directory,
) -> Result<BuiltFlush, Box<FailedFlush>> {
    oss_doc::substring_reserve::writing(|| taken.build(dir))
}
