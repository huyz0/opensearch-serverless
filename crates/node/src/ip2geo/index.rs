//! The index of a table: which records can hold an address.

// ARITH: positions are below the record count (at most u32::MAX) and widths
// are at most 2 * 16 + 65,535 bytes, so no product reaches u64 or usize.
#![allow(clippy::arithmetic_side_effects)]

use super::{BUCKETS, Family, Layout, TableError};

const MAGIC: &[u8; 4] = b"IP2G";
const VERSION: u8 = 1;
const HEADER: usize = 16;
/// Bytes of a serialized index: the header and one offset per prefix, and the end.
pub(super) const INDEX_BYTES: usize = HEADER + (BUCKETS + 1) * 4;

/// A run of records, `first..first + len`, by position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    /// Position of the first record.
    pub first: u64,
    /// Number of records.
    pub len: u64,
}

impl Span {
    /// The byte range of the span in the records blob: offset and length.
    pub fn bytes(&self, layout: &Layout) -> (u64, u64) {
        let width = layout.record_len() as u64;
        (
            self.first.saturating_mul(width),
            self.len.saturating_mul(width),
        )
    }
}

/// A table's index, read and checked.
#[derive(Debug)]
pub struct Index {
    layout: Layout,
    count: u64,
    /// Records that start before each prefix, and the count at the end.
    before: Vec<u32>,
}

impl Index {
    pub(super) fn encode(layout: Layout, count: u64, starts: &[u32]) -> Vec<u8> {
        // ALLOC: the serialized index, INDEX_BYTES.
        let mut out = Vec::with_capacity(INDEX_BYTES);
        out.extend_from_slice(MAGIC);
        out.push(VERSION);
        out.push(layout.family.tag());
        out.extend_from_slice(
            &u16::try_from(layout.payload)
                .unwrap_or(u16::MAX)
                .to_le_bytes(),
        );
        out.extend_from_slice(&count.to_le_bytes());
        let mut running = 0u32;
        for n in starts {
            out.extend_from_slice(&running.to_le_bytes());
            running = running.saturating_add(*n);
        }
        out.extend_from_slice(&running.to_le_bytes());
        out
    }

    /// Reads a serialized index.
    ///
    /// # Errors
    ///
    /// Bytes of the wrong length, magic or version, or offsets that go
    /// backwards or past the record count.
    pub fn parse(bytes: &[u8]) -> Result<Self, TableError> {
        // ALLOC: error path; one message.
        let corrupt = |why: &str| TableError::Corrupt(why.to_owned());
        if bytes.len() != INDEX_BYTES {
            return Err(corrupt("the index is not the expected length"));
        }
        if bytes.get(..4) != Some(MAGIC.as_slice()) || bytes.get(4) != Some(&VERSION) {
            return Err(corrupt("the index has the wrong magic or version"));
        }
        let family = bytes
            .get(5)
            .and_then(|t| Family::from_tag(*t))
            .ok_or_else(|| corrupt("the index names no address family"))?;
        let payload = usize::from(u16::from_le_bytes([bytes[6], bytes[7]]));
        let mut raw = [0u8; 8];
        raw.copy_from_slice(&bytes[8..16]);
        let count = u64::from_le_bytes(raw);
        // ALLOC: the offsets, 65,537 u32s, held for the index's life.
        let before: Vec<u32> = bytes[HEADER..]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
            // ALLOC: the offsets, 65,537 u32s, held for the index's life.
            .collect();
        if before.windows(2).any(|w| w[0] > w[1]) {
            return Err(corrupt("the index offsets go backwards"));
        }
        if before.last().map(|n| u64::from(*n)) != Some(count) {
            return Err(corrupt("the index does not end at the record count"));
        }
        Ok(Self {
            layout: Layout { family, payload },
            count,
            before,
        })
    }

    /// The layout of the table's records.
    pub fn layout(&self) -> Layout {
        self.layout
    }

    /// The number of records.
    pub fn count(&self) -> u64 {
        self.count
    }

    /// The records that can hold `addr`: the last one starting before its
    /// prefix, and every one starting in it.
    pub fn span(&self, addr: u128) -> Span {
        let bucket = self.layout.family.bucket(addr);
        let at = |i: usize| u64::from(self.before.get(i).copied().unwrap_or(0));
        let end = at(bucket.saturating_add(1));
        let first = at(bucket).saturating_sub(1).min(end);
        Span {
            first,
            len: end.saturating_sub(first),
        }
    }

    /// The payload of the range holding `addr`, from `records`, the bytes of
    /// `span` exactly; none when no range holds it.
    ///
    /// # Errors
    ///
    /// `records` is not as long as the span says.
    pub fn find<'a>(
        &self,
        addr: u128,
        span: Span,
        records: &'a [u8],
    ) -> Result<Option<&'a [u8]>, TableError> {
        let width = self.layout.record_len();
        let (_, want) = span.bytes(&self.layout);
        if records.len() as u64 != want {
            return Err(TableError::Corrupt(
                "the records are not the span's length".into(),
            ));
        }
        let addr_len = self.layout.family.addr_len();
        let read = |bytes: &[u8]| {
            bytes
                .iter()
                .fold(0u128, |acc, b| (acc << 8) | u128::from(*b))
        };
        // The last record whose start is at or before `addr`.
        let (mut lo, mut hi) = (0usize, records.len() / width);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let record = &records[mid * width..(mid + 1) * width];
            if read(&record[..addr_len]) <= addr {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let Some(found) = lo.checked_sub(1) else {
            return Ok(None);
        };
        let record = &records[found * width..(found + 1) * width];
        let end = read(&record[addr_len..addr_len * 2]);
        Ok((addr <= end).then(|| &record[addr_len * 2..]))
    }
}
