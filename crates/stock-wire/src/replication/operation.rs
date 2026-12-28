//! `Translog.Operation` as replication and recovery carry it: an index,
//! delete or no-op, its type byte first. A resync sends operations bare
//! (`writeOperation`); a recovery sends each framed by its size and a CRC32
//! of its bytes (`Translog.writeOperations`), as the translog file does.
//!
//! Ported from `server/src/main/java/org/opensearch/index/translog/Translog.java`
//! at 3.10.0 (`Operation.readOperation`, `writeOperation`, `Index`, `Delete`,
//! `NoOp`, `readOperations`, `writeOperations`, `writeOperationNoSize`).
//! Only the formats a 3.10.0 peer writes are read; an older format, and the
//! retired `CREATE` type, are refused by name.

use oss_transport::stream::{Input, Output};

use crate::Error;
use crate::common::preallocated;

const WHAT: &str = "a translog operation";

/// `Operation.Type` ids.
const TYPE_CREATE: u8 = 1;
const TYPE_INDEX: u8 = 2;
const TYPE_DELETE: u8 = 3;
const TYPE_NO_OP: u8 = 4;

/// `Index.SERIALIZATION_FORMAT` (`FORMAT_NO_DOC_TYPE`), as 3.10.0 writes it.
const INDEX_FORMAT: i32 = 11;
/// `Delete.SERIALIZATION_FORMAT` (`FORMAT_ROUTING`), as 3.10.0 writes it.
const DELETE_FORMAT: i32 = 8;

/// The fewest bytes a framed operation takes: its size and its checksum.
const FRAME_MIN: usize = 8;

/// The largest operation body: Java sizes body and checksum with an `int`.
const MAX_BODY: usize = 2_147_483_643;

/// A translog operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operation {
    /// A document indexed (`Translog.Index`).
    Index(IndexOp),
    /// A document deleted (`Translog.Delete`).
    Delete(DeleteOp),
    /// A sequence number used without a document (`Translog.NoOp`).
    NoOp(NoOp),
}

/// `Translog.Index`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexOp {
    /// The document id.
    pub id: String,
    /// The document source, as indexed.
    pub source: Vec<u8>,
    /// Custom routing, if any.
    pub routing: Option<String>,
    /// The document version after the write.
    pub version: i64,
    /// The auto-generated id's timestamp, or -1 for an id the client gave.
    pub auto_generated_id_timestamp: i64,
    /// The sequence number.
    pub seq_no: i64,
    /// The primary term.
    pub primary_term: i64,
}

/// `Translog.Delete`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteOp {
    /// The document id.
    pub id: String,
    /// The document version after the delete.
    pub version: i64,
    /// The sequence number.
    pub seq_no: i64,
    /// The primary term.
    pub primary_term: i64,
    /// Custom routing, if any.
    pub routing: Option<String>,
}

/// `Translog.NoOp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoOp {
    /// The sequence number.
    pub seq_no: i64,
    /// The primary term.
    pub primary_term: i64,
    /// Why the sequence number was used without a document.
    pub reason: String,
}

impl Operation {
    /// Its sequence number.
    pub fn seq_no(&self) -> i64 {
        match self {
            Self::Index(op) => op.seq_no,
            Self::Delete(op) => op.seq_no,
            Self::NoOp(op) => op.seq_no,
        }
    }

