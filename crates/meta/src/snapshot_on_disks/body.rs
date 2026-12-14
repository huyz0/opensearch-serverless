//! The PUT body of one compact blob put together for a snapshot: the header
//! encoded from the files it names, then each file read in order from its
//! range of the writer's blob on the nodes that hold it, each file's Lucene
//! footer checked as its bytes pass. No node holds the blob whole: holders
//! keep its files' ranges.

use oss_blob::copy::{RangeSource, RunCheck};
use oss_blob::{BlobError, BlobResult, ByteRange, ChunkSource};

use super::OnDisksBlob;

/// A blob's bytes, pulled a buffer at a time.
pub(super) struct BlobBody<'a> {
    blob: &'a OnDisksBlob,
    source: &'a dyn RangeSource,
    /// The buffer a source read streams through.
    scratch: &'a mut [u8],
    /// The next byte of the blob to hand over.
    at: u64,
    check: RunCheck<'a>,
}

impl<'a> BlobBody<'a> {
    /// The body of `blob`, its files read from `source` through `scratch`.
    ///
    /// # Errors
    ///
    /// [`BlobError::Corrupt`] for a file shorter than a Lucene footer;
    /// [`BlobError::InvalidArgument`] when the lengths do not add up.
    pub(super) fn new(
        blob: &'a OnDisksBlob,
        source: &'a dyn RangeSource,
        scratch: &'a mut [u8],
    ) -> BlobResult<Self> {
        Ok(Self {
            check: RunCheck::new(blob.lengths(), blob.run_len())?,
            blob,
            source,
            scratch,
            at: 0,
        })
    }
}

impl ChunkSource for BlobBody<'_> {
    fn len(&self) -> u64 {
        self.blob.len()
    }

    fn fill(&mut self, buf: &mut [u8]) -> BlobResult<usize> {
        let header = self.blob.header();
        let header_len = self.blob.header_len();
        if self.at < header_len {
            let from = usize::try_from(self.at).unwrap_or(usize::MAX);
            let rest = header.get(from..).unwrap_or_default();
            let n = rest.len().min(buf.len());
            if let (Some(to), Some(part)) = (buf.get_mut(..n), rest.get(..n)) {
                to.copy_from_slice(part);
            }
            self.at = self.at.saturating_add(u64::try_from(n).unwrap_or(0));
            return Ok(n);
        }
        // The file the next byte lies in: its offset in the writer's blob
        // and the bytes of it still to send.
        let mut run_at = self.at.saturating_sub(header_len);
        let mut from = None;
        for (offset, length) in self.blob.ranges() {
            if run_at < length {
                from = Some((offset.saturating_add(run_at), length.saturating_sub(run_at)));
                break;
            }
            run_at = run_at.saturating_sub(length);
        }
        let Some((start, left)) = from else {
            return Ok(0);
        };
        let want = usize::try_from(left).map_or(buf.len(), |l| l.min(buf.len()));
        if want == 0 {
            return Ok(0);
        }
        let mut filled = 0_usize;
        let check = &mut self.check;
        let mut sink = |chunk: &[u8]| -> BlobResult<()> {
            let end = filled.saturating_add(chunk.len());
            let to = buf
                .get_mut(filled..end)
                .ok_or(BlobError::Corrupt("a holder sent more than asked"))?;
            to.copy_from_slice(chunk);
            check.feed(chunk)?;
            filled = end;
            Ok(())
        };
        let range = ByteRange::From {
            start,
            len: u64::try_from(want).unwrap_or(u64::MAX),
        };
        self.source
            .get_range(self.blob.source(), range, self.scratch, &mut sink)?;
        if filled != want {
            return Err(BlobError::Corrupt("a holder sent less than asked"));
        }
        self.at = self.at.saturating_add(u64::try_from(want).unwrap_or(0));
        Ok(want)
    }

    fn rewind(&mut self) -> BlobResult<()> {
        self.check = RunCheck::new(self.blob.lengths(), self.blob.run_len())?;
        self.at = 0;
        Ok(())
    }
}
