//! The placement handler slots (prepare, and the word that a head was
//! handed over), the slot of a migration's count of a target shard, and
//! what fills them once the writer role exists.

use std::sync::{Arc, OnceLock};

use oss_transport::actions::leader_poll::LEADER_POLL_ACTION;
use oss_transport::actions::migrate::{
    ADOPT_ACTION, COUNT_ACTION, FOLLOW_NUDGE_ACTION, IDS_ACTION, NUDGE_ACTION,
};
use oss_transport::actions::placement::{HANDED_ACTION, PREPARE_ACTION};
#[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
use oss_transport::actions::slot_seal::SEAL_ACTION;
use oss_transport::server::Handler;

use super::BootError;
use crate::boot::transport::Late;

/// The slots the placement actions are registered with, empty until
/// [`wire`].
pub(super) struct Slots {
    prepare: Arc<OnceLock<Arc<dyn Handler>>>,
    handed: Arc<OnceLock<Arc<dyn Handler>>>,
    count: Arc<OnceLock<Arc<dyn Handler>>>,
    ids: Arc<OnceLock<Arc<dyn Handler>>>,
    nudge: Arc<OnceLock<Arc<dyn Handler>>>,
    adopt: Arc<OnceLock<Arc<dyn Handler>>>,
    follow: Arc<OnceLock<Arc<dyn Handler>>>,
    leader_poll: Arc<OnceLock<Arc<dyn Handler>>>,
    #[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
    seal: Arc<OnceLock<Arc<dyn Handler>>>,
}

/// Registers `PREPARE_ACTION`, `HANDED_ACTION`, `COUNT_ACTION`, `IDS_ACTION`, `NUDGE_ACTION`,
/// `ADOPT_ACTION`, `FOLLOW_NUDGE_ACTION`, `LEADER_POLL_ACTION` and `SEAL_ACTION` with empty
/// slots.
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
        count: slot(COUNT_ACTION)?,
        ids: slot(IDS_ACTION)?,
        nudge: slot(NUDGE_ACTION)?,
        adopt: slot(ADOPT_ACTION)?,
        follow: slot(FOLLOW_NUDGE_ACTION)?,
        leader_poll: slot(LEADER_POLL_ACTION)?,
        #[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
        seal: slot(SEAL_ACTION)?,
    })
}

/// Answers placement prepares, hand-overs and migration counts from the
/// assembled writer role.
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
    slots
        .count
        .set(Arc::new(crate::writer::migrate::count::CountHandler::new(
            Arc::clone(&assembled.role),
        )))
        .ok();
    slots
        .ids
        .set(Arc::new(crate::writer::migrate::sweep::IdsHandler::new(
            Arc::clone(&assembled.role),
        )))
        .ok();
    slots
        .nudge
        .set(Arc::new(crate::writer::migrate::nudge::NudgeHandler::new(
            Arc::clone(&assembled.role),
        )))
        .ok();
    slots
        .adopt
        .set(Arc::new(crate::writer::migrate::nudge::AdoptHandler::new(
            Arc::clone(&assembled.role),
        )))
        .ok();
    slots
        .follow
        .set(Arc::new(
            crate::writer::migrate::nudge::FollowNudgeHandler::new(Arc::clone(&assembled.role)),
        ))
        .ok();
    slots
        .leader_poll
        .set(Arc::new(
            crate::writer::migrate::nudge::LeaderPollHandler::new(Arc::clone(&assembled.role)),
        ))
        .ok();
    // A slot move's seal is only asked by full route nodes, which hold
    // every role.
    #[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
    slots
        .seal
        .set(Arc::new(
            crate::writer::migrate::moving_ask::SealHandler::new(Arc::clone(&assembled.role)),
        ))
        .ok();
}
