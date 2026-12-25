//! The sketch-backed metric results: `cardinality` (HyperLogLog++),
//! `percentiles`, `percentile_ranks` and `median_absolute_deviation`
//! (t-digest).
//!
//! Ported from `InternalCardinality`, `AbstractHyperLogLogPlusPlus.readFrom`
//! and `writeTo`, `AbstractInternalTDigestPercentiles`, `TDigestState.read`
//! and `write`, and `InternalMedianAbsoluteDeviation` at 3.10.0. Since
//! 3.4.0 a t-digest travels as its library's own bytes behind a length;
//! they are kept as bytes here, and the reader that merges them parses them.
//! The older centroid form, written to a peer before 3.4.0, is out of
//! scope: the transport speaks 3.10.0 only.

use oss_transport::stream::{Input, Output};

use super::wire::{read_double, read_doubles, write_double, write_doubles};
use crate::search::wire::preallocated;
use crate::{DocValueFormat, Error};

/// The least and greatest HyperLogLog++ precision stock builds
/// (`AbstractHyperLogLog`'s threshold tables).
const PRECISIONS: std::ops::RangeInclusive<i32> = 4..=18;

/// `cardinality`: a format and, when any value was seen, the sketch.
#[derive(Debug, Clone, PartialEq)]
pub struct Cardinality {
    /// How the value renders.
    pub format: DocValueFormat,
    /// The sketch of bucket 0, absent when nothing was collected.
    pub counts: Option<HyperLogLog>,
}

/// One HyperLogLog++ sketch as `writeTo(0, out)` writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HyperLogLog {
    /// Linear counting: the precision and the encoded hashes, in the order
    /// written.
    Linear {
        /// The precision, 4 to 18.
        precision: i32,
        /// The encoded hashes.
        hashes: Vec<i32>,
    },
    /// HyperLogLog: the precision and one run length a register, `1 <<
    /// precision` of them.
    Registers {
        /// The precision, 4 to 18.
        precision: i32,
        /// The registers' run lengths.
        run_lens: Vec<u8>,
    },
}

impl Cardinality {
    pub(super) fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let format = DocValueFormat::read(input)?;
        let counts = if input.bool("a cardinality result")? {
            Some(HyperLogLog::read(input)?)
        } else {
            None
        };
        Ok(Self { format, counts })
    }

    pub(super) fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.format.write(out)?;
        out.bool(self.counts.is_some())?;
        if let Some(counts) = &self.counts {
            counts.write(out)?;
        }
        Ok(())
    }
}

impl HyperLogLog {
    fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let what = "a cardinality sketch";
        let precision = input.vint(what)?;
        if !PRECISIONS.contains(&precision) {
            return Err(Error::malformed(what, "a precision outside 4 to 18"));
        }
        // `LINEAR_COUNTING` is false, `HYPERLOGLOG` true.
        if input.bool(what)? {
            // ALLOC: the precision is at most 18, so at most 256 KiB of registers, and `take` checks them against the bytes left.
            let run_lens = input.take(1 << precision, what)?.to_vec();
            Ok(Self::Registers {
                precision,
                run_lens,
            })
        } else {
            let size = input.vlong(what)?;
            let size = usize::try_from(size)
                .map_err(|_| Error::malformed(what, "a hash count is not negative"))?;
            if size.saturating_mul(4) > input.remaining() {
                return Err(oss_transport::WireError::Truncated { what }.into());
            }
            // ALLOC: each hash takes 4 bytes; the count is checked against the bytes left; at most 16 are reserved up front (`preallocated`).
            let mut hashes = preallocated(size);
            for _ in 0..size {
                hashes.push(input.int(what)?);
            }
            Ok(Self::Linear { precision, hashes })
        }
    }

    fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        let what = "a cardinality sketch";
        match self {
            Self::Linear { precision, hashes } => {
                if !PRECISIONS.contains(precision) {
                    return Err(Error::malformed(what, "a precision outside 4 to 18"));
                }
                let size = i64::try_from(hashes.len())
                    .map_err(|_| Error::malformed(what, "too many hashes"))?;
                out.vint(*precision)?;
                out.bool(false)?;
                out.vlong(size)?;
                for h in hashes {
                    out.int(*h)?;
                }
            }
            Self::Registers {
                precision,
                run_lens,
            } => {
                if !PRECISIONS.contains(precision) || run_lens.len() != 1 << precision {
                    return Err(Error::malformed(
                        what,
                        "registers do not match the precision",
                    ));
                }
                out.vint(*precision)?;
                out.bool(true)?;
                out.bytes(run_lens)?;
            }
        }
        Ok(())
    }
}

/// Reads `TDigestState.read` at 3.10.0: a length, then the digest's bytes.
fn read_digest(input: &mut Input<'_>, what: &'static str) -> Result<Vec<u8>, Error> {
    let len = input.count(1, what)?;
    // ALLOC: the digest's length is checked against the bytes left.
    Ok(input.take(len, what)?.to_vec())
}

fn write_digest(out: &mut Output<'_>, digest: &[u8]) -> Result<(), Error> {
    out.count(digest.len())?;
    out.bytes(digest)?;
    Ok(())
}

/// `tdigest_percentiles` or `tdigest_percentile_ranks`: the requested
/// percents (or values), the digest and `keyed`.
#[derive(Debug, Clone, PartialEq)]
pub struct Percentiles {
    /// How the values render.
    pub format: DocValueFormat,
    /// The requested percents, or for ranks the requested values.
    pub keys: Vec<f64>,
    /// The t-digest's own bytes (`MergingDigest.asBytes`).
    pub digest: Vec<u8>,
    /// Whether the response is keyed.
    pub keyed: bool,
}

impl Percentiles {
    pub(super) fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let what = "a percentiles result";
        Ok(Self {
            format: DocValueFormat::read(input)?,
            keys: read_doubles(input, what)?,
            digest: read_digest(input, what)?,
            keyed: input.bool(what)?,
        })
    }

    pub(super) fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.format.write(out)?;
        write_doubles(out, &self.keys)?;
        write_digest(out, &self.digest)?;
        out.bool(self.keyed)?;
        Ok(())
    }
}

/// `median_absolute_deviation`: the values' digest and the deviation.
#[derive(Debug, Clone, PartialEq)]
pub struct MedianAbsoluteDeviation {
    /// How the value renders.
    pub format: DocValueFormat,
    /// The t-digest's own bytes.
    pub digest: Vec<u8>,
    /// The deviation computed from it.
    pub value: f64,
}

impl MedianAbsoluteDeviation {
    pub(super) fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let what = "a median absolute deviation result";
        Ok(Self {
            format: DocValueFormat::read(input)?,
            digest: read_digest(input, what)?,
            value: read_double(input, what)?,
        })
    }

    pub(super) fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.format.write(out)?;
        write_digest(out, &self.digest)?;
        write_double(out, self.value)
    }
}