    /// `Operation.readOperation`: the type byte, then the operation.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for the `CREATE` type, an unknown type or a
    /// format 3.10.0 does not write; as the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        match input.byte(WHAT)? {
            TYPE_INDEX => {
                check_format(input, INDEX_FORMAT, "an index operation format")?;
                let id = input.string(WHAT)?;
                // ALLOC: the source's bytes, already present in the input.
                let source = input.bytes_reference(WHAT)?.to_vec();
                Ok(Self::Index(IndexOp {
                    id,
                    source,
                    routing: input.optional_string(WHAT)?,
                    version: input.long(WHAT)?,
                    auto_generated_id_timestamp: input.long(WHAT)?,
                    seq_no: input.long(WHAT)?,
                    primary_term: input.long(WHAT)?,
                }))
            }
            TYPE_DELETE => {
                check_format(input, DELETE_FORMAT, "a delete operation format")?;
                Ok(Self::Delete(DeleteOp {
                    id: input.string(WHAT)?,
                    version: input.long(WHAT)?,
                    seq_no: input.long(WHAT)?,
                    primary_term: input.long(WHAT)?,
                    routing: input.optional_string(WHAT)?,
                }))
            }
            TYPE_NO_OP => Ok(Self::NoOp(NoOp {
                seq_no: input.long(WHAT)?,
                primary_term: input.long(WHAT)?,
                reason: input.string(WHAT)?,
            })),
            TYPE_CREATE => Err(Error::unsupported(WHAT, "CREATE")),
            other => Err(Error::unsupported(WHAT, other.to_string())),
        }
    }

    /// `Operation.writeOperation`: the type byte, then the operation, in
    /// the formats 3.10.0 writes.
    ///
    /// # Errors
    ///
    /// Past the writer's limit; a negative or oversized length.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        match self {
            Self::Index(op) => {
                out.byte(TYPE_INDEX)?;
                out.vint(INDEX_FORMAT)?;
                out.string(&op.id)?;
                out.bytes_reference(&op.source)?;
                out.optional_string(op.routing.as_deref())?;
                out.long(op.version)?;
                out.long(op.auto_generated_id_timestamp)?;
                out.long(op.seq_no)?;
                out.long(op.primary_term)?;
            }
            Self::Delete(op) => {
                out.byte(TYPE_DELETE)?;
                out.vint(DELETE_FORMAT)?;
                out.string(&op.id)?;
                out.long(op.version)?;
                out.long(op.seq_no)?;
                out.long(op.primary_term)?;
                out.optional_string(op.routing.as_deref())?;
            }
            Self::NoOp(op) => {
                out.byte(TYPE_NO_OP)?;
                out.long(op.seq_no)?;
                out.long(op.primary_term)?;
                out.string(&op.reason)?;
            }
        }
        Ok(())
    }

    /// `readArray(Operation::readOperation)`: a count, then each operation
    /// bare, as a resync carries them.
    ///
    /// # Errors
    ///
    /// As [`Self::read`].
    pub fn read_array(input: &mut Input<'_>) -> Result<Vec<Self>, Error> {
        // The smallest operation is a no-op: a type byte, two longs and an empty string.
        let count = input.count(18, WHAT)?;
        let mut operations = preallocated(count);
        for _ in 0..count {
            // ALLOC: one operation per 18 bytes left at most, checked by `count`.
            operations.push(Self::read(input)?);
        }
        Ok(operations)
    }

    /// `writeArray(Operation::writeOperation)`.
    ///
    /// # Errors
    ///
    /// As [`Self::write`].
    pub fn write_array(operations: &[Self], out: &mut Output<'_>) -> Result<(), Error> {
        out.count(operations.len())?;
        for operation in operations {
            operation.write(out)?;
        }
        Ok(())
    }

    /// `Translog.readOperations`: an int count, then each operation as its
    /// int size, its bytes and a CRC32 of them, the checksum checked before
    /// the operation is read and the operation required to fill its size.
    ///
    /// # Errors
    ///
    /// A size under 4, a checksum that does not match, an operation that
    /// does not fill its frame; as [`Self::read`].
    pub fn read_framed(input: &mut Input<'_>) -> Result<Vec<Self>, Error> {
        let count = input.int(WHAT)?;
        let count = usize::try_from(count)
            .map_err(|_| Error::malformed(WHAT, "negative operation count"))?;
        if count > input.remaining() / FRAME_MIN {
            return Err(Error::malformed(WHAT, "more operations than bytes"));
        }
        let mut operations = preallocated(count);
        for _ in 0..count {
            let size = usize::try_from(input.int(WHAT)?).unwrap_or(0);
            let body_len = size
                .checked_sub(4)
                .ok_or(Error::malformed(WHAT, "operation size must be at least 4"))?;
            let body = input.take(body_len, WHAT)?;
            let sum: [u8; 4] = input
                .take(4, WHAT)?
                .try_into()
                .map_err(|_| Error::malformed(WHAT, "checksum"))?;
            let stored = u32::from_be_bytes(sum);
            if crc32fast::hash(body) != stored {
                return Err(Error::malformed(WHAT, "checksum verification failed"));
            }
            let mut frame = Input::new(body);
            let operation = Self::read(&mut frame)?;
            frame.finish(WHAT)?;
            // ALLOC: one operation per 8 bytes left at most, checked above.
            operations.push(operation);
        }
        Ok(operations)
    }

    /// `Translog.writeOperations`: the count, then each operation framed by
    /// its size and its CRC32.
    ///
    /// # Errors
    ///
    /// As [`Self::write`]; an operation past 2 GiB.
    pub fn write_framed(operations: &[Self], out: &mut Output<'_>) -> Result<(), Error> {
        let count = i32::try_from(operations.len())
            .map_err(|_| Error::malformed(WHAT, "too many operations"))?;
        out.int(count)?;
        // ALLOC: the largest operation's bytes, reused for each, as Java's
        // `out.reset()`; an operation is at most MAX_BODY.
        let mut body = Vec::new();
        for operation in operations {
            body.clear();
            operation.write(&mut Output::new(&mut body, MAX_BODY))?;
            let size = i32::try_from(body.len().saturating_add(4))
                .map_err(|_| Error::malformed(WHAT, "operation past 2 GiB"))?;
            out.int(size)?;
            out.bytes(&body)?;
            out.int(i32::from_be_bytes(crc32fast::hash(&body).to_be_bytes()))?;
        }
        Ok(())
    }
}

/// Reads a format vint and refuses any but `expected`.
fn check_format(input: &mut Input<'_>, expected: i32, what: &'static str) -> Result<(), Error> {
    let format = input.vint(what)?;
    if format == expected {
        Ok(())
    } else {
        Err(Error::unsupported(what, format.to_string()))
    }
}

#[cfg(test)]
#[path = "operation_tests.rs"]
mod tests;
