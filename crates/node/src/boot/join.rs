//! What a node does once it has enrolled: read the fleet, then tell it.

use std::sync::Arc;

use oss_cluster::lease::Membership;
use oss_transport::auth::Authenticator;
use oss_transport::client::Client;

use super::BootError;
use super::support::Held;
use crate::departed::Departed;
use crate::handlers::{Duplicate, Registry};
use crate::lease_announce::{
    ANNOUNCE_GAP, AnnounceHandler, Announcer, Fleet, LeaveHandler, ReadClock,
};

/// When the joiner tells a peer again that did not answer: a peer still
/// starting, a lost message, a slow call.
const ANNOUNCE_RETRIES: [std::time::Duration; 2] = [
    std::time::Duration::from_secs(1),
    std::time::Duration::from_secs(3),
];

/// Has the node answer a peer's announce and leave. Returns the clock of the
/// reads it makes, which the membership provider's refreshes share, and the set
/// of processes the node places no shard on, filled by the answers to a leave.
///
/// # Errors
///
/// [`Duplicate`] when an action has a handler.
pub(super) fn register(
    registry: &mut Registry,
    membership: &Arc<Membership>,
    (client, auth, config): (&Arc<Client>, &Arc<Authenticator>, &super::NodeConfig),
) -> Result<(Arc<ReadClock>, Arc<Departed>), BootError> {
    let cluster = |e: Duplicate| BootError::Cluster(e.to_string());
    let clock = Arc::new(ReadClock::default());
    let handler = AnnounceHandler::sharing(
        Arc::clone(membership) as Arc<dyn Fleet>,
        ANNOUNCE_GAP,
        Arc::clone(&clock),
    );
    registry
        .add(AnnounceHandler::ACTION, handler)
        .map_err(cluster)?;
    let departed = Arc::<Departed>::default();
    registry
        .add(LeaveHandler::ACTION, LeaveHandler(Arc::clone(&departed)))
        .map_err(cluster)?;
    registry
        .add(
            crate::lease_view::ViewHandler::ACTION,
            crate::lease_view::ViewHandler(Arc::clone(membership)),
        )
        .map_err(cluster)?;
    registry
        .add(
            super::heartbeat::HeartbeatHandler::ACTION,
            super::heartbeat::HeartbeatHandler(Arc::clone(membership)),
        )
        .map_err(cluster)?;
    registry
        .add(
            super::heartbeat::DeadHandler::ACTION,
            super::heartbeat::DeadHandler(Arc::clone(membership), Some(Arc::clone(client))),
        )
        .map_err(cluster)?;
    let wire = Arc::new(super::heartbeat::wire::Wire::new(
        client,
        auth,
        &config.node_id,
    ));
    registry
        .add(
            super::heartbeat::ProbeHandler::ACTION,
            super::heartbeat::ProbeHandler::new(Arc::clone(membership), wire),
        )
        .map_err(cluster)?;
    Ok((clock, departed))
}

/// Tells every peer the node is leaving; run before it stops serving.
pub type Farewell = Box<dyn Fn() -> usize + Send + Sync>;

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
) -> Result<Farewell, BootError> {
    let _ = membership.refresh();
    let announcer = Arc::new(Announcer::new(
        client,
        Arc::clone(auth),
        Held(Arc::clone(membership)),
        node_id,
        ephemeral_id,
    ));
    let joining = Arc::clone(&announcer);
    std::thread::Builder::new()
        .name("lease-announce".to_owned())
        .spawn(move || {
            joining.announce(&ANNOUNCE_RETRIES);
        })
        .map_err(|e| BootError::Cluster(format!("lease announce thread: {e}")))?;
    Ok(Box::new(move || announcer.leave()))
}
