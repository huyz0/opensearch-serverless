//! A per-request index namespace: a hook that runs after authorization and
//! before the handler, and the map it may set so every index name the request
//! carries is read through one function
//! ([ADR 0180](../../../docs/adr/0180-dashboards-tenants-are-isolated-by-a-request-namespace.md)).

use std::borrow::Cow;
use std::sync::Arc;

use crate::error::RestError;
use crate::request::Request;

/// Maps the index names one request carries.
pub trait IndexMap: Send + Sync + std::fmt::Debug {
    /// The name `name` stands for in this request, or a refusal when the
    /// request may not name it.
    ///
    /// # Errors
    ///
    /// A refusal the request is answered with.
    fn map<'n>(&self, name: &'n str) -> Result<Cow<'n, str>, RestError>;
}

/// Runs once per routed, authorized request just before its handler.
pub trait RequestHook: Send + Sync {
    /// May set a namespace on `req` ([`Request::set_index_map`]) or refuse it.
    ///
    /// # Errors
    ///
    /// A refusal the request is answered with; the handler does not run.
    fn before(&self, req: &mut Request<'_>) -> Result<(), RestError>;
}

/// A shared index map, as a request holds it.
pub type Held = Arc<dyn IndexMap>;

impl crate::router::Router {
    /// Runs `hook` on each authorized request just before its handler.
    #[must_use]
    pub fn with_request_hook(mut self, hook: Arc<dyn RequestHook>) -> Self {
        self.hook = Some(hook);
        self
    }

    /// Runs the request hook, if one is set.
    pub(crate) fn run_hook(&self, req: &mut Request<'_>) -> Result<(), RestError> {
        self.hook.as_deref().map_or(Ok(()), |h| h.before(req))
    }
}
