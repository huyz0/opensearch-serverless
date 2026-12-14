//! The forwarded task call's handler slot, and what fills it once the node is
//! assembled.

use std::sync::{Arc, OnceLock};

use oss_transport::actions::tasks::{
    TASK_DELETE_RESULT_ACTION, TASKS_ACTION, bulk_cancel::BULK_CANCEL_ACTION,
};
use oss_transport::auth::Authenticator;
use oss_transport::client::Client;
use oss_transport::server::Handler;

use super::BootError;
use crate::boot::transport::Late;
use oss_cluster::lease::Membership;

/// The handler slot `TASKS_ACTION` is registered with, empty until
/// [`wire`].
pub(super) fn register(
    registry: &mut crate::handlers::Registry,
) -> Result<Arc<OnceLock<Arc<dyn Handler>>>, BootError> {
    let late = Late::default();
    let slot = late.slot();
    registry
        .add(TASKS_ACTION, late.clone())
        .and_then(|()| registry.add(TASK_DELETE_RESULT_ACTION, late.clone()))
        .and_then(|()| registry.add(BULK_CANCEL_ACTION, late))
        .map_err(|e| BootError::Cluster(e.to_string()))?;
    Ok(slot)
}

/// Answers forwarded task calls from this node's tasks, and sends a task id
/// of another node to that node.
#[cfg(feature = "coordinator")]
pub(super) fn wire(
    assembled: &crate::assemble::Assembled,
    slot: &OnceLock<Arc<dyn Handler>>,
    client: &Arc<Client>,
    auth: &Arc<Authenticator>,
    membership: &Arc<Membership>,
) {
    use super::support::Held;
    slot.set(Arc::new(crate::by_query::TaskHandler::new(Arc::clone(
        &assembled.tasks,
    ))))
    .ok();
    assembled.tasks.set_searches(assembled.search.live_tasks());
    assembled
        .tasks
        .set_forward(Arc::new(crate::by_query::TaskForwarder::new(
            Arc::clone(client),
            Arc::clone(auth),
            Held(Arc::clone(membership)),
        )));
}

/// Applies the task settings the node starts with: the longest a wait is held
/// and the most running tasks one user holds.
#[cfg(feature = "coordinator")]
pub(super) fn limits(assembled: &crate::assemble::Assembled, config: &super::NodeConfig) {
    crate::by_query::set_wait_max_secs(config.plugins.tasks_wait_max_secs);
    assembled.tasks.set_per_owner_max(
        usize::try_from(config.plugins.tasks_per_owner_max).unwrap_or(usize::MAX),
    );
}

/// Without the coordinator role there are no task limits to apply.
#[cfg(not(feature = "coordinator"))]
pub(super) fn limits(_: &crate::assemble::Assembled, _: &super::NodeConfig) {}

/// Without the coordinator role a node keeps no tasks, so the slot stays empty.
#[cfg(not(feature = "coordinator"))]
pub(super) fn wire(
    _: &crate::assemble::Assembled,
    _: &OnceLock<Arc<dyn Handler>>,
    _: &Arc<Client>,
    _: &Arc<Authenticator>,
    _: &Arc<Membership>,
) {
}
