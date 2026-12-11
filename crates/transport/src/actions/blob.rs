//! The peer blob read: a node asks a peer for a range of an immutable blob
//! the peer holds on local disk (`internal:serverless/copy/blob_read`).
//!
//! Only Rust nodes speak it; a Java node answers it with an unknown-action
//! refusal. A request names a key, a start and a length of at most
//! [`MAX_BLOB_READ_BYTES`]; a length of 0 asks for the object's length
//! alone. The answer borrows its bytes from the frame, so reading it copies
//! nothing.

use crate::error::WireError;
use crate::stream::{Input, Output, TaskId};

/// `internal:serverless/copy/blob_read`.
pub const BLOB_READ_ACTION: &str = "internal:serverless/copy/blob_read";

/// The most bytes one read asks for.
pub const MAX_BLOB_READ_BYTES: u32 = 1 << 20;

/// The request header, and its value, a holder's read of an `ebs` commit
/// from a named source is sent with: the source serves it on a lane of its
/// own, apart from searches' reads (docs/specs/ebs-accept).
pub const COPY_READ_LANE_HEADER: (&str, &str) = ("_serverless_blob_lane", "copy");

const FOUND: u8 = 0;
const NOT_FOUND: u8 = 1;
const PAST_END: u8 = 2;

/// One ranged read of a blob.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BlobReadRequest {
    /// The parent task.
    pub parent: TaskId,
    /// The blob's key.
    pub key: String,
    /// The first byte.
    pub start: u64,
    /// How many bytes, at most [`MAX_BLOB_READ_BYTES`]; 0 for the length
    /// alone.
    pub len: u32,
}

impl BlobReadRequest {
    /// Writes the request.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit or for a start past
    /// `i64::MAX`.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        self.parent.write(out)?;
        out.string(&self.key)?;
        let start = i64::try_from(self.start).map_err(|_| {
            WireError::too_large("a blob read start", i64::MAX as usize, usize::MAX)
        })?;
        out.vlong(start)?;
        out.vlong(i64::from(self.len))
    }

    /// Reads the request.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] for a length past [`MAX_BLOB_READ_BYTES`];
    /// [`WireError::Malformed`] for a negative start or bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a blob read request";
        let parent = TaskId::read(input)?;
        let key = input.string(WHAT)?;
        let start = u64::try_from(input.vlong(WHAT)?)
            .map_err(|_| WireError::malformed(WHAT, "a start is not negative"))?;
        let len = u32::try_from(input.vlong(WHAT)?)
            .map_err(|_| WireError::malformed(WHAT, "a length fits 32 bits"))?;
        if len > MAX_BLOB_READ_BYTES {
            return Err(WireError::too_large(
                WHAT,
                MAX_BLOB_READ_BYTES as usize,
                len as usize,
            ));
        }
        input.finish(WHAT)?;
        Ok(Self {
            parent,
            key,
            start,
            len,
        })
    }
}

/// What a peer answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlobReadResponse<'a> {
    /// The blob is held: its whole length and the bytes asked for, fewer
    /// where it ends first.
    Found {
        /// The whole blob's length.
        object_len: u64,
        /// The bytes from the asked start.
        bytes: &'a [u8],
    },
    /// The peer holds no copy under the key, or will not serve it.
    NotFound,
    /// The start is at or past the blob's end.
    PastEnd {
        /// The whole blob's length.
        object_len: u64,
    },
}

fn write_len(out: &mut Output<'_>, len: u64) -> Result<(), WireError> {
    let len = i64::try_from(len)
        .map_err(|_| WireError::too_large("a blob length", i64::MAX as usize, usize::MAX))?;
    out.vlong(len)
}

fn read_len(input: &mut Input<'_>, what: &'static str) -> Result<u64, WireError> {
    u64::try_from(input.vlong(what)?)
        .map_err(|_| WireError::malformed(what, "a length is not negative"))
}

