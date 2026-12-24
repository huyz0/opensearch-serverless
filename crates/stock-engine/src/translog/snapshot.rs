//! `MultiSnapshot` and `SeqNoFilterSnapshot`: the operations of several
//! generations, newest generation first, each sequence number returned once
//! (the newest copy wins), filtered to a range.

use std::collections::HashMap;

use super::error::TranslogError;
use super::operation::Operation;
use super::reader::GenerationSnapshot;
use crate::seqno::UNASSIGNED_SEQ_NO;

/// Bits in one block of [`SeqNoSet`], as Java's `BIT_SET_SIZE`.
const BLOCK_BITS: i64 = 1024;
const BLOCK_WORDS: usize = 16;

/// The sequence numbers already returned, in blocks of 1,024.
#[derive(Debug, Default)]
struct SeqNoSet {
    blocks: HashMap<i64, [u64; BLOCK_WORDS]>,
}

impl SeqNoSet {
    /// Marks `seq_no`; whether it was marked before.
    fn get_and_set(&mut self, seq_no: i64) -> bool {
        let key = seq_no.div_euclid(BLOCK_BITS);
        let bit = usize::try_from(seq_no.rem_euclid(BLOCK_BITS)).unwrap_or(0);
        // ALLOC: one block a 1,024 sequence numbers read, as Java's.
        let block = self.blocks.entry(key).or_insert([0; BLOCK_WORDS]);
        // `bit` is below 1,024, so `word` is below the block's 16 words.
        let (word, mask) = (bit / 64, 1u64 << (bit % 64));
        let was = block[word] & mask != 0;
        block[word] |= mask;
        was
    }
}

/// Operations read from a translog, as `Translog.newSnapshot` returns them.
/// It holds the generations' files open, so trimming the translog after it
/// was taken does not cut it short.
pub struct Snapshot {
    generations: Vec<GenerationSnapshot>,
    index: usize,
    seen: SeqNoSet,
    overridden: i32,
    filtered: i32,
    from_seq_no: i64,
    to_seq_no: i64,
    required_full_range: bool,
    returned: i64,
}

impl std::fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Snapshot")
            .field("generations", &self.generations.len())
            .field("from_seq_no", &self.from_seq_no)
            .field("to_seq_no", &self.to_seq_no)
            .finish_non_exhaustive()
    }
}

impl Snapshot {
    /// `generations` newest first.
    pub(crate) fn new(
        generations: Vec<GenerationSnapshot>,
        from_seq_no: i64,
        to_seq_no: i64,
        required_full_range: bool,
    ) -> Self {
        Self {
            generations,
            index: 0,
            seen: SeqNoSet::default(),
            overridden: 0,
            filtered: 0,
            from_seq_no,
            to_seq_no,
            required_full_range,
            returned: 0,
        }
    }

    /// Operations in the generations read, trimmed and repeated ones
    /// included.
    pub fn total_operations(&self) -> i32 {
        self.generations
            .iter()
            .fold(0i32, |sum, g| sum.saturating_add(g.total_operations()))
    }

    /// Operations read but not returned: trimmed, repeated, or outside the
    /// range.
    pub fn skipped_operations(&self) -> i32 {
        self.generations
            .iter()
            .fold(self.overridden.saturating_add(self.filtered), |sum, g| {
                sum.saturating_add(g.skipped_operations())
            })
    }

    /// The next operation, or `None` at the end.
    ///
    /// # Errors
    ///
    /// [`TranslogError::Corrupted`] or [`TranslogError::Truncated`] for a
    /// damaged generation; [`TranslogError::MissingHistory`] at the end when
    /// a full range was required and some sequence number in it was not
    /// found.
    // An iterator cannot return the error at its end without an extra call.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<Option<Operation>, TranslogError> {
        while let Some(op) = self.next_unfiltered()? {
            let seq = op.seq_no();
            if self.from_seq_no <= seq && seq <= self.to_seq_no {
                self.returned = self.returned.saturating_add(1);
                return Ok(Some(op));
            }
            self.filtered = self.filtered.saturating_add(1);
        }
        let wanted = self
            .to_seq_no
            .saturating_sub(self.from_seq_no)
            .saturating_add(1);
        if self.required_full_range && wanted != self.returned {
            return Err(TranslogError::MissingHistory {
                from_seq_no: self.from_seq_no,
                to_seq_no: self.to_seq_no,
            });
        }
        Ok(None)
    }

    /// `MultiSnapshot.next`.
    fn next_unfiltered(&mut self) -> Result<Option<Operation>, TranslogError> {
        while let Some(generation) = self.generations.get_mut(self.index) {
            while let Some(op) = generation.next_op()? {
                let seq = op.seq_no();
                if seq == UNASSIGNED_SEQ_NO || !self.seen.get_and_set(seq) {
                    return Ok(Some(op));
                }
                self.overridden = self.overridden.saturating_add(1);
            }
            self.index = self.index.saturating_add(1);
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Ported from MultiSnapshotTests.testTrackSeqNoSimpleRange and testTrackSeqNoDenseRanges.
    #[test]
    fn a_seq_no_is_seen_once_across_blocks_and_signs() {
        let mut set = SeqNoSet::default();
        for v in [0i64, 1, 1023, 1024, 5000, -3, i64::MAX, i64::MIN] {
            assert!(!set.get_and_set(v), "{v}");
            assert!(set.get_and_set(v), "{v}");
        }
        assert!(!set.get_and_set(2));
        let mut dense = SeqNoSet::default();
        for v in 0..3000 {
            assert!(!dense.get_and_set(v));
        }
        for v in 0..3000 {
            assert!(dense.get_and_set(v));
        }
    }
}
