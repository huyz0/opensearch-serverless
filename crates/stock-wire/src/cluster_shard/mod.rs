//! The two shard-state reports a data node sends the elected cluster
//! manager: a shard copy started, or a shard copy failed.
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/action/shard/ShardStateAction.java`
//! at 3.10.0: `StartedShardEntry` and `FailedShardEntry`, the stream
//! constructors and `writeTo`. Both requests are a `TransportRequest` (its
//! parent task) followed by the entry; the manager answers either with
//! `TransportResponse.Empty`, which is no bytes at all, or with an
//! exception the transport layer carries.

use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::stream::{Input, Output, TaskId};

use crate::Error;
use crate::exception::WireException;
use crate::shard::ShardId;

/// The action names.
pub mod actions {
    /// `ShardStateAction.SHARD_STARTED_ACTION_NAME`.
    pub const STARTED: &str = "internal:cluster/shard/started";
    /// `ShardStateAction.SHARD_FAILED_ACTION_NAME`.
    pub const FAILURE: &str = "internal:cluster/shard/failure";
}

/// `internal:cluster/shard/started`'s request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartedShardEntry {
    /// The request's parent task.
    pub parent: TaskId,
    /// The shard.
    pub shard: ShardId,
    /// The started copy's allocation id, as the routing table assigned it.
    pub allocation_id: String,
    /// The primary term the copy started under.
    pub primary_term: i64,
    /// Why it is reported, for the manager's log.
    pub message: String,
}

impl StartedShardEntry {
    const WHAT: &'static str = "a started shard entry";

    /// `StartedShardEntry(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let parent = TaskId::read(input)?;
        let shard = ShardId::read(input)?;
        let allocation_id = input.string(Self::WHAT)?;
        let primary_term = input.vlong(Self::WHAT)?;
        let message = input.string(Self::WHAT)?;
        input.finish(Self::WHAT)?;
        Ok(Self {
            parent,
            shard,
            allocation_id,
            primary_term,
            message,
        })
    }

    /// `StartedShardEntry.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit; a negative primary term.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.parent.write(out)?;
        self.shard.write(out)?;
        out.string(&self.allocation_id)?;
        out.vlong(self.primary_term)?;
        out.string(&self.message)?;
        Ok(())
    }
}

/// `internal:cluster/shard/failure`'s request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedShardEntry {
    /// The request's parent task.
    pub parent: TaskId,
    /// The shard.
    pub shard: ShardId,
    /// The failed copy's allocation id.
    pub allocation_id: String,
    /// The primary term the sender saw; 0 when the copy is not a replica a
    /// primary failed.
    pub primary_term: i64,
    /// Why it failed, for the manager's log and the unassigned info.
    pub message: String,
    /// The failure, when there is one.
    pub failure: Option<WireException>,
    /// Whether the copy must also leave the in-sync set.
    pub mark_as_stale: bool,
}

impl FailedShardEntry {
    const WHAT: &'static str = "a failed shard entry";

    /// `FailedShardEntry(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; an exception whose fields are not ported; bytes
    /// left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let parent = TaskId::read(input)?;
        let shard = ShardId::read(input)?;
        let allocation_id = input.string(Self::WHAT)?;
        let primary_term = input.vlong(Self::WHAT)?;
        let message = input.string(Self::WHAT)?;
        let failure = read_optional_exception(input)?;
        let mark_as_stale = input.bool(Self::WHAT)?;
        input.finish(Self::WHAT)?;
        Ok(Self {
            parent,
            shard,
            allocation_id,
            primary_term,
            message,
            failure,
            mark_as_stale,
        })
    }

    /// `FailedShardEntry.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit; a negative primary term; an exception
    /// built in Rust of a kind that is not written.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.parent.write(out)?;
        self.shard.write(out)?;
        out.string(&self.allocation_id)?;
        out.vlong(self.primary_term)?;
        out.string(&self.message)?;
        write_optional_exception(self.failure.as_ref(), out)?;
        out.bool(self.mark_as_stale)?;
        Ok(())
    }
}

/// `OpenSearchException`'s id in stock's exception registry.
pub const OPENSEARCH_EXCEPTION: i32 = 68;

/// A plain `OpenSearchException` carrying `message`, as a Rust node reports
/// a shard failure: no cause and no stack frames.
pub fn failure(message: &str) -> WireException {
    WireException::new(RemoteException {
        kind: Some(ExceptionKind::OpenSearch(OPENSEARCH_EXCEPTION)),
        message: Some(message.to_owned()),
        ..RemoteException::default()
    })
}

/// `readException` where null is allowed: the null is one `false` byte.
///
/// # Errors
///
/// As [`WireException::read`].
pub(crate) fn read_optional_exception(
    input: &mut Input<'_>,
) -> Result<Option<WireException>, Error> {
    if input.rest().first() == Some(&0) {
        input.bool("an optional exception")?;
        return Ok(None);
    }
    WireException::read(input).map(Some)
}

/// `writeException`, null included.
///
/// # Errors
///
/// As [`WireException::write`].
pub(crate) fn write_optional_exception(
    exception: Option<&WireException>,
    out: &mut Output<'_>,
) -> Result<(), Error> {
    match exception {
        None => Ok(out.bool(false)?),
        Some(exception) => exception.write(out),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shard::Index;

    fn shard() -> ShardId {
        ShardId {
            index: Index {
                name: "logs".to_owned(),
                uuid: "u1".to_owned(),
            },
            id: 2,
        }
    }

    fn written(write: impl FnOnce(&mut Output<'_>) -> Result<(), Error>) -> Vec<u8> {
        let mut buf = Vec::new();
        write(&mut Output::new(&mut buf, 1 << 12)).unwrap();
        buf
    }

    #[test]
    fn a_started_entry_round_trips_and_refuses_trailing_bytes() {
        let entry = StartedShardEntry {
            parent: TaskId::EMPTY,
            shard: shard(),
            allocation_id: "a1".to_owned(),
            primary_term: 3,
            message: "after new shard recovery".to_owned(),
        };
        let mut bytes = written(|out| entry.write(out));
        assert_eq!(
            StartedShardEntry::read(&mut Input::new(&bytes)).unwrap(),
            entry
        );
        bytes.push(0);
        assert!(StartedShardEntry::read(&mut Input::new(&bytes)).is_err());
    }

    #[test]
    fn a_negative_primary_term_is_not_written() {
        let entry = StartedShardEntry {
            parent: TaskId::EMPTY,
            shard: shard(),
            allocation_id: "a1".to_owned(),
            primary_term: -1,
            message: String::new(),
        };
        let mut buf = Vec::new();
        assert!(entry.write(&mut Output::new(&mut buf, 1 << 12)).is_err());
    }

    #[test]
    fn a_failed_entry_carries_an_optional_exception() {
        let mut entry = FailedShardEntry {
            parent: TaskId::EMPTY,
            shard: shard(),
            allocation_id: "a1".to_owned(),
            primary_term: 0,
            message: "failed to open".to_owned(),
            failure: None,
            mark_as_stale: true,
        };
        let bytes = written(|out| entry.write(out));
        assert_eq!(
            FailedShardEntry::read(&mut Input::new(&bytes)).unwrap(),
            entry
        );
        entry.failure = Some(failure("bucket unreachable"));
        let bytes = written(|out| entry.write(out));
        let back = FailedShardEntry::read(&mut Input::new(&bytes)).unwrap();
        let failure = back.failure.unwrap();
        assert_eq!(
            failure.exception.message.as_deref(),
            Some("bucket unreachable")
        );
        assert!(back.mark_as_stale);
    }
}
