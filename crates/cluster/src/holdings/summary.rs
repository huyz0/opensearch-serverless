//! The summary register of a node's record (docs/specs/ebs-holdings, AC-10):
//! one bit a chunk, set before the chunk can name a shard, so a restarted
//! process reads the chunks it marks alone, not all 1,024.
//!
//! Every bit of a non-empty chunk is set while the summary's writer owns the
//! record: a process sets a chunk's bit (one swap) before it first writes
//! the chunk, and a bit is cleared only by a reconcile that deleted the
//! chunk at the generation it read empty, or, when it read every chunk, read
//! it absent. The next process trusts the bits only when the summary's
//! writer is the process its claim took the record over from; otherwise it
//! reads every chunk. Writes to the summary are compare-and-swap, so a
//! process whose summary another took over fails `Fenced` when it next
//! marks a chunk.

use oss_blob::register::ABSENT_GENERATION;
use oss_blob::{BlobError, RegisterRead, StateStore, SwapOutcome};
use oss_format::{
    CHUNK_WORDS, ChunkBits, decode_holdings_summary, encode_holdings_summary, holdings_summary_key,
};

use super::{ATTEMPTS, Holdings, HoldingsError, HoldingsResult, definite};

/// Every chunk.
pub(super) const ALL: ChunkBits = [u64::MAX; CHUNK_WORDS];

/// No chunk.
pub(super) const NONE: ChunkBits = [0; CHUNK_WORDS];

/// The buffer the summary is read into: a value is under 400 bytes.
const SUMMARY_READ: usize = 512;

/// This process's summary, once taken over.
#[derive(Clone, Copy, Debug)]
pub(super) struct Mine {
    generation: u64,
    /// The chunks that may name a shard now.
    bits: ChunkBits,
    /// The chunks that may have named a shard when this process took over
    /// ([`ALL`] when the summary it found was not trusted).
    pub(super) before: ChunkBits,
    /// Whether the summary found at the takeover was trusted.
    pub(super) trusted: bool,
    /// The bits the summary found held, trusted or not: an absent chunk
    /// among them keeps its bit, as an older process may still create it.
    pub(super) found: ChunkBits,
    /// Bits a reconcile decided to clear and has not cleared yet, so a
    /// reconcile run again clears them too.
    pending: ChunkBits,
}

/// `chunk`'s bit alone.
pub(super) fn bit(chunk: usize) -> ChunkBits {
    let mut bits = NONE;
    set(&mut bits, chunk);
    bits
}

/// Sets `chunk`'s bit.
pub(super) fn set(bits: &mut ChunkBits, chunk: usize) {
    if let Some(word) = bits.get_mut(chunk / 64) {
        *word |= 1u64 << (chunk % 64);
    }
}

/// Whether `chunk`'s bit is set.
pub(super) fn has(bits: &ChunkBits, chunk: usize) -> bool {
    bits.get(chunk / 64)
        .is_some_and(|word| word & (1u64 << (chunk % 64)) != 0)
}

/// The chunks whose bit is set, in order.
pub(super) fn chunks(bits: &ChunkBits) -> impl Iterator<Item = usize> + '_ {
    (0..CHUNK_WORDS.saturating_mul(64)).filter(|&chunk| has(bits, chunk))
}

fn or(a: &ChunkBits, b: &ChunkBits) -> ChunkBits {
    let mut out = *a;
    for (o, b) in out.iter_mut().zip(b) {
        *o |= b;
    }
    out
}

fn without(a: &ChunkBits, b: &ChunkBits) -> ChunkBits {
    let mut out = *a;
    for (o, b) in out.iter_mut().zip(b) {
        *o &= !b;
    }
    out
}

/// The summary's generation, and its writer and bits (`None` when absent
/// or not a summary: either way not trusted).
fn read_summary(
    state: &dyn StateStore,
    key: &str,
) -> HoldingsResult<(u64, Option<(String, ChunkBits)>)> {
    let mut small = [0u8; SUMMARY_READ];
    match state.read(key, &mut small) {
        Ok(read) => Ok(summary_of(read.as_ref().map(|r| (r, &small[..])))),
        // Longer than any summary: read whole for its generation.
        Err(BlobError::InvalidArgument(_)) => {
            // ALLOC: one read buffer of the store's `max_value`, only for a
            // register that is not a summary.
            let mut whole = vec![0u8; state.max_value()];
            let read = state.read(key, &mut whole).map_err(HoldingsError::Store)?;
            Ok(summary_of(read.as_ref().map(|r| (r, &whole[..]))))
        }
        Err(e) => Err(HoldingsError::Store(e)),
    }
}

/// A read's generation, and its writer and bits when it is a summary.
fn summary_of(read: Option<(&RegisterRead, &[u8])>) -> (u64, Option<(String, ChunkBits)>) {
    let Some((read, buf)) = read else {
        return (ABSENT_GENERATION, None);
    };
    let bytes = buf.get(..read.len).unwrap_or(&[]);
    (
        read.generation,
        decode_holdings_summary(bytes)
            .ok()
            // ALLOC: one ephemeral id, at most 128 bytes.
            .map(|(writer, bits)| (writer.to_owned(), bits)),
    )
}

impl Holdings {
    fn summary_key(&self) -> HoldingsResult<String> {
        holdings_summary_key(&self.base, &self.node).map_err(HoldingsError::Refused)
    }

