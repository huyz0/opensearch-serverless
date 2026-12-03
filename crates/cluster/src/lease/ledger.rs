//! The cluster-wide count of death verdicts a minute (spec
//! `docs/specs/lease-heartbeat`, AC-4): one small register of the times of
//! the verdicts of the last minute, taken by compare-and-swap, so an observer
//! that loses the swap re-reads and sees the slot gone.
//!
//! A verdict costs one read and one swap of it, beside the four of
//! [`Membership::revoke_dead`], and a lost swap repeats both up to
//! [`ATTEMPTS`] times; an idle cluster never touches it. A slot is taken
//! before the revoke, so a verdict that then finds the node renewed or the
//! swap lost keeps its slot for the minute: that errs toward fewer revokes.

use oss_blob::SwapOutcome;
use oss_blob::register::ABSENT_GENERATION;
use oss_format::{
    FormatError, MAX_VERDICTS, MAX_WHO_BYTES, Verdict, decode_verdicts, encode_verdicts,
    verdicts_key,
};

use super::membership::Membership;
use crate::error::ClusterError;

/// How long a verdict holds its slot: the cap is a count a minute.
const WINDOW_MILLIS: u64 = 60_000;

/// The most times a lost swap is retried: past it the slot is not taken.
const ATTEMPTS: u32 = 3;

/// The bytes of a full register: a line is a time of at most 20 digits, a
/// space, a name and a newline.
const REGISTER_BYTES: usize = MAX_VERDICTS * (MAX_WHO_BYTES + 22);

impl Membership {
    /// Takes one of the `cap` verdict slots of the last minute from the
    /// cluster's register for a verdict about `who` (`node#ephemeral`): true
    /// when taken, or when `who` already holds one, so the several watchers
    /// of one dead node, and a retry after a lost answer, use one slot.
    /// False when the minute's `cap` are spent or the swap kept being lost
    /// to other observers.
    ///
    /// # Errors
    ///
    /// [`ClusterError::Blob`] or [`ClusterError::Format`] when the register
    /// cannot be read or written; the caller does not take the verdict.
    pub fn take_verdict_slot(&self, who: &str, cap: usize) -> Result<bool, ClusterError> {
        let key = verdicts_key(&self.base)?;
        // ALLOC: one register buffer a verdict, at most MAX_VERDICTS times.
        let mut buf = vec![0u8; REGISTER_BYTES];
        let now = u64::try_from(self.clock.now_millis()).unwrap_or(0);
        for _ in 0..ATTEMPTS {
            let (generation, mut times) = match self.store.read_register(&key, &mut buf)? {
                Some(read) => (
                    read.generation,
                    // A length past the buffer is a corrupt register, never an empty one.
                    decode_verdicts(buf.get(..read.len).ok_or(FormatError::Corrupt {
                        what: "verdict times",
                        reason: "longer than the register can be",
                    })?)?,
                ),
                None => (ABSENT_GENERATION, Vec::new()), // ALLOC: empty until a verdict.
            };
            // A time within a window of now holds a slot, on either side: a
            // node with a fast clock cannot hold slots for longer than a window.
            times.retain(|v| now.abs_diff(v.at) < WINDOW_MILLIS);
            if times.iter().any(|v| v.who == who) {
                return Ok(true);
            }
            if times.len() >= cap.min(MAX_VERDICTS) {
                return Ok(false);
            }
            // Oldest first, even when a peer's clock ran ahead of this one.
            let at = times.last().map_or(now, |last| now.max(last.at));
            times.push(Verdict {
                at,
                who: who.to_owned(), // ALLOC: one name a verdict, at most MAX_WHO_BYTES.
            });
            let len = encode_verdicts(&times, &mut buf)?;
            let value = buf.get(..len).unwrap_or_default();
            let outcome = if generation == ABSENT_GENERATION {
                self.store.create_register(&key, value)?
            } else {
                self.store.swap_register(&key, generation, value)?
            };
            if let SwapOutcome::Applied(_) = outcome {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
