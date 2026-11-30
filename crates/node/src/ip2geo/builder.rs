//! Builds a table from ranges in order, streaming the records out in chunks.

use super::index::Index;
use super::{BUCKETS, Layout, TableError};

/// Records are handed to the sink once this many bytes are held.
const CHUNK: usize = 1 << 20;

/// Builds one table. Memory held is one chunk of records and the 64 Ki
/// bucket counts, whatever the number of ranges.
pub struct TableBuilder {
    layout: Layout,
    starts: Vec<u32>,
    count: u64,
    last_end: Option<u128>,
    chunk: Vec<u8>,
}

impl TableBuilder {
    /// A builder for records of `layout`.
    pub fn new(layout: Layout) -> Self {
        Self {
            layout,
            // ALLOC: one count per 16-bit prefix, 256 KiB.
            starts: vec![0; BUCKETS],
            count: 0,
            last_end: None,
            // ALLOC: one chunk of records, at most CHUNK plus one record.
            chunk: Vec::new(),
        }
    }

    /// Adds the next range, `start..=end`, to the table. Ranges must come in
    /// increasing order without overlap. Full chunks go to `sink`.
    ///
    /// # Errors
    ///
    /// A range that is out of order, overlaps, ends before it starts or is
    /// outside the family, a payload of the wrong width, or too many ranges.
    pub fn push(
        &mut self,
        start: u128,
        end: u128,
        payload: &[u8],
        sink: &mut dyn FnMut(&[u8]),
    ) -> Result<(), TableError> {
        let family = self.layout.family;
        if start > end {
            return Err(TableError::Range("a range ends before it starts".into()));
        }
        if end > family.max() {
            return Err(TableError::Range("an address is outside the family".into()));
        }
        if self.last_end.is_some_and(|last| start <= last) {
            return Err(TableError::Range(
                "a range starts at or before the end of the one before".into(),
            ));
        }
        if payload.len() != self.layout.payload {
            return Err(TableError::Payload {
                expected: self.layout.payload,
                got: payload.len(),
            });
        }
        let slot = self
            .starts
            .get_mut(family.bucket(start))
            .ok_or_else(|| TableError::Corrupt("a prefix is out of range".into()))?;
        *slot = slot.checked_add(1).ok_or(TableError::TooMany)?;
        self.count = self.count.checked_add(1).ok_or(TableError::TooMany)?;
        if self.count > u64::from(u32::MAX) {
            return Err(TableError::TooMany);
        }
        let width = family.addr_len();
        for addr in [start, end] {
            let bytes = addr.to_be_bytes();
            let from = bytes.len().saturating_sub(width);
            self.chunk
                .extend_from_slice(bytes.get(from..).unwrap_or(&[]));
        }
        self.chunk.extend_from_slice(payload);
        self.last_end = Some(end);
        if self.chunk.len() >= CHUNK {
            sink(&self.chunk);
            self.chunk.clear();
        }
        Ok(())
    }

    /// Hands the last records to `sink` and returns the table's index, its
    /// serialized bytes.
    pub fn finish(self, sink: &mut dyn FnMut(&[u8])) -> Vec<u8> {
        if !self.chunk.is_empty() {
            sink(&self.chunk);
        }
        Index::encode(self.layout, self.count, &self.starts)
    }
}