    /// Takes the summary over for this process, with `wanted`'s bits set,
    /// before the reconcile reads or writes a chunk: one read and one swap.
    /// The bits written are those found plus `wanted` when the summary is
    /// trusted, else every chunk until the reconcile has read them all.
    /// Returns the takeover, kept for a reconcile run again (which only
    /// adds `wanted`'s bits).
    ///
    /// # Errors
    ///
    /// [`HoldingsError::Fenced`] when another process owns the record; the
    /// store's errors.
    pub(super) fn take_over(&self, wanted: &ChunkBits) -> HoldingsResult<Mine> {
        let taken = *self.summary.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(mine) = taken {
            self.mark(wanted)?;
            return Ok(mine);
        }
        let key = self.summary_key()?;
        // What the first read that was not this process's own decided.
        let mut decided: Option<(ChunkBits, bool, ChunkBits)> = None;
        let mut last = BlobError::Conflict;
        for _ in 0..ATTEMPTS {
            let (generation, found) = read_summary(&*self.state, &key)?;
            let (before, trusted, found) = match found {
                // This process's own takeover, its answer lost.
                Some((writer, bits)) if writer == self.ephemeral => {
                    let (before, trusted, found) = decided.unwrap_or((ALL, false, ALL));
                    let mine = Mine {
                        generation,
                        bits,
                        before,
                        trusted,
                        found,
                        pending: NONE,
                    };
                    *self.summary.lock().unwrap_or_else(|p| p.into_inner()) = Some(mine);
                    self.mark(wanted)?;
                    return Ok(mine);
                }
                Some((writer, bits)) if self.previous.as_deref() == Some(writer.as_str()) => {
                    (bits, true, bits)
                }
                Some((_, bits)) => (ALL, false, bits),
                None => (ALL, false, NONE),
            };
            decided = Some((before, trusted, found));
            let bits = or(&before, wanted);
            let value = encode_holdings_summary(&self.ephemeral, &bits);
            match self.state.swap(&key, generation, value.as_bytes()) {
                Ok(SwapOutcome::Applied(generation)) => {
                    let mine = Mine {
                        generation,
                        bits,
                        before,
                        trusted,
                        found,
                        pending: NONE,
                    };
                    *self.summary.lock().unwrap_or_else(|p| p.into_inner()) = Some(mine);
                    return Ok(mine);
                }
                Ok(SwapOutcome::Conflict(_)) => {
                    if !self.owned()? {
                        return Err(HoldingsError::Fenced);
                    }
                    last = BlobError::Conflict;
                }
                Err(e) if definite(&e) => return Err(HoldingsError::Store(e)),
                Err(e) => last = e,
            }
        }
        Err(HoldingsError::Store(last))
    }

    /// Whether `chunk` is known absent: this process took the summary over
    /// and the chunk's bit is not set.
    pub(super) fn known_absent(&self, chunk: usize) -> bool {
        self.summary
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_some_and(|mine| !has(&mine.bits, chunk))
    }

    /// Sets `bits` in this process's summary: no request when they are set
    /// already or the summary was never taken over (a later process then
    /// does not trust it), else one swap.
    ///
    /// # Errors
    ///
    /// [`HoldingsError::Fenced`] when another process wrote the summary
    /// since; the store's errors.
    pub(super) fn mark(&self, bits: &ChunkBits) -> HoldingsResult<()> {
        self.rewrite(&|now| or(now, bits))
    }

    /// Clears `bits` in this process's summary, as [`Holdings::mark`].
    ///
    /// # Errors
    ///
    /// As [`Holdings::mark`].
    /// Bits whose clear fails stay pending, cleared by the next call.
    pub(super) fn unmark(&self, bits: &ChunkBits) -> HoldingsResult<()> {
        self.defer_unmark(bits);
        let Some(pending) = self
            .summary
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .map(|mine| mine.pending)
        else {
            return Ok(());
        };
        self.rewrite(&|now| without(now, &pending))?;
        if let Some(mine) = self
            .summary
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_mut()
        {
            mine.pending = NONE;
        }
        Ok(())
    }

    /// Adds `bits` to those the next [`Holdings::unmark`] clears, with no
    /// request.
    pub(super) fn defer_unmark(&self, bits: &ChunkBits) {
        if let Some(mine) = self
            .summary
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_mut()
        {
            mine.pending = or(&mine.pending, bits);
        }
    }

    fn rewrite(&self, next: &dyn Fn(&ChunkBits) -> ChunkBits) -> HoldingsResult<()> {
        let mut summary = self.summary.lock().unwrap_or_else(|p| p.into_inner());
        let Some(mine) = summary.as_mut() else {
            return Ok(());
        };
        let key = self.summary_key()?;
        let mut last = BlobError::Conflict;
        for _ in 0..ATTEMPTS {
            let bits = next(&mine.bits);
            if bits == mine.bits {
                return Ok(());
            }
            let value = encode_holdings_summary(&self.ephemeral, &bits);
            match self.state.swap(&key, mine.generation, value.as_bytes()) {
                Ok(SwapOutcome::Applied(generation)) => {
                    mine.generation = generation;
                    mine.bits = bits;
                    return Ok(());
                }
                Ok(SwapOutcome::Conflict(_)) => last = BlobError::Conflict,
                Err(e) if definite(&e) => return Err(HoldingsError::Store(e)),
                Err(e) => last = e,
            }
            // Read again: this process's own write whose answer was lost,
            // or another process's takeover.
            match read_summary(&*self.state, &key)? {
                (generation, Some((writer, bits))) if writer == self.ephemeral => {
                    mine.generation = generation;
                    mine.bits = bits;
                }
                _ => return Err(HoldingsError::Fenced),
            }
        }
        Err(HoldingsError::Store(last))
    }
}
