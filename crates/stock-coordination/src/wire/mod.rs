//! The coordination messages as OpenSearch 3.10.0 writes them
//! (`org.opensearch.cluster.coordination`, `org.opensearch.discovery`).
//!
//! Every request begins with its parent task id (`TransportRequest`); a
//! response has no such prefix. Each type reads with `read` and writes with
//! `write`, and [`encode`] turns a writer into bytes under a size bound.

mod checks;
mod join;
mod peers;
mod prevote;
mod publish;
mod rejection;

pub use checks::{FollowerCheckRequest, LeaderCheckRequest};
pub use join::{Join, JoinRequest, StartJoinRequest};
pub use peers::{PeersRequest, PeersResponse};
pub use prevote::{PreVoteRequest, PreVoteResponse, node_text};
pub use publish::{
    ApplyCommitRequest, Publication, PublishResponse, PublishWithJoinResponse, read_state_payload,
    write_state_payload,
};
pub use rejection::{Rejection, RejectionKind};

use oss_transport::WireError;
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::{Input, Output};

/// The largest coordination message other than a cluster state this crate
/// writes: a peers list of a few thousand nodes fits.
pub const MAX_MESSAGE_BYTES: usize = 4_194_304; // 4 MiB

/// Writes one message with `write` into a new buffer of at most `limit`
/// bytes.
///
/// # Errors
///
/// As `write`; [`WireError::TooLarge`] past `limit`.
pub fn encode(
    limit: usize,
    write: impl FnOnce(&mut Output<'_>) -> Result<(), WireError>,
) -> Result<Vec<u8>, WireError> {
    // ALLOC: one message, bounded by `limit` through the writer.
    let mut buf = Vec::new();
    let mut out = Output::new(&mut buf, limit);
    write(&mut out)?;
    Ok(buf)
}

/// Reads a whole message with `read`, refusing bytes left after it.
///
/// # Errors
///
/// As `read`; [`WireError::Malformed`] for trailing bytes.
pub fn decode<T>(
    bytes: &[u8],
    what: &'static str,
    read: impl FnOnce(&mut Input<'_>) -> Result<T, WireError>,
) -> Result<T, WireError> {
    let mut input = Input::new(bytes);
    let value = read(&mut input)?;
    input.finish(what)?;
    Ok(value)
}

/// `readList(DiscoveryNode::new)`.
fn read_nodes(input: &mut Input<'_>, what: &'static str) -> Result<Vec<DiscoveryNode>, WireError> {
    // A node is at least five empty strings, an address and a few counts.
    let count = input.count(16, what)?;
    // ALLOC: at most one node per 16 remaining input bytes (checked by `count`).
    let mut nodes = Vec::with_capacity(count);
    for _ in 0..count {
        nodes.push(DiscoveryNode::read(input)?);
    }
    Ok(nodes)
}

/// `writeList` of nodes, each by `DiscoveryNode.writeTo` (no attributes at
/// this version).
fn write_nodes(out: &mut Output<'_>, nodes: &[DiscoveryNode]) -> Result<(), WireError> {
    out.count(nodes.len())?;
    for node in nodes {
        node.write(out, false)?;
    }
    Ok(())
}

/// `readOptionalWriteable`'s presence flag.
fn optional<T>(
    input: &mut Input<'_>,
    what: &'static str,
    read: impl FnOnce(&mut Input<'_>) -> Result<T, WireError>,
) -> Result<Option<T>, WireError> {
    if input.bool(what)? {
        Ok(Some(read(input)?))
    } else {
        Ok(None)
    }
}
