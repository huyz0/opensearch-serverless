//! The relayed asynchronous search call's handler slot, and what fills it
//! once the node is assembled.

use std::sync::{Arc, OnceLock};

use oss_cluster::lease::Membership;
use oss_transport::actions::async_search::ASYNC_SEARCH_ACTION;
use oss_transport::actions::insights::INSIGHTS_ACTION;
use oss_transport::auth::Authenticator;
use oss_transport::client::Client;
use oss_transport::server::Handler;

use super::BootError;
use crate::boot::transport::Late;

/// The handler slots the relayed calls are registered with, empty until
/// [`wire`].
pub(super) struct Slots {
    search: Arc<OnceLock<Arc<dyn Handler>>>,
    insights: Arc<OnceLock<Arc<dyn Handler>>>,
}

/// Registers the relayed asynchronous search call and the peer insights
/// call, each with a slot [`wire`] fills.
pub(super) fn register(registry: &mut crate::handlers::Registry) -> Result<Slots, BootError> {
    let slot = || {
        let late = Late::default();
        (late.slot(), late)
    };
    let (search, late) = slot();
    registry
        .add(ASYNC_SEARCH_ACTION, late)
        .map_err(|e| BootError::Cluster(e.to_string()))?;
    let (insights, late) = slot();
    registry
        .add(INSIGHTS_ACTION, late)
        .map_err(|e| BootError::Cluster(e.to_string()))?;
    Ok(Slots { search, insights })
}

/// Answers relayed calls from this node's own searches, and sends an id of
/// another node to that node. A node with the setting off leaves the slot
/// empty.
pub(super) fn wire(
    assembled: &crate::assemble::Assembled,
    slots: &Slots,
    client: &Arc<Client>,
    auth: &Arc<Authenticator>,
    membership: &Arc<Membership>,
) {
    use super::support::Held;
    let slot = &slots.search;
    // Every node answers a peer's top queries, and asks the others for the
    // cluster-wide answer.
    slots
        .insights
        .set(Arc::new(
            crate::search::insights_forward::InsightsHandler::new(
                Arc::clone(&assembled.search) as _
            ),
        ))
        .ok();
    assembled.search.set_insight_peers(Arc::new(
        crate::search::insights_forward::InsightsForwarder::new(
            Arc::clone(client),
            Arc::clone(auth),
            Held(Arc::clone(membership)),
        ),
    ));
    let Some(service) = &assembled.async_search else {
        return;
    };
    slot.set(Arc::new(crate::async_search::AsyncSearchHandler::new(
        Arc::clone(service),
    )))
    .ok();
    service.set_relay(Arc::new(crate::async_search::AsyncSearchForwarder::new(
        Arc::clone(client),
        Arc::clone(auth),
        Held(Arc::clone(membership)),
    )));
}
