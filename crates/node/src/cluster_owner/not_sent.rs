//! A forward that sent nothing to an owner that did not answer
//! (docs/specs/host-loss-writes): the group reached no one, so the write
//! hold may place it again on the shard's next owner.

use oss_transport::client::CallError;
use oss_writer::bulk::{ItemResult, Planned};

use super::OWNER_GONE;
use super::wire::failed_all;
use crate::forward::ForwardError;

/// What a forward's failure ends with when the owner refused the connection:
/// the group reached no one, so it may be sent again.
pub(crate) const REFUSED_MARK: &str = "[serverless:refused]";

/// What a forward's failure ends with when the owner's host could not be
/// reached (the connect or its handshakes timed out, or the host or network
/// is unreachable) before any byte of the request was sent: the group
/// reached no one, so it may be sent again.
pub(crate) const UNREACHED_MARK: &str = "[serverless:unreached]";

/// The group's answer for a forward that sent nothing: an owner whose lease
/// ran out by this node's clock, or whose host did not answer. A lost host
/// gives no refusal to revoke on, and a lapsed owner is not marked departed
/// (a renewal under the same process brings it back): the group waits for
/// the view to name the next owner.
pub(super) fn failed(group: &[Planned<'_>], error: &ForwardError) -> Vec<ItemResult> {
    match error {
        ForwardError::Failed(CallError::Unreached) => failed_all(
            group,
            503,
            "unavailable_shards_exception",
            &format!("the forward failed: Unreached {UNREACHED_MARK}"),
        ),
        other => failed_all(group, 503, OWNER_GONE, &other.to_string()),
    }
}
