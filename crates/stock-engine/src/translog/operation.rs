//! `Translog.Operation` and its frame: an index, delete or no-op, written as
//! a big-endian size, the type byte and fields in `StreamOutput`'s
//! encodings, then a CRC32 of type and fields.

use oss_transport::WireError;
use oss_transport::stream::{Input, Output};

use super::error::TranslogError;

/// The largest operation body: Java sizes body and checksum with an `int`.
const MAX_BODY: usize = 2_147_483_643; // i32::MAX less the 4-byte checksum

/// `Index.FORMAT_6_0`: the oldest index format read.
const INDEX_FORMAT_6_0: i32 = 8;
const INDEX_FORMAT_NO_PARENT: i32 = 9;
const INDEX_FORMAT_NO_VERSION_TYPE: i32 = 10;
/// `Index.SERIALIZATION_FORMAT` as 3.10.0 writes it.
const INDEX_FORMAT_NO_DOC_TYPE: i32 = 11;

/// `Delete.FORMAT_6_0`: the oldest delete format read.
const DELETE_FORMAT_6_0: i32 = 4;
const DELETE_FORMAT_NO_VERSION_TYPE: i32 = 6;
const DELETE_FORMAT_NO_DOC_TYPE: i32 = 7;
/// `Delete.SERIALIZATION_FORMAT` as 3.10.0 writes it (routing, since 3.9).
const DELETE_FORMAT_ROUTING: i32 = 8;

/// `Operation.Type` ids.
const TYPE_CREATE: u8 = 1;
const TYPE_INDEX: u8 = 2;
const TYPE_DELETE: u8 = 3;
const TYPE_NO_OP: u8 = 4;

/// A translog operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operation {
    /// A document indexed.
    Index(IndexOp),
    /// A document deleted.
    Delete(DeleteOp),
    /// A sequence number used without a document (`NoOp`).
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
    /// Custom routing, if any (read only from 3.9 on: older files carry none).
    pub routing: Option<String>,
    /// The document version after the delete.
    pub version: i64,
    /// The sequence number.
    pub seq_no: i64,
    /// The primary term.
    pub primary_term: i64,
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

    /// Its primary term.
    pub fn primary_term(&self) -> i64 {
        match self {
            Self::Index(op) => op.primary_term,
            Self::Delete(op) => op.primary_term,
            Self::NoOp(op) => op.primary_term,
        }
    }

    /// `Translog.add`'s framing: appends the size, the operation and its
    /// checksum to `out`, in the newest format 3.10.0 writes.
    ///
    /// # Errors
    ///
    /// [`TranslogError::Refused`] for an operation past 2 GiB.
    pub fn write_frame(&self, out: &mut Vec<u8>) -> Result<(), TranslogError> {
        self.write_frame_within(out, MAX_BODY)
    }

    /// [`Self::write_frame`] with a body of at most `max_body` bytes.
    fn write_frame_within(&self, out: &mut Vec<u8>, max_body: usize) -> Result<(), TranslogError> {
        let start = out.len();
        out.extend_from_slice(&[0; 4]);
        let body_start = out.len();
        let mut o = Output::new(out, body_start.saturating_add(max_body));
        if let Err(e) = self.write_body(&mut o) {
            out.truncate(start);
            return Err(TranslogError::Refused(format!(
                "operation not written: {e}"
            )));
        }
        let crc = crc32fast::hash(out.get(body_start..).unwrap_or_default());
        out.extend_from_slice(&crc.to_be_bytes());
        // The body is at most MAX_BODY, so body and checksum fit an i32.
        let size = i32::try_from(out.len().saturating_sub(body_start)).unwrap_or(i32::MAX);
        if let Some(slot) = out.get_mut(start..body_start) {
            slot.copy_from_slice(&size.to_be_bytes());
        }
        Ok(())
    }

    fn write_body(&self, o: &mut Output<'_>) -> Result<(), WireError> {
        match self {
            Self::Index(op) => {
                o.byte(TYPE_INDEX)?;
                o.vint(INDEX_FORMAT_NO_DOC_TYPE)?;
                o.string(&op.id)?;
                o.bytes_reference(&op.source)?;
                o.optional_string(op.routing.as_deref())?;
                o.long(op.version)?;
                o.long(op.auto_generated_id_timestamp)?;
                o.long(op.seq_no)?;
                o.long(op.primary_term)
            }
            Self::Delete(op) => {
                o.byte(TYPE_DELETE)?;
                o.vint(DELETE_FORMAT_ROUTING)?;
                o.string(&op.id)?;
                o.long(op.version)?;
                o.long(op.seq_no)?;
                o.long(op.primary_term)?;
                o.optional_string(op.routing.as_deref())
            }
            Self::NoOp(op) => {
                o.byte(TYPE_NO_OP)?;
                o.long(op.seq_no)?;
                o.long(op.primary_term)?;
                o.string(&op.reason)
            }
        }
    }

    /// `Translog.readOperation` on one frame's body and checksum (the bytes
    /// after its size): the checksum first, then the operation, which must
    /// use every byte before the checksum.
    ///
    /// # Errors
    ///
    /// [`TranslogError::Corrupted`] for a failed checksum, an unknown type
    /// or format, or fields that break their encoding.
    pub fn read_frame(file: &str, frame: &[u8]) -> Result<Self, TranslogError> {
        let Some(body_len) = frame.len().checked_sub(4) else {
            return Err(TranslogError::corrupted(
                file,
                format!("operation size must be at least 4 but was: {}", frame.len()),
            ));
        };
        let (body, sum) = frame.split_at(body_len);
        let stored = u32::from_be_bytes(sum.try_into().unwrap_or_default());
        let actual = crc32fast::hash(body);
        if stored != actual {
            return Err(TranslogError::corrupted(
                file,
                format!("checksum verification failed - expected: {actual:#x}, got: {stored:#x}"),
            ));
        }
        let mut input = Input::new(body);
        let op = read_body(&mut input)
            .and_then(|op| input.finish("translog operation").map(|()| op))
            .map_err(|e| TranslogError::corrupted(file, e.to_string()))?;
        Ok(op)
    }
}

