//! The placement handler slots (prepare, and the word that a head was
//! handed over), and what fills them once the writer role exists.

use std::sync::{Arc, OnceLock};

use oss_transport::actions::placement::{HANDED_ACTION, PREPARE_ACTION};
use oss_transport::server::Handler;

use super::BootError;
use crate::boot::transport::Late;

/// The slots the placement actions are registered with, empty until
/// [`wire`].
pub(super) struct Slots {
    prepare: Arc<OnceLock<Arc<dyn Handler>>>,
    handed: Arc<OnceLock<Arc<dyn Handler>>>,
}

/// Registers `PREPARE_ACTION` and `HANDED_ACTION` with empty slots.
pub(super) fn register(registry: &mut crate::handlers::Registry) -> Result<Slots, BootError> {
    let mut slot = |action: &str| {
        let late = Late::default();
        let slot = late.slot();
        registry
            .add(action, late)
            .map_err(|e| BootError::Cluster(e.to_string()))?;
        Ok::<_, BootError>(slot)
    };
    Ok(Slots {
        prepare: slot(PREPARE_ACTION)?,
        handed: slot(HANDED_ACTION)?,
    })
}

/// Answers placement prepares and hand-overs from the assembled writer role.
pub(super) fn wire(assembled: &crate::assemble::Assembled, slots: &Slots, node_id: &str) {
    slots
        .prepare
        .set(Arc::new(crate::prepare_handler::PrepareHandler::new(
            Arc::clone(&assembled.role),
            node_id,
        )))
        .ok();
    slots
        .handed
        .set(Arc::new(crate::prepare_handler::HandedHandler::new(
            Arc::clone(&assembled.role),
        )))
        .ok();
}
