//! `TranslogHeader`: the start of every generation's file, naming the
//! translog it belongs to and the primary term it was written in.

use super::codec::{be_u32, check_header, header_len, write_header};
use super::disk::TranslogFile;
use super::error::TranslogError;
use crate::seqno::UNASSIGNED_PRIMARY_TERM;

const CODEC: &str = "translog";
/// Pre-2.0, refused.
const VERSION_CHECKSUMS: u32 = 1;
/// No primary term, no header checksum.
const VERSION_CHECKPOINTS: u32 = 2;
/// The version written.
const VERSION_PRIMARY_TERM: u32 = 3;

/// A generation file's header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslogHeader {
    /// The translog's UUID, the same in every generation.
    pub translog_uuid: String,
    /// The primary term the generation was opened in; no operation in it has
    /// a higher one. [`UNASSIGNED_PRIMARY_TERM`] for a version-2 file.
    pub primary_term: i64,
    /// Its length in the file: operations start here.
    pub size: usize,
}

impl TranslogHeader {
    /// A version-3 header.
    pub fn new(translog_uuid: &str, primary_term: i64) -> Self {
        Self {
            translog_uuid: translog_uuid.to_owned(),
            primary_term,
            size: v3_len(translog_uuid.len()),
        }
    }

    /// `TranslogHeader.write`: the codec header, the UUID's length (an int)
    /// and bytes, the primary term, then a CRC32 of all of it.
    pub fn encode(&self) -> Vec<u8> {
        // ALLOC: the header, its length known up front.
        let mut out = Vec::with_capacity(self.size);
        write_header(&mut out, CODEC, VERSION_PRIMARY_TERM);
        out.extend_from_slice(
            &i32::try_from(self.translog_uuid.len())
                .unwrap_or(i32::MAX)
                .to_be_bytes(),
        );
        out.extend_from_slice(self.translog_uuid.as_bytes());
        out.extend_from_slice(&self.primary_term.to_be_bytes());
        let crc = crc32fast::hash(&out);
        out.extend_from_slice(&crc.to_be_bytes());
        out
    }

    /// `TranslogHeader.read`, checking the UUID against `expected_uuid` when
    /// given, after the checksum, as Java does.
    ///
    /// # Errors
    ///
    /// [`TranslogError::Corrupted`] for a damaged or truncated header, a
    /// pre-2.0 file, a negative term or another translog's UUID;
    /// [`TranslogError::Io`] when the disk fails.
    pub fn read(
        name: &str,
        file: &dyn TranslogFile,
        expected_uuid: Option<&str>,
    ) -> Result<Self, TranslogError> {
        let file_len = file.len()?;
        let fixed = header_len(CODEC).saturating_add(4);
        let mut head = vec![0u8; fixed];
        read_or_truncated(name, file, 0, &mut head)?;
        let version = check_header(name, &head, CODEC, VERSION_CHECKSUMS, VERSION_PRIMARY_TERM)?;
        if version == VERSION_CHECKSUMS {
            return Err(TranslogError::Refused(format!(
                "pre-2.0 translog found [{name}]"
            )));
        }
        let uuid_len =
            be_u32(&head, header_len(CODEC)).map_or(0, |v| i32::from_be_bytes(v.to_be_bytes()));
        if i64::from(uuid_len) > i64::try_from(file_len).unwrap_or(i64::MAX) {
            return Err(TranslogError::corrupted(
                name,
                "UUID length can't be larger than the translog",
            ));
        }
        let uuid_len = usize::try_from(uuid_len)
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| TranslogError::corrupted(name, "UUID length must be positive"))?;
        let has_term = version != VERSION_CHECKPOINTS;
        let rest_len = if has_term {
            uuid_len.saturating_add(12)
        } else {
            uuid_len
        };
        // ALLOC: bounded by the file's length, checked above.
        let mut rest = vec![0u8; rest_len];
        read_or_truncated(
            name,
            file,
            u64::try_from(fixed).unwrap_or(u64::MAX),
            &mut rest,
        )?;
        let uuid_bytes = rest.get(..uuid_len).unwrap_or_default();
        let primary_term = if has_term {
            let term_bytes: [u8; 8] = rest
                .get(uuid_len..uuid_len.saturating_add(8))
                .and_then(|b| b.try_into().ok())
                .unwrap_or_default();
            let stored = be_u32(&rest, uuid_len.saturating_add(8)).unwrap_or(0);
            let mut crc = crc32fast::Hasher::new();
            crc.update(&head);
            crc.update(rest.get(..uuid_len.saturating_add(8)).unwrap_or_default());
            let actual = crc.finalize();
            if stored != actual {
                return Err(TranslogError::corrupted(
                    name,
                    format!(
                        "checksum verification failed - expected: {actual:#x}, got: {stored:#x}"
                    ),
                ));
            }
            i64::from_be_bytes(term_bytes)
        } else {
            UNASSIGNED_PRIMARY_TERM
        };
        if primary_term < 0 {
            return Err(TranslogError::corrupted(name, "negative primary term"));
        }
        let translog_uuid = String::from_utf8_lossy(uuid_bytes).into_owned();
        if let Some(expected) = expected_uuid.filter(|e| e.as_bytes() != uuid_bytes) {
            return Err(TranslogError::corrupted(
                name,
                format!(
                    "expected shard UUID {expected} but got: {translog_uuid} this translog file belongs to a different translog"
                ),
            ));
        }
        Ok(Self {
            translog_uuid,
            primary_term,
            size: fixed.saturating_add(rest_len),
        })
    }
}

fn v3_len(uuid_len: usize) -> usize {
    header_len(CODEC)
        .saturating_add(4)
        .saturating_add(uuid_len)
        .saturating_add(12)
}