fn read_body(i: &mut Input<'_>) -> Result<Operation, WireError> {
    match i.byte("operation type")? {
        TYPE_CREATE | TYPE_INDEX => read_index(i).map(Operation::Index),
        TYPE_DELETE => read_delete(i).map(Operation::Delete),
        TYPE_NO_OP => Ok(Operation::NoOp(NoOp {
            seq_no: i.long("no-op seq#")?,
            primary_term: i.long("no-op term")?,
            reason: i.string("no-op reason")?,
        })),
        _ => Err(WireError::Malformed {
            what: "operation type",
            reason: "no type mapped for the id",
        }),
    }
}

fn read_index(i: &mut Input<'_>) -> Result<IndexOp, WireError> {
    let format = i.vint("index format")?;
    if !(INDEX_FORMAT_6_0..=INDEX_FORMAT_NO_DOC_TYPE).contains(&format) {
        return Err(WireError::Malformed {
            what: "index format",
            reason: "not a format 6.0 to 3.10 writes",
        });
    }
    let id = i.string("index id")?;
    if format < INDEX_FORMAT_NO_DOC_TYPE {
        i.string("index type")?;
    }
    let source = i.bytes_reference("index source")?.to_vec();
    let routing = i.optional_string("index routing")?;
    if format < INDEX_FORMAT_NO_PARENT {
        i.optional_string("index parent")?;
    }
    let version = i.long("index version")?;
    if format < INDEX_FORMAT_NO_VERSION_TYPE {
        i.byte("index version type")?;
    }
    Ok(IndexOp {
        id,
        source,
        routing,
        version,
        auto_generated_id_timestamp: i.long("index auto-generated id timestamp")?,
        seq_no: i.long("index seq#")?,
        primary_term: i.long("index term")?,
    })
}

fn read_delete(i: &mut Input<'_>) -> Result<DeleteOp, WireError> {
    let format = i.vint("delete format")?;
    if !(DELETE_FORMAT_6_0..=DELETE_FORMAT_ROUTING).contains(&format) {
        return Err(WireError::Malformed {
            what: "delete format",
            reason: "not a format 6.0 to 3.10 writes",
        });
    }
    if format < DELETE_FORMAT_NO_DOC_TYPE {
        i.string("delete type")?;
    }
    let id = i.string("delete id")?;
    if format < DELETE_FORMAT_NO_DOC_TYPE {
        i.string("delete uid field")?;
        i.bytes_reference("delete uid")?;
    }
    let version = i.long("delete version")?;
    if format < DELETE_FORMAT_NO_VERSION_TYPE {
        i.byte("delete version type")?;
    }
    let seq_no = i.long("delete seq#")?;
    let primary_term = i.long("delete term")?;
    let routing = if format >= DELETE_FORMAT_ROUTING {
        i.optional_string("delete routing")?
    } else {
        None
    };
    Ok(DeleteOp {
        id,
        routing,
        version,
        seq_no,
        primary_term,
    })
}

#[cfg(test)]
#[path = "operation_tests.rs"]
mod tests;
