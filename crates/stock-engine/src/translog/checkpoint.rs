//! `Checkpoint`: a generation's durable extent, written to `translog.ckp`
//! on every sync and copied to `translog-<gen>.ckp` when the generation is
//! rolled.

use super::codec::{
    FOOTER_LEN, check_footer, check_header, header_len, write_footer, write_header,
};
use super::error::TranslogError;
use crate::seqno::{NO_OPS_PERFORMED, UNASSIGNED_SEQ_NO};

const CODEC: &str = "ckp";
/// Big-endian fields, written before Lucene 9.
const VERSION_BIG_ENDIAN: u32 = 3;
/// Little-endian fields; the version written.
const VERSION_CURRENT: u32 = 4;
/// Seven longs and an int between header and footer.
const BODY_LEN: usize = 60;
/// `Checkpoint.V4_FILE_SIZE`: 88 bytes, under the 512 a sector writes
/// atomically.
pub const CHECKPOINT_FILE_SIZE: usize = header_len(CODEC) + BODY_LEN + FOOTER_LEN;

/// A generation's checkpoint. Every operation of the generation lies before
/// `offset` in its file; bytes past it were never synced and are not part of
/// the translog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Checkpoint {
    /// The end of the last synced operation in the generation's file.
    pub offset: i64,
    /// Operations before `offset`.
    pub num_ops: i32,
    /// The generation.
    pub generation: i64,
    /// The lowest sequence number in the generation, or
    /// [`NO_OPS_PERFORMED`] when it has none.
    pub min_seq_no: i64,
    /// The highest, likewise.
    pub max_seq_no: i64,
    /// The global checkpoint when it was written.
    pub global_checkpoint: i64,
    /// The lowest generation the translog still holds.
    pub min_translog_generation: i64,
    /// Operations above this sequence number are dropped on read;
    /// [`UNASSIGNED_SEQ_NO`] drops none.
    pub trimmed_above_seq_no: i64,
}

impl Checkpoint {
    /// `Checkpoint.emptyTranslogCheckpoint`: no operations, nothing trimmed.
    pub fn empty(
        offset: i64,
        generation: i64,
        global_checkpoint: i64,
        min_translog_generation: i64,
    ) -> Self {
        Self {
            offset,
            num_ops: 0,
            generation,
            min_seq_no: NO_OPS_PERFORMED,
            max_seq_no: NO_OPS_PERFORMED,
            global_checkpoint,
            min_translog_generation,
            trimmed_above_seq_no: UNASSIGNED_SEQ_NO,
        }
    }

    /// `maxEffectiveSeqNo`: the highest sequence number a read returns,
    /// after trimming.
    pub fn max_effective_seq_no(&self) -> i64 {
        if self.trimmed_above_seq_no == UNASSIGNED_SEQ_NO {
            self.max_seq_no
        } else {
            self.trimmed_above_seq_no.min(self.max_seq_no)
        }
    }

    /// `createCheckpointBytes`: the 88-byte file, version 4.
    pub fn encode(&self) -> Vec<u8> {
        // ALLOC: the fixed 88-byte file.
        let mut out = Vec::with_capacity(CHECKPOINT_FILE_SIZE);
        write_header(&mut out, CODEC, VERSION_CURRENT);
        out.extend_from_slice(&self.offset.to_le_bytes());
        out.extend_from_slice(&self.num_ops.to_le_bytes());
        for v in [
            self.generation,
            self.min_seq_no,
            self.max_seq_no,
            self.global_checkpoint,
            self.min_translog_generation,
            self.trimmed_above_seq_no,
        ] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        write_footer(&mut out);
        out
    }

    /// `Checkpoint.read`: checks the whole file's checksum first, then the
    /// header (version 3, big-endian, or 4, little-endian), then the fields.
    ///
    /// Stricter than Java, which only asserts them: a file not exactly
    /// [`CHECKPOINT_FILE_SIZE`] bytes, and fields that break the
    /// constructor's invariants, are refused.
    ///
    /// # Errors
    ///
    /// [`TranslogError::Corrupted`] for any of those.
    pub fn decode(file: &str, bytes: &[u8]) -> Result<Self, TranslogError> {
        check_footer(file, bytes)?;
        let version = check_header(file, bytes, CODEC, VERSION_BIG_ENDIAN, VERSION_CURRENT)?;
        if bytes.len() != CHECKPOINT_FILE_SIZE {
            return Err(TranslogError::corrupted(
                file,
                format!(
                    "checkpoint is {} bytes, not {CHECKPOINT_FILE_SIZE}",
                    bytes.len()
                ),
            ));
        }
        let body = bytes
            .get(header_len(CODEC)..header_len(CODEC).saturating_add(BODY_LEN))
            .unwrap_or_default();
        let little = version == VERSION_CURRENT;
        let long = |at: usize| -> i64 {
            let b: [u8; 8] = body
                .get(at..at.saturating_add(8))
                .and_then(|s| s.try_into().ok())
                .unwrap_or_default();
            if little {
                i64::from_le_bytes(b)
            } else {
                i64::from_be_bytes(b)
            }
        };
        let num: [u8; 4] = body
            .get(8..12)
            .and_then(|s| s.try_into().ok())
            .unwrap_or_default();
        let checkpoint = Self {
            offset: long(0),
            num_ops: if little {
                i32::from_le_bytes(num)
            } else {
                i32::from_be_bytes(num)
            },
            generation: long(12),
            min_seq_no: long(20),
            max_seq_no: long(28),
            global_checkpoint: long(36),
            min_translog_generation: long(44),
            trimmed_above_seq_no: long(52),
        };
        checkpoint.check(file)?;
        Ok(checkpoint)
    }

