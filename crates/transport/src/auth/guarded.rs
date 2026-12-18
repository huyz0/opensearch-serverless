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
}

impl<H> Guarded<H> {
    /// Guards `inner` with `auth`.
    pub fn new(auth: Arc<Authenticator>, inner: H) -> Self {
        Self { auth, inner }
    }

    fn verify(&self, request: &Request<'_>) -> Result<(), RemoteException> {
        self.auth.verify(
            request.action,
            request.message,
            request.variable.header(MAC_HEADER),
            &request.variable.request_headers,
        )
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
