//! `TranslogReader` and `TranslogSnapshot`: one generation's file, read
//! operation by operation up to its checkpoint's offset. Bytes past the
//! offset were never synced: they are a torn tail and are never read.

use std::sync::Arc;

use super::checkpoint::Checkpoint;
use super::disk::{OpenMode, TranslogDisk, TranslogFile};
use super::error::TranslogError;
use super::header::{TranslogHeader, read_or_truncated};
use super::operation::Operation;
use super::{Location, generation_file_name};
use crate::seqno::{UNASSIGNED_PRIMARY_TERM, UNASSIGNED_SEQ_NO};

/// A closed generation, or the open one as of its last sync.
#[derive(Clone)]
pub(crate) struct GenerationReader {
    pub(crate) name: String,
    pub(crate) file: Arc<dyn TranslogFile>,
    pub(crate) header: TranslogHeader,
    pub(crate) checkpoint: Checkpoint,
}

impl std::fmt::Debug for GenerationReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GenerationReader")
            .field("name", &self.name)
            .field("checkpoint", &self.checkpoint)
            .finish_non_exhaustive()
    }
}

impl GenerationReader {
    /// `TranslogReader.open`: the generation's file, its header checked
    /// against `translog_uuid`.
    pub(crate) fn open(
        disk: &dyn TranslogDisk,
        checkpoint: Checkpoint,
        translog_uuid: &str,
    ) -> Result<Self, TranslogError> {
        let name = generation_file_name(checkpoint.generation);
        let file = disk.open(&name, OpenMode::Read).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                TranslogError::corrupted(&name, "translog file doesn't exist")
            } else {
                TranslogError::Io(e)
            }
        })?;
        let header = TranslogHeader::read(&name, file.as_ref(), Some(translog_uuid))?;
        Ok(Self {
            name,
            file,
            header,
            checkpoint,
        })
    }

    pub(crate) fn generation(&self) -> i64 {
        self.checkpoint.generation
    }

    pub(crate) fn snapshot(&self) -> GenerationSnapshot {
        GenerationSnapshot {
            reader: self.clone(),
            position: u64::try_from(self.header.size).unwrap_or(u64::MAX),
            read: 0,
            skipped: 0,
            frame: Vec::new(),
        }
    }

    /// The operation at `location`, which must lie in this generation's
    /// synced extent.
    pub(crate) fn read_at(&self, location: Location) -> Result<Operation, TranslogError> {
        let mut snapshot = self.snapshot();
        snapshot.position = location.offset;
        let op = snapshot.read_one()?;
        Ok(op.0)
    }
}

/// One generation's operations in file order, trimmed ones skipped.
pub(crate) struct GenerationSnapshot {
    reader: GenerationReader,
    position: u64,
    read: i32,
    skipped: i32,
    frame: Vec<u8>,
}

impl GenerationSnapshot {
    pub(crate) fn total_operations(&self) -> i32 {
        self.reader.checkpoint.num_ops
    }

    pub(crate) fn skipped_operations(&self) -> i32 {
        self.skipped
    }

    /// `TranslogSnapshot.next`.
    pub(crate) fn next_op(&mut self) -> Result<Option<Operation>, TranslogError> {
        let trimmed_above = self.reader.checkpoint.trimmed_above_seq_no;
        while self.read < self.reader.checkpoint.num_ops {
            let (op, size) = self.read_one()?;
            self.position = self.position.saturating_add(size);
            self.read = self.read.saturating_add(1);
            if trimmed_above == UNASSIGNED_SEQ_NO || op.seq_no() <= trimmed_above {
                return Ok(Some(op));
            }
            self.skipped = self.skipped.saturating_add(1);
        }
        Ok(None)
    }

