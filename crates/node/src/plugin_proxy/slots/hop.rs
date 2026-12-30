//! The hop marker a route node sends with a request it forwards to the
//! serverless cluster that owns its names, and what the owner makes of it.
//!
//! The marker reads `<sender id>;<epoch>;<slots>/<separator>`. It can only
//! stop a forward or refuse a request: a marked request is never forwarded
//! again, so a request crosses at most one hop, and a node takes it as it
//! would take an unmarked one (the guard, the gain pause and the create
//! check all still apply). It vouches for nothing, so a client sending one
//! gains nothing.

use oss_format::SLOTS;
use oss_rest::{Exception, RestError};

use crate::settings::clusters_live::Mapped;

/// The exception type of an owner's answer that the slot moved; its
/// sender answers the client `503`, never a second hop.
pub(super) const MOVED: &str = "serverless_slot_moved_exception";
/// The longest marker read.
const MAX_MARKER: usize = 128;

/// The marker a request forwarded by `mapped`'s cluster carries.
pub(super) fn marker(mapped: &Mapped) -> String {
    let map = mapped.map();
    // ALLOC: one marker a forwarded request, under MAX_MARKER bytes.
    format!(
        "{};{};{SLOTS}/{}",
        mapped.this(),
        map.epoch(),
        map.separator()
    )
}

/// Whether a request marked `marker` and naming `names` is served here,
/// under `mapped` (`None` without a map).
///
/// # Errors
///
/// A marker that does not read, or that a node without a map is sent, or
/// whose slot count or separator differs, `400`; one from a later map
/// than this node's, `503` to retry; a name whose slot is not this
/// cluster's, `409` [`MOVED`].
pub(super) fn received(
    marker: &str,
    names: &[String],
    mapped: Option<&Mapped>,
) -> Result<(), RestError> {
    let Some(mapped) = mapped else {
        return Err(refused(
            "a request was forwarded here from another serverless cluster, and this cluster has no slot map",
        ));
    };
    let map = mapped.map();
    let mut parts = marker.split(';');
    let (Some(_sender), Some(epoch), Some(fingerprint), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(refused("the serverless hop marker does not read"));
    };
    let epoch = epoch.parse::<u64>().ok();
    if marker.len() > MAX_MARKER || epoch.is_none() {
        return Err(refused("the serverless hop marker does not read"));
    }
    let ours = fingerprint
        .split_once('/')
        .is_some_and(|(slots, sep)| slots.parse::<u16>() == Ok(SLOTS) && sep == map.separator());
    if !ours {
        return Err(refused(
            "the serverless hop marker's slot count or separator differs from this cluster's slot map",
        ));
    }
    if epoch.is_some_and(|e| e > map.epoch()) {
        // ALLOC: error path; one message.
        return Err(RestError::exception(
            503,
            Exception::new(
                "serverless_slot_unavailable_exception",
                "this cluster has not yet read the slot map the request was sent by; retry",
            ),
        ));
    }
    if names
        .iter()
        .any(|name| map.place_name(name).owner != mapped.this())
    {
        // ALLOC: error path; one message.
        return Err(RestError::exception(
            409,
            Exception::new(
                MOVED,
                "the request names an index whose slot this serverless cluster does not own",
            ),
        ));
    }
    Ok(())
}

fn refused(why: &'static str) -> RestError {
    RestError::exception(400, Exception::new("illegal_argument_exception", why))
}
