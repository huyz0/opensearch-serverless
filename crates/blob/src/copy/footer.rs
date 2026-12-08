//! The check of a run of back-to-back Lucene files as its bytes stream
//! past: each file's footer names the CRC32 of its own bytes, so a copy
//! from any source is checked with no format change
//! (docs/specs/ebs-extent-checksums).
//!
//! A Lucene file ends in a 16-byte footer: the magic `0xC02893E8`, the
//! algorithm id 0, then the CRC32 of every byte before the checksum field,
//! as a big-endian long whose upper 32 bits are 0.

use crate::error::{BlobError, BlobResult};

/// The bytes of a Lucene footer.
const FOOTER: u64 = 16;
/// The bytes of the footer's checksum.
const CHECKSUM: u64 = 8;
/// The footer's magic.
const MAGIC: [u8; 4] = [0xC0, 0x28, 0x93, 0xE8];

/// A running check of the files that make up one run, in order.
pub(super) struct RunCheck<'a> {
    files: &'a [u64],
    /// The file being fed and how many of its bytes were fed.
    at: usize,
    seen: u64,
    crc: crc32fast::Hasher,
    tail: [u8; 16],
}

impl<'a> RunCheck<'a> {
    /// A check of a run made of files of these lengths, `len` bytes in
    /// all. A zero-length file has nothing to check.
    ///
    /// # Errors
    ///
    /// [`BlobError::InvalidArgument`] when the lengths do not add up to
    /// `len`; [`BlobError::Corrupt`] for a file shorter than a footer.
    pub(super) fn new(files: &'a [u64], len: u64) -> BlobResult<Self> {
        let total = files
            .iter()
            .try_fold(0_u64, |sum, file| sum.checked_add(*file));
        if total != Some(len) {
            return Err(BlobError::InvalidArgument(
                "a run's file lengths differ from its length",
            ));
        }
        if files.iter().any(|file| (1..FOOTER).contains(file)) {
            return Err(BlobError::Corrupt("a file shorter than a Lucene footer"));
        }
        let mut check = Self {
            files,
            at: 0,
            seen: 0,
            crc: crc32fast::Hasher::new(),
            tail: [0; 16],
        };
        check.skip_empty();
        Ok(check)
    }

    /// Moves past zero-length files.
    fn skip_empty(&mut self) {
        while self.files.get(self.at) == Some(&0) {
            self.at = self.at.saturating_add(1);
        }
    }

    /// Feeds the next bytes of the run.
    ///
    /// # Errors
    ///
    /// [`BlobError::Corrupt`] once a file's footer does not match its
    /// bytes, or for bytes past the run's end.
    pub(super) fn feed(&mut self, mut chunk: &[u8]) -> BlobResult<()> {
        while !chunk.is_empty() {
            let Some(&len) = self.files.get(self.at) else {
                return Err(BlobError::Corrupt("bytes past the run's end"));
            };
            let left = len.saturating_sub(self.seen);
            let take = usize::try_from(left).map_or(chunk.len(), |l| l.min(chunk.len()));
            let (part, rest) = chunk.split_at(take);
            self.feed_file(len, part);
            chunk = rest;
            if self.seen == len {
                self.finish_file()?;
            }
        }
        Ok(())
    }

    /// Feeds bytes of the current file, of `len` bytes, all within it.
    fn feed_file(&mut self, len: u64, part: &[u8]) {
        let summed = len.saturating_sub(CHECKSUM);
        let footer_at = len.saturating_sub(FOOTER);
        let start = self.seen;
        let end = start.saturating_add(part.len() as u64);
        if start < summed {
            let upto = usize::try_from(summed.min(end).saturating_sub(start)).unwrap_or(part.len());
            self.crc.update(part.get(..upto).unwrap_or(part));
        }
        if end > footer_at {
            let from = footer_at.max(start);
            let skip = usize::try_from(from.saturating_sub(start)).unwrap_or(0);
            let into = usize::try_from(from.saturating_sub(footer_at)).unwrap_or(0);
            for (i, byte) in part.iter().skip(skip).enumerate() {
                if let Some(slot) = self.tail.get_mut(into.saturating_add(i)) {
                    *slot = *byte;
                }
            }
        }
        self.seen = end;
    }

    /// Checks the footer of the file just fed in full, then moves on.
    fn finish_file(&mut self) -> BlobResult<()> {
        let crc = std::mem::replace(&mut self.crc, crc32fast::Hasher::new()).finalize();
        let tail = self.tail;
        self.tail = [0; 16];
        self.seen = 0;
        self.at = self.at.saturating_add(1);
        self.skip_empty();
        let [
            m0,
            m1,
            m2,
            m3,
            a0,
            a1,
            a2,
            a3,
            c0,
            c1,
            c2,
            c3,
            c4,
            c5,
            c6,
            c7,
        ] = tail;
        if [m0, m1, m2, m3] != MAGIC {
            return Err(BlobError::Corrupt("no Lucene footer magic"));
        }
        if u32::from_be_bytes([a0, a1, a2, a3]) != 0 {
            return Err(BlobError::Corrupt("an unknown footer checksum algorithm"));
        }
        let listed = u64::from_be_bytes([c0, c1, c2, c3, c4, c5, c6, c7]);
        if listed != u64::from(crc) {
            return Err(BlobError::Corrupt(
                "a file's bytes differ from its checksum",
            ));
        }
        Ok(())
    }

