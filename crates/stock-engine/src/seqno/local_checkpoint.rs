//! `LocalCheckpointTracker`: hands out sequence numbers and tracks the
//! highest one below which every operation was processed, and persisted.
//!
//! Java guards it with `synchronized` and lets a caller wait for the
//! processed checkpoint; here it takes `&mut self`, so the caller owns the
//! lock, and waiting is the caller's loop over [`LocalCheckpointTracker::processed_checkpoint`].

use std::collections::HashMap;

use super::counted_bit_set::{BIT_SET_SIZE, CountedBitSet};
use super::numbers::NO_OPS_PERFORMED;

/// `SeqNoStats`: the numbers a shard reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeqNoStats {
    /// The highest sequence number issued or seen.
    pub max_seq_no: i64,
    /// The persisted local checkpoint.
    pub local_checkpoint: i64,
    /// The global checkpoint the caller passed.
    pub global_checkpoint: i64,
}

/// One checkpoint and the marks above it.
#[derive(Debug, Clone)]
struct Marks {
    checkpoint: i64,
    /// Bit sets by `seq_no / 1024`, for sequence numbers above the
    /// checkpoint; one is dropped once the checkpoint passes it.
    above: HashMap<i64, CountedBitSet>,
}

impl Marks {
    fn new(checkpoint: i64) -> Self {
        Self {
            checkpoint,
            above: HashMap::new(),
        }
    }

    /// `markSeqNo`; `seq_no` is at most `max`, the highest one issued.
    fn mark(&mut self, seq_no: i64, max: i64) {
        if seq_no <= self.checkpoint {
            return;
        }
        let (key, offset) = split(seq_no);
        // ALLOC: one 128-byte set per 1,024 sequence numbers in flight above
        // the checkpoint, dropped as it passes them.
        self.above
            .entry(key)
            .or_insert_with(CountedBitSet::new)
            .set(offset);
        if Some(seq_no) == self.checkpoint.checked_add(1) {
            self.advance(max);
        }
    }

    /// `updateCheckpoint`: moves past every consecutive mark, never past
    /// `max`, the highest sequence number issued.
    fn advance(&mut self, max: i64) {
        while let Some(next) = self.checkpoint.checked_add(1).filter(|n| *n <= max) {
            let (key, offset) = split(next);
            if !self.above.get(&key).is_some_and(|set| set.get(offset)) {
                break;
            }
            self.checkpoint = next;
            if offset == BIT_SET_SIZE - 1 {
                self.above.remove(&key);
            }
        }
    }

    fn has(&self, seq_no: i64) -> bool {
        if seq_no <= self.checkpoint {
            return true;
        }
        let (key, offset) = split(seq_no);
        self.above.get(&key).is_some_and(|set| set.get(offset))
    }
}

/// The bit set and the bit of a non-negative `seq_no`.
fn split(seq_no: i64) -> (i64, usize) {
    let size = i64::try_from(BIT_SET_SIZE).unwrap_or(i64::MAX);
    let offset = usize::try_from(seq_no.rem_euclid(size)).unwrap_or(0);
    (seq_no.div_euclid(size), offset)
}

/// A shard's local checkpoints.
#[derive(Debug, Clone)]
pub struct LocalCheckpointTracker {
    processed: Marks,
    persisted: Marks,
    next_seq_no: i64,
}

impl LocalCheckpointTracker {
    /// A tracker whose operations up to `local_checkpoint` are processed
    /// and persisted, and whose highest sequence number is `max_seq_no`.
    ///
    /// # Errors
    ///
    /// Either is below [`NO_OPS_PERFORMED`], as Java refuses.
    pub fn new(max_seq_no: i64, local_checkpoint: i64) -> Result<Self, String> {
        if local_checkpoint < NO_OPS_PERFORMED {
            return Err(format!(
                "local checkpoint must be non-negative or [{NO_OPS_PERFORMED}] but was [{local_checkpoint}]"
            ));
        }
        if max_seq_no < NO_OPS_PERFORMED {
            return Err(format!(
                "max seq. no. must be non-negative or [{NO_OPS_PERFORMED}] but was [{max_seq_no}]"
            ));
        }
        Ok(Self {
            processed: Marks::new(local_checkpoint),
            persisted: Marks::new(local_checkpoint),
            next_seq_no: max_seq_no.saturating_add(1),
        })
    }

    /// `generateSeqNo`: the next sequence number.
    pub fn generate_seq_no(&mut self) -> i64 {
        let seq_no = self.next_seq_no;
        self.next_seq_no = seq_no.saturating_add(1);
        seq_no
    }

    /// `advanceMaxSeqNo`: the next generated number is above `seq_no`.
    pub fn advance_max_seq_no(&mut self, seq_no: i64) {
        self.next_seq_no = self.next_seq_no.max(seq_no.saturating_add(1));
    }

    /// `markSeqNoAsProcessed`.
    pub fn mark_seq_no_as_processed(&mut self, seq_no: i64) {
        self.advance_max_seq_no(seq_no);
        self.processed.mark(seq_no, self.max_seq_no());
    }

    /// `markSeqNoAsPersisted`.
    pub fn mark_seq_no_as_persisted(&mut self, seq_no: i64) {
        self.advance_max_seq_no(seq_no);
        self.persisted.mark(seq_no, self.max_seq_no());
    }

    /// `fastForwardProcessedSeqNo`: every operation up to `seq_no` counts as
    /// processed, as a replica does on an operation-less file copy. Marks
    /// above it are kept, as in Java, and counted from the next mark on; bit
    /// sets wholly below it stay until the tracker is dropped, as in Java.
    pub fn fast_forward_processed_seq_no(&mut self, seq_no: i64) {
        self.advance_max_seq_no(seq_no);
        self.processed.checkpoint = self.processed.checkpoint.max(seq_no);
    }

    /// `getProcessedCheckpoint`.
    pub fn processed_checkpoint(&self) -> i64 {
        self.processed.checkpoint
    }

    /// `getPersistedCheckpoint`.
    pub fn persisted_checkpoint(&self) -> i64 {
        self.persisted.checkpoint
    }

    /// `getMaxSeqNo`.
    pub fn max_seq_no(&self) -> i64 {
        self.next_seq_no.saturating_sub(1)
    }

    /// `getStats`.
    pub fn stats(&self, global_checkpoint: i64) -> SeqNoStats {
        SeqNoStats {
            max_seq_no: self.max_seq_no(),
            local_checkpoint: self.persisted_checkpoint(),
            global_checkpoint,
        }
    }

    /// `hasProcessed`: whether the operation with this (non-negative)
    /// sequence number was processed; never one above the max seq#, even
    /// below a local checkpoint that was given higher than it.
    pub fn has_processed(&self, seq_no: i64) -> bool {
        seq_no < self.next_seq_no && self.processed.has(seq_no)
    }
}

#[cfg(test)]
#[path = "local_checkpoint_tests.rs"]
mod tests;
