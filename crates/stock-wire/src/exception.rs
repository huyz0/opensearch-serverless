//! An exception inside a message (a bulk item's failure, a shard failure),
//! kept as the bytes it was read from.
//!
//! Reads through `oss_transport::exception::RemoteException`, which ports
//! `StreamInput.readException`. A decoded exception keeps its bytes, stack
//! frames included, so a message re-encodes to what Java wrote; one built in
//! Rust is written by `RemoteException::write`, without stack frames.

use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::stream::{Input, Output};

use crate::Error;

/// An exception and, when it was read off the wire, its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireException {
    /// What it says.
    pub exception: RemoteException,
    /// The bytes it was read from, written back as they are; empty for one
    /// built in Rust.
    pub raw: Vec<u8>,
}

impl WireException {
    /// An exception built in Rust.
    pub const fn new(exception: RemoteException) -> Self {
        Self {
            exception,
            raw: Vec::new(),
        }
    }

    /// `readException` for a value that is never null.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] naming the registry id of an exception whose
    /// own fields are not ported (nothing after it could be found), or for
    /// a null where an exception must be.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let before = input.rest();
        let Some(exception) = RemoteException::read(input)? else {
            return Err(Error::unsupported("an exception", "null"));
        };
        if !exception.complete {
            return Err(Error::unsupported("an exception", first_unread(&exception)));
        }
        let used = before.len().saturating_sub(input.rest().len());
        // ALLOC: the exception's own bytes, already held by the message.
        let raw = before.get(..used).unwrap_or_default().to_vec();
        Ok(Self { exception, raw })
    }

    /// `writeException`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit, or an exception built in Rust that
    /// `RemoteException::write` does not write.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        if self.raw.is_empty() {
            self.exception.write(out)?;
        } else {
            out.bytes(&self.raw)?;
        }
        Ok(())
    }
}

/// The deepest exception in the cause chain, named by its registry id; when
/// that one is fully readable, a suppressed exception it carries stopped
/// the read, so the name says so.
fn first_unread(exception: &RemoteException) -> String {
    let mut at = exception;
    while let Some(cause) = at.cause.as_deref() {
        at = cause;
    }
    match at.kind {
        Some(ExceptionKind::OpenSearch(id)) if readable(id) => {
            format!("a suppressed exception of OpenSearch exception id {id}")
        }
        Some(ExceptionKind::OpenSearch(id)) => format!("OpenSearch exception id {id}"),
        Some(ExceptionKind::Jdk(key)) => format!("a suppressed exception of exception key {key}"),
        None => "unknown".to_owned(),
    }
}

/// Whether the transport reads this registry id's own fields.
fn readable(id: i32) -> bool {
    use oss_transport::exception::ids;
    ids::NO_OWN_FIELDS.contains(&id)
        || [
            ids::SECURITY,
            ids::TRANSPORT,
            ids::NOT_SERIALIZABLE,
            ids::ACTION_NOT_FOUND,
            ids::REMOTE_TRANSPORT,
            ids::STATUS,
        ]
        .contains(&id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn built(id: i32) -> RemoteException {
        RemoteException {
            kind: Some(ExceptionKind::OpenSearch(id)),
            message: Some("boom".to_owned()),
            complete: true,
            ..RemoteException::default()
        }
    }

    #[test]
    fn a_read_exception_keeps_its_bytes() {
        let mut buf = Vec::new();
        WireException::new(built(52))
            .write(&mut Output::new(&mut buf, 1 << 10))
            .unwrap();
        buf.push(7);
        let mut input = Input::new(&buf);
        let read = WireException::read(&mut input).unwrap();
        assert_eq!(input.rest(), [7]);
        assert_eq!(read.raw, buf[..buf.len() - 1]);
        assert_eq!(read.exception.message.as_deref(), Some("boom"));
        let mut again = Vec::new();
        read.write(&mut Output::new(&mut again, 1 << 10)).unwrap();
        assert_eq!(again, read.raw);
    }

    #[test]
    fn an_exception_with_unported_fields_or_none_is_refused() {
        // Registry id 36 (a search exception) has fields of its own after
        // the common ones that the reader does not know.
        let mut buf = vec![1, 0, 36, 0, 0];
        buf.extend([0, 0, 0, 0]);
        assert_eq!(
            WireException::read(&mut Input::new(&buf)).unwrap_err(),
            Error::unsupported("an exception", "OpenSearch exception id 36")
        );
        // A version conflict whose suppressed exception is id 36.
        let suppressed = [1, 0, 52, 0, 0, 0, 1, 1, 0, 36, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(
            WireException::read(&mut Input::new(&suppressed)).unwrap_err(),
            Error::unsupported(
                "an exception",
                "a suppressed exception of OpenSearch exception id 52"
            )
        );
        assert_eq!(
            WireException::read(&mut Input::new(&[0])).unwrap_err(),
            Error::unsupported("an exception", "null")
        );
    }
}