    /// The constructor's assertions, and a non-negative offset and count.
    fn check(&self, file: &str) -> Result<(), TranslogError> {
        let broken = if self.min_seq_no > self.max_seq_no {
            "min seq# above max seq#"
        } else if self.trimmed_above_seq_no > self.max_seq_no {
            "trimmed-above seq# above max seq#"
        } else if self.min_translog_generation > self.generation {
            "min translog generation above the generation"
        } else if self.offset < 0 || self.num_ops < 0 {
            "negative offset or operation count"
        } else {
            return Ok(());
        };
        Err(TranslogError::corrupted(file, broken))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Checkpoint {
        Checkpoint {
            offset: 2356,
            num_ops: 6,
            generation: 2,
            min_seq_no: 0,
            max_seq_no: 5,
            global_checkpoint: 3,
            min_translog_generation: 1,
            trimmed_above_seq_no: UNASSIGNED_SEQ_NO,
        }
    }

    #[test]
    fn encode_is_88_bytes_and_decodes_back() {
        let c = sample();
        let bytes = c.encode();
        assert_eq!(bytes.len(), 88);
        assert_eq!(Checkpoint::decode("f", &bytes).unwrap(), c);
    }

    #[test]
    fn version_3_reads_its_fields_big_endian() {
        let c = sample();
        let mut out = Vec::new();
        write_header(&mut out, CODEC, VERSION_BIG_ENDIAN);
        out.extend_from_slice(&c.offset.to_be_bytes());
        out.extend_from_slice(&c.num_ops.to_be_bytes());
        for v in [
            c.generation,
            c.min_seq_no,
            c.max_seq_no,
            c.global_checkpoint,
            c.min_translog_generation,
            c.trimmed_above_seq_no,
        ] {
            out.extend_from_slice(&v.to_be_bytes());
        }
        write_footer(&mut out);
        assert_eq!(Checkpoint::decode("f", &out).unwrap(), c);
    }

    #[test]
    fn every_flipped_bit_is_refused() {
        let bytes = sample().encode();
        for at in 0..bytes.len() {
            let mut bad = bytes.clone();
            bad[at] ^= 0x04;
            assert!(
                Checkpoint::decode("f", &bad).unwrap_err().is_corruption(),
                "flip at {at}"
            );
        }
    }

    #[test]
    fn a_wrong_length_or_broken_invariant_is_refused() {
        let mut long = Vec::new();
        write_header(&mut long, CODEC, VERSION_CURRENT);
        long.extend_from_slice(&[0; 61]);
        write_footer(&mut long);
        assert!(Checkpoint::decode("f", &long).is_err());
        for broken in [
            Checkpoint {
                min_seq_no: 6,
                ..sample()
            },
            Checkpoint {
                trimmed_above_seq_no: 9,
                ..sample()
            },
            Checkpoint {
                min_translog_generation: 3,
                ..sample()
            },
            Checkpoint {
                offset: -1,
                ..sample()
            },
            Checkpoint {
                num_ops: -1,
                ..sample()
            },
        ] {
            assert!(
                Checkpoint::decode("f", &broken.encode()).is_err(),
                "{broken:?}"
            );
        }
    }

    #[test]
    fn max_effective_seq_no_applies_the_trim() {
        assert_eq!(sample().max_effective_seq_no(), 5);
        assert_eq!(
            Checkpoint {
                trimmed_above_seq_no: 3,
                ..sample()
            }
            .max_effective_seq_no(),
            3
        );
        assert_eq!(
            Checkpoint::empty(59, 1, -1, 1).max_effective_seq_no(),
            NO_OPS_PERFORMED
        );
    }

    #[test]
    fn the_invariants_allow_their_bounds() {
        for edge in [
            Checkpoint {
                trimmed_above_seq_no: 5,
                ..sample()
            },
            Checkpoint {
                offset: 0,
                num_ops: 0,
                ..sample()
            },
        ] {
            assert_eq!(Checkpoint::decode("f", &edge.encode()).unwrap(), edge);
        }
    }
}