    /// The operation at `position` and its frame's length.
    fn read_one(&mut self) -> Result<(Operation, u64), TranslogError> {
        let name = self.reader.name.as_str();
        let length = u64::try_from(self.reader.checkpoint.offset).unwrap_or(0);
        let first = u64::try_from(self.reader.header.size).unwrap_or(u64::MAX);
        if self.position < first {
            return Err(TranslogError::corrupted(
                name,
                "read requested before position of first ops",
            ));
        }
        let max_size = length
            .checked_sub(self.position)
            .filter(|n| *n > 0)
            .ok_or_else(|| {
                TranslogError::corrupted(
                    name,
                    "translog truncated: no operation before the checkpoint's offset",
                )
            })?;
        let mut size_bytes = [0u8; 4];
        read_or_truncated(
            name,
            self.reader.file.as_ref(),
            self.position,
            &mut size_bytes,
        )?;
        let size = i64::from(i32::from_be_bytes(size_bytes)).saturating_add(4);
        let size = u64::try_from(size)
            .ok()
            .filter(|n| *n <= max_size)
            .ok_or_else(|| {
                TranslogError::corrupted(
                    name,
                    format!("operation size is corrupted must be [0..{max_size}] but was: {size}"),
                )
            })?;
        // A damaged size inside the checkpoint's extent is still refused
        // before allocating past what the file holds.
        if self.position.saturating_add(size) > self.reader.file.len()? {
            return Err(TranslogError::truncated(name));
        }
        let frame_len = usize::try_from(size.saturating_sub(4)).unwrap_or(usize::MAX);
        self.frame.clear();
        // ALLOC: one operation, bounded by the generation's synced length.
        self.frame.resize(frame_len, 0);
        read_or_truncated(
            name,
            self.reader.file.as_ref(),
            self.position.saturating_add(4),
            &mut self.frame,
        )?;
        let op = Operation::read_frame(name, &self.frame)?;
        let header_term = self.reader.header.primary_term;
        if op.primary_term() > header_term && header_term != UNASSIGNED_PRIMARY_TERM {
            return Err(TranslogError::corrupted(
                name,
                format!(
                    "operation's term is newer than translog header term; operation term[{}], translog header term [{header_term}]",
                    op.primary_term()
                ),
            ));
        }
        Ok((op, size))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::translog::disk::MemDisk;
    use crate::translog::operation::NoOp;

    /// Generation 1 of "u": a header and two no-ops, checkpointed.
    fn generation(disk: &MemDisk) -> (Checkpoint, Vec<u8>) {
        let header = TranslogHeader::new("u", 1);
        let mut bytes = header.encode();
        for seq in 0..2 {
            Operation::NoOp(NoOp {
                seq_no: seq,
                primary_term: 1,
                reason: "r".into(),
            })
            .write_frame(&mut bytes)
            .unwrap();
        }
        disk.put(&generation_file_name(1), &bytes);
        let checkpoint = Checkpoint {
            offset: i64::try_from(bytes.len()).unwrap(),
            num_ops: 2,
            min_seq_no: 0,
            max_seq_no: 1,
            ..Checkpoint::empty(0, 1, -1, 1)
        };
        (checkpoint, bytes)
    }

    fn read_all(reader: &GenerationReader) -> Result<Vec<i64>, TranslogError> {
        let mut snap = reader.snapshot();
        let mut out = Vec::new();
        while let Some(op) = snap.next_op()? {
            out.push(op.seq_no());
        }
        Ok(out)
    }

    #[test]
    fn a_generation_reads_to_its_checkpoint_and_refuses_what_breaks_it() {
        let disk = MemDisk::new();
        let (checkpoint, bytes) = generation(&disk);
        let reader = GenerationReader::open(&disk, checkpoint, "u").unwrap();
        assert!(format!("{reader:?}").contains("translog-1.tlog"));
        assert_eq!(read_all(&reader).unwrap(), [0, 1]);

        // More operations claimed than the offset holds.
        let short = GenerationReader {
            checkpoint: Checkpoint {
                num_ops: 3,
                ..checkpoint
            },
            ..reader.clone()
        };
        let err = read_all(&short).unwrap_err();
        assert!(err.to_string().contains("no operation before"), "{err}");

        // A size field past the checkpoint's offset.
        let mut big = bytes.clone();
        let at = TranslogHeader::new("u", 1).size;
        big[at..at + 4].copy_from_slice(&i32::MAX.to_be_bytes());
        disk.put(&generation_file_name(1), &big);
        let err = read_all(&GenerationReader::open(&disk, checkpoint, "u").unwrap()).unwrap_err();
        assert!(
            err.to_string().contains("operation size is corrupted"),
            "{err}"
        );

        // A file cut short of its checkpoint.
        disk.put(&generation_file_name(1), &bytes[..bytes.len() - 3]);
        let err = read_all(&GenerationReader::open(&disk, checkpoint, "u").unwrap()).unwrap_err();
        assert!(matches!(err, TranslogError::Truncated { .. }), "{err}");

        // A location inside the header.
        let inside = Location {
            generation: 1,
            offset: 3,
            size: 4,
        };
        assert!(
            reader
                .read_at(inside)
                .unwrap_err()
                .to_string()
                .contains("before position of first ops")
        );

        // A generation file that is gone.
        let err = GenerationReader::open(&MemDisk::new(), checkpoint, "u").unwrap_err();
        assert!(err.to_string().contains("doesn't exist"), "{err}");
    }

    /// A disk that cannot open anything, and a file whose reads past the
    /// header fail: the disk errors a reader passes on as they are.
    struct Broken {
        inner: Arc<dyn TranslogFile>,
        fails: fn(u64, usize) -> bool,
    }

    impl TranslogFile for Broken {
        fn len(&self) -> std::io::Result<u64> {
            self.inner.len()
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
            if (self.fails)(offset, buf.len()) {
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            self.inner.read_at(offset, buf)
        }
        fn write_at(&self, offset: u64, bytes: &[u8]) -> std::io::Result<()> {
            self.inner.write_at(offset, bytes)
        }
        fn sync(&self) -> std::io::Result<()> {
            self.inner.sync()
        }
    }

    struct Unopenable;

    impl TranslogDisk for Unopenable {
        fn open(&self, _: &str, _: OpenMode) -> std::io::Result<Arc<dyn TranslogFile>> {
            Err(std::io::ErrorKind::PermissionDenied.into())
        }
        fn exists(&self, _: &str) -> std::io::Result<bool> {
            Ok(true)
        }
        fn list(&self) -> std::io::Result<Vec<String>> {
            Ok(Vec::new())
        }
        fn remove(&self, _: &str) -> std::io::Result<bool> {
            Ok(false)
        }
        fn rename(&self, _: &str, _: &str) -> std::io::Result<()> {
            Ok(())
        }
        fn sync_dir(&self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_disk_error_is_passed_on_not_called_corruption() {
        let disk = MemDisk::new();
        let (checkpoint, _) = generation(&disk);
        let err = GenerationReader::open(&Unopenable, checkpoint, "u").unwrap_err();
        assert!(matches!(err, TranslogError::Io(_)), "{err}");
        assert!(Unopenable.exists("x").unwrap() && !Unopenable.remove("x").unwrap());
        Unopenable.rename("x", "y").unwrap();
        Unopenable.sync_dir().unwrap();
        let reader = GenerationReader::open(&disk, checkpoint, "u").unwrap();
        let fails: [fn(u64, usize) -> bool; 2] = [|_, len| len == 4, |_, len| len > 4];
        for fails in fails {
            let broken = GenerationReader {
                file: Arc::new(Broken {
                    inner: reader.file.clone(),
                    fails,
                }),
                ..reader.clone()
            };
            broken.file.write_at(0, b"").unwrap();
            broken.file.sync().unwrap();
            let err = read_all(&broken).unwrap_err();
            assert!(matches!(err, TranslogError::Io(_)), "{err}");
        }
    }
}