    /// Ends the check once every byte was fed.
    ///
    /// # Errors
    ///
    /// [`BlobError::Corrupt`] when bytes of the run were never fed.
    pub(super) fn finish(&self) -> BlobResult<()> {
        if self.at < self.files.len() {
            return Err(BlobError::Corrupt("a run cut short"));
        }
        Ok(())
    }
}

/// A Lucene-shaped file of `body` with its footer, for tests here and in
/// the crates above.
#[cfg(any(test, feature = "emulator"))]
#[must_use]
pub fn lucene_file(body: &[u8]) -> Vec<u8> {
    // ALLOC: a test file.
    let mut file = body.to_vec();
    file.extend_from_slice(&MAGIC);
    file.extend_from_slice(&0_u32.to_be_bytes());
    let crc = crc32fast::hash(&file);
    file.extend_from_slice(&u64::from(crc).to_be_bytes());
    file
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(files: &[&[u8]], chunk: usize) -> BlobResult<()> {
        let lens: Vec<u64> = files.iter().map(|f| f.len() as u64).collect();
        let run: Vec<u8> = files.concat();
        let mut check = RunCheck::new(&lens, run.len() as u64)?;
        for part in run.chunks(chunk.max(1)) {
            check.feed(part)?;
        }
        check.finish()
    }

    #[test]
    fn a_run_of_whole_files_passes_whatever_the_chunks() {
        let a = lucene_file(b"first file");
        let b = lucene_file(&[7_u8; 1000]);
        let c = lucene_file(b"");
        for chunk in [1, 3, 15, 16, 17, 64, 4096] {
            assert_eq!(check(&[&a, &b, &c], chunk), Ok(()), "chunk {chunk}");
            assert_eq!(check(&[&a, &[], &b], chunk), Ok(()), "empty between");
        }
        assert_eq!(check(&[], 1), Ok(()));
    }

    #[test]
    fn any_byte_flipped_in_any_file_fails() {
        let a = lucene_file(b"first file");
        let b = lucene_file(&[7_u8; 100]);
        let c = lucene_file(b"third");
        let mut run = [a.clone(), b.clone(), c.clone()].concat();
        let lens = [a.len() as u64, b.len() as u64, c.len() as u64];
        for i in 0..run.len() {
            run[i] ^= 0x01;
            let mut check = RunCheck::new(&lens, run.len() as u64).expect("lengths");
            let fed = run.chunks(7).try_for_each(|p| check.feed(p));
            assert!(
                matches!(
                    fed.and_then(|()| check.finish()),
                    Err(BlobError::Corrupt(_))
                ),
                "byte {i} flipped passed"
            );
            run[i] ^= 0x01;
        }
    }

    // docs/specs/ebs-extent-checksums AC-9: a measurement, run by hand in
    // release (`cargo test --release -p oss-blob --lib footer -- --ignored
    // --nocapture`). Provisional.
    #[test]
    #[ignore = "measurement, run by hand"]
    fn the_check_costs_little_beside_the_copy_pace() {
        let file = lucene_file(&vec![0x5a_u8; 64 << 20]);
        let lens = [file.len() as u64; 4];
        let started = std::time::Instant::now();
        let mut check = RunCheck::new(&lens, file.len() as u64 * 4).expect("lengths");
        for _ in 0..4 {
            for part in file.chunks(64 << 10) {
                check.feed(part).expect("whole");
            }
        }
        check.finish().expect("done");
        let mib = (file.len() * 4) as f64 / f64::from(1 << 20);
        println!(
            "checked {mib:.0} MiB at {:.0} MiB/s",
            mib / started.elapsed().as_secs_f64()
        );
    }

    #[test]
    fn a_file_with_no_valid_footer_is_corrupt() {
        assert!(matches!(
            RunCheck::new(&[15], 15),
            Err(BlobError::Corrupt(_))
        ));
        assert!(matches!(
            check(&[&[0_u8; 32]], 8),
            Err(BlobError::Corrupt(_))
        ));
        let mut algorithm = lucene_file(b"x");
        algorithm[5] = 1;
        assert!(matches!(
            check(&[&algorithm], 8),
            Err(BlobError::Corrupt(_))
        ));
        let mut upper = lucene_file(b"x");
        upper[9] = 1;
        assert!(matches!(check(&[&upper], 8), Err(BlobError::Corrupt(_))));
        assert!(matches!(
            RunCheck::new(&[16, 16], 31),
            Err(BlobError::InvalidArgument(_))
        ));
        let file = lucene_file(b"x");
        let one = [file.len() as u64];
        let mut short = RunCheck::new(&one, file.len() as u64).expect("ok");
        short.feed(&file[..10]).expect("part");
        assert!(matches!(short.finish(), Err(BlobError::Corrupt(_))));
        let mut long = RunCheck::new(&one, file.len() as u64).expect("ok");
        assert!(matches!(
            long.feed(&[file.clone(), vec![0]].concat()),
            Err(BlobError::Corrupt(_))
        ));
    }
}
