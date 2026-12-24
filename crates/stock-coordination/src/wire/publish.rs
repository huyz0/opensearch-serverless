//! Publication: the cluster state a cluster manager sends
//! (`publish_state`, `join/validate_compressed`, `join/validate`), the
//! acceptance a node answers (`PublishWithJoinResponse`), and the commit
//! that follows (`ApplyCommitRequest`).
//!
//! A cluster state travels as a `BytesTransportRequest`: the parent task,
//! then a bytes reference holding the state written to a deflate stream
//! (`CompressedStreamUtils`). Inside a publication the state is led by a
//! flag, true for a full state and false for a diff on the state last
//! seen. The state's own bytes are opaque here: an
//! [`Applier`](crate::Applier) reads them.

use oss_transport::WireError;
use oss_transport::frame::{COMPRESSED_MARKER, deflate, inflate_bounded};
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::{Input, Output, TaskId};

use super::{Join, optional};

/// What a `publish_state` request carries, once inflated: a flag, true
/// for a whole cluster state (`ClusterState.writeTo`) and false for a diff
/// on the state last seen, then those bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Publication {
    /// The inflated payload, flag first.
    payload: Vec<u8>,
}

impl Publication {
    /// Reads a publication from its inflated payload.
    ///
    /// # Errors
    ///
    /// [`WireError::Truncated`] for an empty payload,
    /// [`WireError::Malformed`] for a flag other than 0 or 1.
    pub fn from_payload(payload: Vec<u8>) -> Result<Self, WireError> {
        Input::new(&payload).bool("a publication")?;
        Ok(Self { payload })
    }

    /// A publication of a whole state.
    pub fn full(state: &[u8]) -> Self {
        Self::with_flag(1, state)
    }

    /// A publication of a diff.
    pub fn diff(diff: &[u8]) -> Self {
        Self::with_flag(0, diff)
    }

    fn with_flag(flag: u8, bytes: &[u8]) -> Self {
        // ALLOC: one payload, the state's bytes and a flag.
        let mut payload = Vec::with_capacity(bytes.len().saturating_add(1));
        payload.push(flag);
        payload.extend_from_slice(bytes);
        Self { payload }
    }

    /// Whether it carries a whole state rather than a diff.
    pub fn is_full(&self) -> bool {
        self.payload.first() == Some(&1)
    }

    /// The state's or the diff's bytes.
    pub fn state(&self) -> &[u8] {
        self.payload.get(1..).unwrap_or_default()
    }

    /// The inflated payload: the flag, then the bytes.
    pub fn payload(&self) -> &[u8] {
        &self.payload
    }
}

/// Reads a `BytesTransportRequest` and inflates its payload, refusing a
/// payload that would pass `limit` bytes.
///
/// # Errors
///
/// As the stream reads; as `inflate_bounded` for a compressed payload;
/// [`WireError::TooLarge`] for a plain one past `limit`.
pub fn read_state_payload(body: &[u8], limit: usize) -> Result<(TaskId, Vec<u8>), WireError> {
    const WHAT: &str = "a cluster state payload";
    let mut input = Input::new(body);
    let parent = TaskId::read(&mut input)?;
    let bytes = input.bytes_reference(WHAT)?;
    input.finish(WHAT)?;
    let payload = if bytes.starts_with(&COMPRESSED_MARKER) {
        inflate_bounded(bytes, limit)?
    } else if bytes.len() > limit {
        return Err(WireError::TooLarge {
            what: WHAT,
            limit: u64::try_from(limit).unwrap_or(u64::MAX),
            actual: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
        });
    } else {
        // ALLOC: the plain payload, at most `limit` bytes (checked above).
        bytes.to_vec()
    };
    Ok((parent, payload))
}

/// Writes a `BytesTransportRequest` whose payload is `payload` deflated,
/// as a cluster manager sends a state.
///
/// # Errors
///
/// [`WireError::TooLarge`] past the writer's limit.
pub fn write_state_payload(
    out: &mut Output<'_>,
    parent: &TaskId,
    payload: &[u8],
) -> Result<(), WireError> {
    parent.write(out)?;
    out.bytes_reference(&deflate(payload))
}

/// `PublishResponse`: the term and version a node accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PublishResponse {
    /// The accepted state's term.
    pub term: i64,
    /// The accepted state's version.
    pub version: i64,
}

impl PublishResponse {
    /// `PublishResponse.writeTo`.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        out.long(self.term)?;
        out.long(self.version)
    }

    /// `new PublishResponse(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a publish response";
        Ok(Self {
            term: input.long(WHAT)?,
            version: input.long(WHAT)?,
        })
    }
}

/// `PublishWithJoinResponse`: the acceptance, and the node's vote for the
/// publishing manager in that term if it has one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishWithJoinResponse {
    /// What was accepted.
    pub publish: PublishResponse,
    /// The vote, if any.
    pub join: Option<Join>,
}

impl PublishWithJoinResponse {
    /// `PublishWithJoinResponse.writeTo`.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        self.publish.write(out)?;
        match &self.join {
            None => out.bool(false),
            Some(join) => {
                out.bool(true)?;
                join.write(out)
            }
        }
    }

    /// `new PublishWithJoinResponse(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        Ok(Self {
            publish: PublishResponse::read(input)?,
            join: optional(input, "a publish-with-join response", Join::read)?,
        })
    }
}

/// `internal:cluster/coordination/commit_state`: the cluster manager says
/// the state of this term and version is committed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyCommitRequest {
    /// The parent task.
    pub parent: TaskId,
    /// The cluster manager.
    pub source: DiscoveryNode,
    /// The committed term.
    pub term: i64,
    /// The committed version.
    pub version: i64,
}

impl ApplyCommitRequest {
    /// `TermVersionRequest.writeTo`.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        self.parent.write(out)?;
        self.source.write(out, false)?;
        out.long(self.term)?;
        out.long(self.version)
    }

    /// `new ApplyCommitRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a commit request";
        Ok(Self {
            parent: TaskId::read(input)?,
            source: DiscoveryNode::read(input)?,
            term: input.long(WHAT)?,
            version: input.long(WHAT)?,
        })
    }
}