/// Fills `buf` from `offset`, a short file being a truncated header.
pub(crate) fn read_or_truncated(
    name: &str,
    file: &dyn TranslogFile,
    offset: u64,
    buf: &mut [u8],
) -> Result<(), TranslogError> {
    match file.read_at(offset, buf) {
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
            Err(TranslogError::truncated(name))
        }
        other => Ok(other?),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::translog::codec::write_header;
    use crate::translog::disk::{MemDisk, OpenMode, TranslogDisk};

    fn file_with(bytes: &[u8]) -> std::sync::Arc<dyn TranslogFile> {
        let disk = MemDisk::new();
        disk.put("t", bytes);
        disk.open("t", OpenMode::Read).unwrap()
    }

    #[test]
    fn a_header_round_trips_and_its_size_is_where_operations_start() {
        let h = TranslogHeader::new("fixture-translog-uuid-0001", 7);
        let bytes = h.encode();
        assert_eq!(bytes.len(), 59);
        assert_eq!(h.size, 59);
        let f = file_with(&bytes);
        assert_eq!(
            TranslogHeader::read("t", f.as_ref(), Some("fixture-translog-uuid-0001")).unwrap(),
            h
        );
        assert_eq!(TranslogHeader::read("t", f.as_ref(), None).unwrap(), h);
        let err = TranslogHeader::read("t", f.as_ref(), Some("other")).unwrap_err();
        assert!(err.to_string().contains("different translog"), "{err}");
    }

    #[test]
    fn every_flipped_bit_and_every_cut_is_refused() {
        let bytes = TranslogHeader::new("u-1", 2).encode();
        for at in 0..bytes.len() {
            let mut bad = bytes.clone();
            bad[at] ^= 0x02;
            assert!(
                TranslogHeader::read("t", file_with(&bad).as_ref(), Some("u-1")).is_err(),
                "flip at {at}"
            );
        }
        for len in 0..bytes.len() {
            let err =
                TranslogHeader::read("t", file_with(&bytes[..len]).as_ref(), None).unwrap_err();
            assert!(err.is_corruption(), "cut at {len}: {err}");
        }
    }

    #[test]
    fn version_2_has_no_term_and_version_1_is_refused() {
        let mut v2 = Vec::new();
        write_header(&mut v2, CODEC, VERSION_CHECKPOINTS);
        v2.extend_from_slice(&3i32.to_be_bytes());
        v2.extend_from_slice(b"abc");
        let h = TranslogHeader::read("t", file_with(&v2).as_ref(), Some("abc")).unwrap();
        assert_eq!(
            (h.primary_term, h.size),
            (UNASSIGNED_PRIMARY_TERM, v2.len())
        );

        let mut v1 = Vec::new();
        write_header(&mut v1, CODEC, VERSION_CHECKSUMS);
        v1.extend_from_slice(&3i32.to_be_bytes());
        assert!(matches!(
            TranslogHeader::read("t", file_with(&v1).as_ref(), None),
            Err(TranslogError::Refused(_))
        ));
    }

    #[test]
    fn a_uuid_length_past_the_file_or_not_positive_is_refused() {
        for len in [0i32, -1, 1000] {
            let mut b = Vec::new();
            write_header(&mut b, CODEC, VERSION_PRIMARY_TERM);
            b.extend_from_slice(&len.to_be_bytes());
            b.extend_from_slice(&[0; 20]);
            assert!(
                TranslogHeader::read("t", file_with(&b).as_ref(), None)
                    .unwrap_err()
                    .is_corruption()
            );
        }
    }

    #[test]
    fn a_negative_term_is_refused() {
        let mut h = TranslogHeader::new("u", 0);
        h.primary_term = -5;
        let bytes = h.encode();
        assert!(TranslogHeader::read("t", file_with(&bytes).as_ref(), None).is_err());
    }

    #[test]
    fn a_uuid_as_long_as_the_file_is_truncated_not_corrupt_and_zero_is_not_positive() {
        let with_len = |len: i32| {
            let mut b = Vec::new();
            write_header(&mut b, CODEC, VERSION_PRIMARY_TERM);
            b.extend_from_slice(&len.to_be_bytes());
            b.extend_from_slice(&[0; 20]);
            b
        };
        let b = with_len(0);
        let len = i32::try_from(b.len()).unwrap();
        let err = TranslogHeader::read("t", file_with(&b).as_ref(), None).unwrap_err();
        assert!(err.to_string().contains("must be positive"), "{err}");
        let b = with_len(len);
        let err = TranslogHeader::read("t", file_with(&b).as_ref(), None).unwrap_err();
        assert!(matches!(err, TranslogError::Truncated { .. }), "{err}");
        let b = with_len(len.saturating_add(1));
        let err = TranslogHeader::read("t", file_with(&b).as_ref(), None).unwrap_err();
        assert!(
            err.to_string().contains("larger than the translog"),
            "{err}"
        );
    }

    /// A file whose every read fails with a disk error.
    struct Failing;

    impl TranslogFile for Failing {
        fn len(&self) -> std::io::Result<u64> {
            Ok(100)
        }
        fn read_at(&self, _: u64, _: &mut [u8]) -> std::io::Result<()> {
            Err(std::io::ErrorKind::PermissionDenied.into())
        }
        fn write_at(&self, _: u64, _: &[u8]) -> std::io::Result<()> {
            Ok(())
        }
        fn sync(&self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_failing_read_is_a_disk_error_not_a_truncation() {
        let err = TranslogHeader::read("t", &Failing, None).unwrap_err();
        assert!(matches!(err, TranslogError::Io(_)), "{err}");
    }
}
