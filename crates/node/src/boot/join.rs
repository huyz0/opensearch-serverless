//! What a node does once it has enrolled: read the fleet, then tell it.

use std::sync::Arc;

use oss_cluster::lease::Membership;
use oss_transport::auth::Authenticator;
use oss_transport::client::Client;

use super::BootError;
use super::support::Held;
use crate::handlers::{Duplicate, Registry};
use crate::lease_announce::{ANNOUNCE_GAP, AnnounceHandler, Announcer, Fleet, ReadClock};

/// When the joiner tells a peer again that did not answer: a peer still
/// starting, a lost message, a slow call.
const ANNOUNCE_RETRIES: [std::time::Duration; 2] = [
    std::time::Duration::from_secs(1),
    std::time::Duration::from_secs(3),
];

/// Has the node answer a peer's announce, and returns the clock of the reads
/// it makes, which the membership provider's refreshes share.
///
/// # Errors
///
/// [`Duplicate`] when the action has a handler.
pub(super) fn register(
    registry: &mut Registry,
    membership: &Arc<Membership>,
) -> Result<Arc<ReadClock>, BootError> {
    let clock = Arc::new(ReadClock::default());
    let handler = AnnounceHandler::sharing(
        Arc::clone(membership) as Arc<dyn Fleet>,
        ANNOUNCE_GAP,
        Arc::clone(&clock),
    );
    registry
        .add(AnnounceHandler::ACTION, handler)
        .map_err(|e: Duplicate| BootError::Cluster(e.to_string()))?;
    Ok(clock)
}

/// Reads the fleet's leases once, so the node knows its peers before the
/// first period passes, then tells them it is here on a thread of its own: a
/// slow peer never delays start-up, and one that misses the announce reads at
/// its next period.
pub(super) fn announce(
    membership: &Arc<Membership>,
    client: Arc<Client>,
    auth: &Arc<Authenticator>,
    node_id: &str,
    ephemeral_id: &str,
) -> Result<(), BootError> {
    let _ = membership.refresh();
    let announcer = Announcer::new(
        client,
        Arc::clone(auth),
        Held(Arc::clone(membership)),
        node_id,
        ephemeral_id,
    );
    std::thread::Builder::new()
        .name("lease-announce".to_owned())
        .spawn(move || {
            announcer.announce(&ANNOUNCE_RETRIES);
        })
        .map(drop)
        .map_err(|e| BootError::Cluster(format!("lease announce thread: {e}")))
}
