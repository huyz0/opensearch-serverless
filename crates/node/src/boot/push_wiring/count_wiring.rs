//! Starts the count watch at boot: the writer's handler for the owner's
//! watch, the thread that carries its reports to the owner of the index, and
//! the writer role's hooks.

use std::sync::{Arc, OnceLock};

use oss_cluster::lease::Membership;
use oss_transport::actions::threshold::{ThresholdRequest, ThresholdResponse};
use oss_transport::frame::VariableHeader;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};
use oss_transport::version::WireVersion;

use crate::boot::BootError;
use crate::boot::ism_loop::Slot;
use crate::ism_watch::{
    CountWatch, LocalAnswer, LocalWatch, QueuedReporter, Sending, TransportThresholdLink,
    TransportWatchLink, WatchHandler,
};

/// The owner on this node, reached through the handler `ism_loop` sets once
/// the scheduler exists.
struct ThroughSlot(Arc<OnceLock<Arc<dyn Handler>>>);

impl LocalAnswer for ThroughSlot {
    fn answer(&self, request: &ThresholdRequest, _: i64) -> ThresholdResponse {
        // Asked again at the next commit: no scheduler yet, or no answer.
        let again = ThresholdResponse {
            settled: false,
            next: request.docs.saturating_add(1),
        };
        let Some(handler) = self.0.get() else {
            return again;
        };
        let mut message = Vec::new();
        if request
            .write(&mut Output::new(&mut message, 64 << 10))
            .is_err()
        {
            return again;
        }
        let variable = VariableHeader::default();
        let asked = Request {
            action: oss_transport::actions::threshold::THRESHOLD_ACTION,
            variable: &variable,
            message: &message,
            version: WireVersion::SHELL,
        };
        let mut answer = Vec::new();
        match handler.handle(&asked, &mut Output::new(&mut answer, 4096)) {
            Ok(()) => ThresholdResponse::read(&mut Input::new(&answer)).unwrap_or(again),
            Err(_) => again,
        }
    }
}

/// This node's writer, reached through the watch action's handler.
struct WatchThroughSlot(Arc<OnceLock<Arc<dyn Handler>>>);

impl LocalWatch for WatchThroughSlot {
    fn watch(&self, request: &oss_transport::actions::watch::WatchRequest) -> bool {
        let Some(handler) = self.0.get() else {
            return false;
        };
        let mut message = Vec::new();
        if request
            .write(&mut Output::new(&mut message, 64 << 10))
            .is_err()
        {
            return false;
        }
        let variable = VariableHeader::default();
        let asked = Request {
            action: oss_transport::actions::watch::WATCH_ACTION,
            variable: &variable,
            message: &message,
            version: WireVersion::SHELL,
        };
        let mut answer = Vec::new();
        handler
            .handle(&asked, &mut Output::new(&mut answer, 4096))
            .is_ok()
    }
}

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Starts the count watch on this node and sets the handler of its action.
pub(super) fn wire(
    assembled: &crate::assemble::Assembled,
    (watch_slot, threshold): (&Arc<OnceLock<Arc<dyn Handler>>>, &Slot),
    (client, auth): (
        &Arc<oss_transport::client::Client>,
        &Arc<oss_transport::auth::Authenticator>,
    ),
    (membership, self_id): (&Arc<Membership>, &str),
) -> Result<(), BootError> {
    let local = Arc::new(OnceLock::new());
    local
        .set(Arc::new(ThroughSlot(Arc::clone(&threshold.handler))) as Arc<dyn LocalAnswer>)
        .ok();
    let cell = Arc::new(OnceLock::new());
    let reporter = QueuedReporter::start(Sending {
        leases: Arc::clone(membership) as _,
        link: Arc::new(TransportThresholdLink::new(
            Arc::clone(client),
            Arc::clone(auth),
        )),
        self_id: self_id.to_owned(),
        local,
        watch: Arc::clone(&cell),
        clock: || i64::try_from(now_millis()).unwrap_or(i64::MAX),
    })
    .map_err(|e| BootError::Cluster(format!("count report thread: {e}")))?;
    let watch = Arc::new(CountWatch::new(Arc::new(reporter), now_millis));
    cell.set(Arc::clone(&watch)).ok();
    let handler = WatchHandler::new(Arc::clone(&watch), Arc::clone(&assembled.role) as _);
    watch_slot.set(Arc::new(handler)).ok();
    // The owner, on a node that runs the runner, tells writers through these.
    threshold
        .watching
        .set((
            Arc::new(TransportWatchLink::new(
                Arc::clone(client),
                Arc::clone(auth),
            )),
            Arc::new(WatchThroughSlot(Arc::clone(watch_slot))),
        ))
        .ok();
    assembled.role.set_count_watch(watch);
    Ok(())
}
