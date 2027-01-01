//! The coordination actions a Java cluster manager and its peers send a
//! member: each request is handed to the follower's thread with the means
//! to answer it later, so a transport worker never waits on the follower.

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc::{SyncSender, TrySendError};

use oss_transport::exception::RemoteException;
use oss_transport::server::{Defer, Handler, Handlers, Request};
use oss_transport::stream::Output;

use super::driver::{Event, Held};

/// Hands a request to the follower's thread, its body copied and counted
/// against `bound` waiting there: its bytes, and at least `least` of them,
/// or with `each` set, one a request.
struct ToFollower {
    events: SyncSender<Event>,
    queued: Arc<AtomicUsize>,
    bound: usize,
    least: usize,
    each: bool,
}

/// The most pending tasks requests waiting for the follower's thread at
/// once, so a burst of them cannot take the room joins and checks need.
pub(crate) const PENDING_AT_ONCE: usize = 16;
/// The bytes of metadata changes waiting for the follower's thread, kept
/// apart as the pending tasks requests are; each counts at least
/// `ADMIN_BYTES / ADMIN_AT_ONCE`.
const ADMIN_BYTES: usize = 4 << 20;
/// The most metadata changes waiting at once: an eighth of the inbox.
pub(crate) const ADMIN_AT_ONCE: usize = 128;

impl Handler for ToFollower {
    fn handle(&self, _: &Request<'_>, _: &mut Output<'_>) -> Result<(), RemoteException> {
        Err(RemoteException::rejected("answered only later"))
    }

    fn handle_or_defer(
        &self,
        request: &Request<'_>,
        _: &mut Output<'_>,
        mut defer: Defer<'_>,
    ) -> Result<(), RemoteException> {
        let size = if self.each {
            1
        } else {
            request.message.len().max(self.least)
        };
        let Some(held) = Held::take(&self.queued, size, self.bound) else {
            oss_obs::warn!(
                "stock coordination requests at their byte bound",
                action = request.action
            );
            return Err(RemoteException::rejected(
                "too many coordination request bytes waiting",
            ));
        };
        let Some(later) = defer.take() else {
            return Err(RemoteException::rejected(
                "too many coordination answers waiting",
            ));
        };
        let event = Event::Request {
            // ALLOC: one action name and one body a request, the bodies
            // bounded by `bound` bytes while they wait.
            action: request.action.to_owned(),
            body: request.message.to_vec(),
            later,
            held,
        };
        match self.events.try_send(event) {
            Ok(()) => {}
            Err(
                TrySendError::Full(Event::Request { later, .. })
                | TrySendError::Disconnected(Event::Request { later, .. }),
            ) => {
                oss_obs::warn!(
                    "stock coordination queue full or stopped",
                    action = request.action
                );
                later.fail(RemoteException::rejected(
                    "the coordination thread is busy or stopped",
                ));
            }
            Err(_) => {}
        }
        Ok(())
    }
}

/// The handlers of every action the follower answers, and on an eligible
/// member of joins, shard reports, the pending tasks list and index deletes,
/// which its standing machine takes;
/// the bodies waiting for it bounded by `bound` bytes.
pub(crate) fn handlers(events: &SyncSender<Event>, bound: usize, eligible: bool) -> Handlers {
    let to_follower = Arc::new(ToFollower {
        events: events.clone(),
        queued: Arc::new(AtomicUsize::new(0)),
        bound,
        least: 0,
        each: false,
    });
    let mut handlers = Handlers::new();
    let led: &[&str] = if eligible {
        &[
            oss_stock_coordination::actions::JOIN,
            oss_stock_wire::cluster_shard::actions::STARTED,
            oss_stock_wire::cluster_shard::actions::FAILURE,
            oss_stock_wire::mapping::actions::AUTO_PUT,
        ]
    } else {
        &[]
    };
    for action in oss_stock_coordination::actions::ANSWERED
        .into_iter()
        .chain(led.iter().copied())
    {
        handlers.insert(
            action.to_owned(),
            Arc::clone(&to_follower) as Arc<dyn Handler>,
        );
    }
    if eligible {
        let pending = ToFollower {
            events: events.clone(),
            queued: Arc::new(AtomicUsize::new(0)),
            bound: PENDING_AT_ONCE,
            least: 0,
            each: true,
        };
        let admin = ToFollower {
            events: events.clone(),
            queued: Arc::new(AtomicUsize::new(0)),
            bound: ADMIN_BYTES,
            least: ADMIN_BYTES / ADMIN_AT_ONCE,
            each: false,
        };
        handlers.insert(
            oss_stock_wire::index_delete::ACTION.to_owned(),
            Arc::new(admin) as Arc<dyn Handler>,
        );
        handlers.insert(
            oss_stock_wire::cluster_tasks::actions::PENDING.to_owned(),
            Arc::new(pending) as Arc<dyn Handler>,
        );
    }
    handlers
}
