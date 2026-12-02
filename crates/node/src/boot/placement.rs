//! The placement prepare handler slot, and what fills it once the writer
//! role exists.

use std::sync::{Arc, OnceLock};

use oss_transport::actions::placement::PREPARE_ACTION;
use oss_transport::server::Handler;

use super::BootError;
use crate::boot::transport::Late;

/// The handler slot `PREPARE_ACTION` is registered with, empty until
/// [`wire`].
pub(super) fn register(
    registry: &mut crate::handlers::Registry,
) -> Result<Arc<OnceLock<Arc<dyn Handler>>>, BootError> {
    let late = Late::default();
    let slot = late.slot();
    registry
        .add(PREPARE_ACTION, late)
        .map_err(|e| BootError::Cluster(e.to_string()))?;
    Ok(slot)
}

/// Answers placement prepares from the assembled writer role.
pub(super) fn wire(assembled: &crate::assemble::Assembled, slot: &OnceLock<Arc<dyn Handler>>) {
    slot.set(Arc::new(crate::prepare_handler::PrepareHandler::new(
        Arc::clone(&assembled.role),
    )))
    .ok();
}
