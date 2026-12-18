//! The MAC guard: a handler that verifies each request before the one it
//! wraps runs, for an answer now or one sent later.

use std::sync::Arc;

use super::{Authenticator, MAC_HEADER};
use crate::exception::RemoteException;
use crate::server::{Defer, Handler, Request};
use crate::stream::Output;

/// A handler that verifies each request's MAC before the inner one runs.
pub struct Guarded<H> {
    auth: Arc<Authenticator>,
    inner: H,
    /// Whether a request is accepted once only (the replay cache).
    once: bool,
}

impl<H> Guarded<H> {
    /// Guards `inner` with `auth`.
    pub fn new(auth: Arc<Authenticator>, inner: H) -> Self {
        Self {
            auth,
            inner,
            once: true,
        }
    }

    /// Guards `inner` with `auth`, accepting a request again within the
    /// window ([`Authenticator::verify_redelivery_safe`]): only for a
    /// handler that takes a redelivered request as the network's duplicate,
    /// such as a Raft replica message, whose rate would otherwise fill the
    /// replay cache every other action needs.
    pub fn redelivery_safe(auth: Arc<Authenticator>, inner: H) -> Self {
        Self {
            auth,
            inner,
            once: false,
        }
    }

    fn verify(&self, request: &Request<'_>) -> Result<(), RemoteException> {
        let header = request.variable.header(MAC_HEADER);
        let headers = &request.variable.request_headers;
        if self.once {
            self.auth
                .verify(request.action, request.message, header, headers)
        } else {
            self.auth
                .verify_redelivery_safe(request.action, request.message, header, headers)
        }
    }
}

impl<H: Handler> Handler for Guarded<H> {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        self.verify(request)?;
        self.inner.handle(request, out)
    }

    fn handle_or_defer(
        &self,
        request: &Request<'_>,
        out: &mut Output<'_>,
        defer: Defer<'_>,
    ) -> Result<(), RemoteException> {
        self.verify(request)?;
        self.inner.handle_or_defer(request, out, defer)
    }
}
