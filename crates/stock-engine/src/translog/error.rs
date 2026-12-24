//! Why a translog call failed, as Java's `TranslogCorruptedException`,
//! `TruncatedTranslogException`, `IllegalArgumentException` and
//! `IOException` say it.

use std::fmt;
use std::io;

/// A translog call's failure.
#[derive(Debug)]
#[non_exhaustive]
pub enum TranslogError {
    /// A file's bytes break the format: a checksum, a header, a length or a
    /// field out of range (`TranslogCorruptedException`).
    Corrupted {
        /// The file, by name in the translog directory.
        file: String,
        /// The rule broken.
        reason: String,
    },
    /// A file ends inside a part its checkpoint says it holds
    /// (`TruncatedTranslogException`).
    Truncated {
        /// The file, by name in the translog directory.
        file: String,
    },
    /// The call is refused before anything is written
    /// (`IllegalArgumentException`, `IllegalStateException`).
    Refused(String),
    /// A snapshot that had to return every sequence number of a range did
    /// not find them all (`MissingHistoryOperationsException`).
    MissingHistory {
        /// The range's first sequence number.
        from_seq_no: i64,
        /// Its last.
        to_seq_no: i64,
    },
    /// The translog failed an earlier write and accepts nothing more until it
    /// is opened again (Java's tragic exception).
    Closed,
    /// The disk failed.
    Io(io::Error),
}

impl TranslogError {
    pub(crate) fn corrupted(file: &str, reason: impl Into<String>) -> Self {
        Self::Corrupted {
            file: file.to_owned(),
            reason: reason.into(),
        }
    }

    pub(crate) fn truncated(file: &str) -> Self {
        Self::Truncated {
            file: file.to_owned(),
        }
    }

    /// Whether this is a file the format refuses, damaged or cut short, as
    /// opposed to a refused call or a failing disk.
    pub fn is_corruption(&self) -> bool {
        matches!(self, Self::Corrupted { .. } | Self::Truncated { .. })
    }
}

impl fmt::Display for TranslogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Corrupted { file, reason } => {
                write!(f, "translog file {file} is corrupted: {reason}")
            }
            Self::Truncated { file } => write!(f, "translog file {file} is truncated"),
            Self::Refused(why) => write!(f, "translog refused the call: {why}"),
            Self::MissingHistory {
                from_seq_no,
                to_seq_no,
            } => write!(
                f,
                "Not all operations between from_seqno [{from_seq_no}] and to_seqno [{to_seq_no}] found"
            ),
            Self::Closed => write!(f, "translog is closed after a failed write"),
            Self::Io(e) => write!(f, "translog disk failed: {e}"),
        }
    }
}

impl std::error::Error for TranslogError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for TranslogError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::error::Error as _;

    #[test]
    fn each_error_says_what_failed_and_only_io_has_a_source() {
        let cases = [
            (
                TranslogError::corrupted("a.tlog", "bad"),
                "translog file a.tlog is corrupted: bad",
                true,
            ),
            (
                TranslogError::truncated("a.tlog"),
                "translog file a.tlog is truncated",
                true,
            ),
            (
                TranslogError::Refused("no".into()),
                "translog refused the call: no",
                false,
            ),
            (
                TranslogError::MissingHistory {
                    from_seq_no: 1,
                    to_seq_no: 4,
                },
                "Not all operations between from_seqno [1] and to_seqno [4] found",
                false,
            ),
            (
                TranslogError::Closed,
                "translog is closed after a failed write",
                false,
            ),
        ];
        for (e, text, corruption) in cases {
            assert_eq!(e.to_string(), text);
            assert_eq!(e.is_corruption(), corruption);
            assert!(e.source().is_none());
        }
        let io = TranslogError::from(std::io::Error::other("disk"));
        assert_eq!(io.to_string(), "translog disk failed: disk");
        assert!(io.source().is_some());
        assert!(!io.is_corruption());
    }
}