impl<'a> BlobReadResponse<'a> {
    /// Writes the answer.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        match *self {
            Self::Found { object_len, bytes } => {
                out.byte(FOUND)?;
                write_len(out, object_len)?;
                out.bytes_reference(bytes)
            }
            Self::NotFound => out.byte(NOT_FOUND),
            Self::PastEnd { object_len } => {
                out.byte(PAST_END)?;
                write_len(out, object_len)
            }
        }
    }

    /// Reads the answer to a request for `asked` bytes.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] for more bytes than were asked;
    /// [`WireError::Malformed`] for an unknown outcome, a negative length,
    /// or bytes left over.
    pub fn read(input: &mut Input<'a>, asked: u32) -> Result<Self, WireError> {
        const WHAT: &str = "a blob read answer";
        let answer = match input.byte(WHAT)? {
            FOUND => {
                let object_len = read_len(input, WHAT)?;
                let bytes = input.bytes_reference(WHAT)?;
                if bytes.len() > asked as usize {
                    return Err(WireError::too_large(WHAT, asked as usize, bytes.len()));
                }
                Self::Found { object_len, bytes }
            }
            NOT_FOUND => Self::NotFound,
            PAST_END => Self::PastEnd {
                object_len: read_len(input, WHAT)?,
            },
            _ => return Err(WireError::malformed(WHAT, "an unknown outcome")),
        };
        input.finish(WHAT)?;
        Ok(answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request_bytes(request: &BlobReadRequest) -> Vec<u8> {
        let mut bytes = Vec::new();
        request
            .write(&mut Output::new(&mut bytes, 1 << 16))
            .unwrap();
        bytes
    }

    fn answer_bytes(answer: &BlobReadResponse<'_>) -> Vec<u8> {
        let mut bytes = Vec::new();
        answer.write(&mut Output::new(&mut bytes, 4 << 20)).unwrap();
        bytes
    }

    #[test]
    fn a_request_round_trips_and_an_oversized_one_is_refused() {
        let request = BlobReadRequest {
            parent: TaskId::default(),
            key: "segments/i#u#0/t=1/b".to_owned(),
            start: 1 << 40,
            len: MAX_BLOB_READ_BYTES,
        };
        let bytes = request_bytes(&request);
        assert_eq!(
            BlobReadRequest::read(&mut Input::new(&bytes)).unwrap(),
            request
        );

        let mut bytes = Vec::new();
        let mut out = Output::new(&mut bytes, 1 << 16);
        TaskId::default().write(&mut out).unwrap();
        out.string("k").unwrap();
        out.vlong(0).unwrap();
        out.vlong(i64::from(MAX_BLOB_READ_BYTES) + 1).unwrap();
        assert!(matches!(
            BlobReadRequest::read(&mut Input::new(&bytes)),
            Err(WireError::TooLarge { .. })
        ));

        let mut trailing = request_bytes(&request);
        trailing.push(0);
        assert!(BlobReadRequest::read(&mut Input::new(&trailing)).is_err());
    }

    #[test]
    fn a_request_with_a_length_past_32_bits_is_malformed() {
        let mut bytes = Vec::new();
        let mut out = Output::new(&mut bytes, 1 << 16);
        TaskId::default().write(&mut out).unwrap();
        out.string("k").unwrap();
        out.vlong(0).unwrap();
        out.vlong(i64::from(u32::MAX) + 1).unwrap();
        assert!(matches!(
            BlobReadRequest::read(&mut Input::new(&bytes)),
            Err(WireError::Malformed { .. })
        ));
        let too_far = BlobReadRequest {
            start: u64::MAX,
            ..BlobReadRequest::default()
        };
        assert!(
            too_far
                .write(&mut Output::new(&mut Vec::new(), 64))
                .is_err()
        );
    }

    #[test]
    fn every_answer_round_trips() {
        let body = [7u8; 300];
        for answer in [
            BlobReadResponse::Found {
                object_len: 1_000,
                bytes: &body,
            },
            BlobReadResponse::Found {
                object_len: 1_000,
                bytes: &[],
            },
            BlobReadResponse::NotFound,
            BlobReadResponse::PastEnd { object_len: 5 },
        ] {
            let bytes = answer_bytes(&answer);
            assert_eq!(
                BlobReadResponse::read(&mut Input::new(&bytes), 300).unwrap(),
                answer
            );
        }
    }

    #[test]
    fn an_answer_with_more_bytes_than_asked_or_an_unknown_outcome_is_refused() {
        let body = [1u8; 10];
        let bytes = answer_bytes(&BlobReadResponse::Found {
            object_len: 10,
            bytes: &body,
        });
        assert!(matches!(
            BlobReadResponse::read(&mut Input::new(&bytes), 9),
            Err(WireError::TooLarge { .. })
        ));
        assert!(matches!(
            BlobReadResponse::read(&mut Input::new(&[9]), 9),
            Err(WireError::Malformed { .. })
        ));
        let mut trailing = answer_bytes(&BlobReadResponse::NotFound);
        trailing.push(0);
        assert!(BlobReadResponse::read(&mut Input::new(&trailing), 9).is_err());
        let too_long = BlobReadResponse::PastEnd {
            object_len: u64::MAX,
        };
        assert!(
            too_long
                .write(&mut Output::new(&mut Vec::new(), 64))
                .is_err()
        );
    }
}
