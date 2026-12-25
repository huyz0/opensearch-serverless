//! The coordination actions a Java cluster manager and its peers send a
//! member: each request is handed to the follower's thread with the means
//! to answer it later, so a transport worker never waits on the follower.

use std::sync::mpsc::{SyncSender, TrySendError};

use oss_transport::exception::RemoteException;
use oss_transport::server::{Defer, Handler, Handlers, Request};
use oss_transport::stream::Output;

use super::driver::Event;

/// Hands a request to the follower's thread.
struct ToFollower(SyncSender<Event>);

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
        let Some(later) = defer.take() else {
            return Err(RemoteException::rejected(
                "too many coordination answers waiting",
            ));
        };
        let event = Event::Request {
            // ALLOC: one action name and one message a coordination request.
            action: request.action.to_owned(),
            body: request.message.to_vec(),
            later,
        };
        match self.0.try_send(event) {
            Ok(()) => Ok(()),
            Err(
                TrySendError::Full(Event::Request { later, .. })
                | TrySendError::Disconnected(Event::Request { later, .. }),
            ) => {
                later.fail(RemoteException::rejected(
                    "the coordination thread is busy or stopped",
                ));
                Ok(())
            }
            Err(_) => Ok(()),
        }
    }
}

/// The handlers of every action the follower answers.
pub(crate) fn handlers(events: &SyncSender<Event>) -> Handlers {
    let mut handlers = Handlers::new();
    for action in oss_stock_coordination::actions::ANSWERED {
        handlers.insert(
            action.to_owned(),
            std::sync::Arc::new(ToFollower(events.clone())),
        );
    }
    handlers
}
