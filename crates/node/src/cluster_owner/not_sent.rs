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

/// What a forwarded item's failure ends with when its owner refused it with
/// 503: the wire carries no status, so the sender answers 503 too and a
/// client retries, rather than a 500.
pub(crate) const UNAVAILABLE_MARK: &str = "[serverless:unavailable]";

/// The reason an owner sends back for an item it failed with `status`: a
/// 503, and only a 503, ends with the unavailable mark. Any mark the reason
/// already ends with is dropped first: an onward forward's own (a refused or
/// unreached mark, or an unavailable one from the next owner), or text a
/// client's document put there, so a 400 never reads as a 503.
pub(crate) fn wire_reason(status: u16, reason: &str) -> String {
    let kept = without_marks(reason);
    if status == 503 {
        // ALLOC: one reason an item that failed.
        format!("{kept} {UNAVAILABLE_MARK}")
    } else {
        // ALLOC: one reason an item that failed.
        kept.to_owned()
    }
}

/// `reason` without the marks it ends with.
pub(crate) fn without_marks(reason: &str) -> &str {
    let mut kept = reason.trim_end();
    while let Some(rest) = [REFUSED_MARK, UNREACHED_MARK, UNAVAILABLE_MARK]
        .iter()
        .find_map(|mark| kept.strip_suffix(mark))
    {
        kept = rest.trim_end();
    }
    kept
}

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
