//! The cluster-wide count of death verdicts a minute (spec
//! `docs/specs/lease-heartbeat`, AC-4): one small register of the times of
//! the verdicts of the last minute, taken by compare-and-swap, so an observer
//! that loses the swap re-reads and sees the slot gone.
//!
//! A verdict costs one read and one swap of it, beside the four of
//! [`Membership::revoke_dead`]; an idle cluster never touches it.

use oss_blob::SwapOutcome;
use oss_blob::register::ABSENT_GENERATION;
use oss_format::{MAX_VERDICTS, decode_verdicts, encode_verdicts, verdicts_key};

use super::membership::Membership;
use crate::error::ClusterError;

/// How long a verdict holds its slot: the cap is a count a minute.
const WINDOW_MILLIS: u64 = 60_000;

/// The most times a lost swap is retried: past it the slot is not taken.
const ATTEMPTS: u32 = 3;

/// The bytes of a full register: a time is at most 20 digits and a newline.
const REGISTER_BYTES: usize = MAX_VERDICTS * 21;

impl Membership {
    /// Takes one of the `cap` verdict slots of the last minute from the
    /// cluster's register: true when taken. False when the minute's `cap`
    /// are spent or the swap kept being lost to other observers.
    ///
    /// # Errors
    ///
    /// [`ClusterError::Blob`] or [`ClusterError::Format`] when the register
    /// cannot be read or written; the caller does not take the verdict.
    pub fn take_verdict_slot(&self, cap: usize) -> Result<bool, ClusterError> {
        let key = verdicts_key(&self.base)?;
        // ALLOC: one register buffer a verdict, at most MAX_VERDICTS times.
        let mut buf = vec![0u8; REGISTER_BYTES];
        let now = u64::try_from(self.clock.now_millis()).unwrap_or(0);
        for _ in 0..ATTEMPTS {
            let (generation, mut times) = match self.store.read_register(&key, &mut buf)? {
                Some(read) => (
                    read.generation,
                    decode_verdicts(buf.get(..read.len).unwrap_or_default())?,
                ),
                None => (ABSENT_GENERATION, Vec::new()), // ALLOC: empty until a verdict.
            };
            times.retain(|t| now.saturating_sub(*t) < WINDOW_MILLIS);
            if times.len() >= cap.min(MAX_VERDICTS) {
                return Ok(false);
            }
            times.push(now); // ALLOC: one time a verdict, at most MAX_VERDICTS.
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
