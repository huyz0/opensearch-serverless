//! A commit's fresh files as a [`RangeSource`] (docs/specs/ebs-accept): the
//! node keeps its own copy of an `ebs` commit by copying its extents from
//! here, the publisher's directory, with no object-store GET. Each range a
//! copy asks for is a run of whole files laid out in one blob as the
//! manifest records them; bytes are handed to the sink straight from the
//! directory's files, in chunks no larger than the caller's buffer.

use lucene_store::Directory;
use oss_blob::copy::RangeSource;
use oss_blob::{BlobError, BlobResult, ByteRange, ChunkSink, GetOutcome};
use oss_format::FileLocation;

/// One fresh file: the blob key it lies in, where, and its name.
struct Placed {
    key: String,
    offset: u64,
    length: u64,
    name: String,
}

/// The fresh files of one commit, by blob key and offset, read from the
/// directory that wrote them.
pub struct OwnFiles<'a> {
    dir: &'a dyn Directory,
    files: Vec<Placed>,
}

impl<'a> OwnFiles<'a> {
    /// The files `fresh` names (each a name and its recorded location),
    /// under the store's `base`, read from `dir`. A file in a node pack is
    /// left out: no copy of an index on node disks reads one.
    #[must_use]
    pub fn new<'n>(
        dir: &'a dyn Directory,
        base: &str,
        fresh: impl Iterator<Item = (&'n str, &'n str, u64)>,
    ) -> Self {
        // ALLOC: one entry a fresh file of a commit, at most
        // manifest::MAX_FILES.
        let mut files: Vec<Placed> = fresh
            .filter_map(|(name, location, length)| {
                let (term_dir, blob, offset) = match FileLocation::parse(location).ok()? {
                    FileLocation::Whole { term_dir } => (term_dir, name, 0),
                    FileLocation::Packed {
                        term_dir,
                        blob,
                        offset,
                        ..
                    }
                    | FileLocation::OnDisks {
                        term_dir,
                        blob,
                        offset,
                        ..
                    } => (term_dir, blob, offset),
                    FileLocation::NodePacked { .. } => return None,
                };
                // ALLOC: one key a fresh file, at most manifest::MAX_FILES.
                let key = format!("{base}{term_dir}/{blob}");
                // ALLOC: one name a fresh file, at most manifest::MAX_FILES.
                let name = name.to_owned();
                Some(Placed {
                    key,
                    offset,
                    length,
                    name,
                })
            })
            // ALLOC: one entry a fresh file, at most manifest::MAX_FILES.
            .collect();
        files.sort_by(|a, b| (&a.key, a.offset).cmp(&(&b.key, b.offset)));
        Self { dir, files }
    }
}

impl RangeSource for OwnFiles<'_> {
    /// The outcome's `object_len` is the end of the range: the blob's own
    /// length (its header, files past the run) is not known here.
    fn get_range(
        &self,
        key: &str,
        range: ByteRange,
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome> {
        let ByteRange::From { start, len } = range else {
            // A whole blob carries its header, which no file holds.
            return Err(BlobError::NotFound);
        };
        let end = start.checked_add(len).ok_or(BlobError::NotFound)?;
        let chunk = buf.len().max(1);
        // Files of the key in offset order from the first at or past the
        // start; the run must be whole files laid end to end, checked before
        // any byte reaches the sink, so a caller may read a range this
        // source does not hold from elsewhere.
        let first = self
            .files
            .partition_point(|f| (f.key.as_str(), f.offset) < (key, start));
        let rest = self.files.get(first..).unwrap_or_default();
        let mut at = start;
        let mut run = 0usize;
        for file in rest.iter().take_while(|f| f.key == key) {
            if at == end {
                break;
            }
            let file_end = file.offset.saturating_add(file.length);
            if file.offset != at || file_end > end {
                return Err(BlobError::NotFound);
            }
            at = file_end;
            run = run.saturating_add(1);
        }
        if at != end {
            return Err(BlobError::NotFound);
        }
        for file in rest.iter().take(run) {
            // A file this source holds that cannot be read is a failure,
            // never "not held".
            let input = self
                .dir
                .open(&file.name)
                .map_err(|_| BlobError::Stream("a fresh file could not be read"))?;
            let bytes: &[u8] = &input;
            if u64::try_from(bytes.len()).ok() != Some(file.length) {
                return Err(BlobError::Stream("a fresh file changed length"));
            }
            for piece in bytes.chunks(chunk) {
                sink.accept(piece)?;
            }
        }
        Ok(GetOutcome {
            object_len: end,
            bytes: len,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lucene_store::{ByteBuffersDirectory, DataOutput};

    fn dir() -> ByteBuffersDirectory {
        let dir = ByteBuffersDirectory::new();
        for (name, bytes) in [
            ("_0.si", &b"abc"[..]),
            ("_0.cfs", b"defgh"),
            ("_1.si", b"zz"),
        ] {
            let mut out = dir.create_output(name).unwrap();
            out.write_bytes(bytes);
            out.close().unwrap();
        }
        dir
    }

    fn read(own: &OwnFiles<'_>, key: &str, start: u64, len: u64) -> BlobResult<Vec<u8>> {
        let mut out = Vec::new();
        let mut buf = [0u8; 2];
        own.get_range(
            key,
            ByteRange::From { start, len },
            &mut buf,
            &mut |chunk: &[u8]| {
                assert!(chunk.len() <= 2, "chunks fit the buffer");
                out.extend_from_slice(chunk);
                Ok(())
            },
        )?;
        Ok(out)
    }

    // docs/specs/ebs-accept AC-6
    #[test]
    fn a_run_of_whole_files_is_read_from_the_directory() {
        let dir = dir();
        let fresh = [
            ("_0.si", "t=1/_0.seg#10:3", 3),
            ("_0.cfs", "t=1/_0.seg#13:5", 5),
            ("_1.si", "t=1", 2),
        ];
        let own = OwnFiles::new(&dir, "b/", fresh.into_iter());
        assert_eq!(read(&own, "b/t=1/_0.seg", 10, 8).unwrap(), b"abcdefgh");
        assert_eq!(read(&own, "b/t=1/_0.seg", 13, 5).unwrap(), b"defgh");
        assert_eq!(
            read(&own, "b/t=1/_1.si", 0, 2).unwrap(),
            b"zz",
            "a whole blob"
        );
        for (start, len) in [(9, 9), (10, 4), (11, 7), (10, 9)] {
            assert_eq!(
                read(&own, "b/t=1/_0.seg", start, len),
                Err(BlobError::NotFound),
                "{start}+{len} is not whole files"
            );
        }
        assert_eq!(read(&own, "b/t=2/_0.seg", 10, 8), Err(BlobError::NotFound));
    }

    // docs/specs/ebs-accept AC-6
    #[test]
    fn a_range_not_held_reaches_the_sink_with_no_byte() {
        let dir = dir();
        let fresh = [
            ("_0.si", "t=1/_0.seg#10:3", 3),
            ("_0.cfs", "t=1/_0.seg#13:5", 5),
        ];
        let own = OwnFiles::new(&dir, "b/", fresh.into_iter());
        let mut seen = 0usize;
        let got = own.get_range(
            "b/t=1/_0.seg",
            ByteRange::From { start: 10, len: 9 },
            &mut [0u8; 4],
            &mut |chunk: &[u8]| {
                seen += chunk.len();
                Ok(())
            },
        );
        assert_eq!(got.map(|o| o.bytes), Err(BlobError::NotFound));
        assert_eq!(seen, 0, "nothing streamed before the refusal");
    }
}
