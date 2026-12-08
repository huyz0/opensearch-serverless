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

/// Runs once per handled request, after its answer is sent: sees the request
/// and the status it was answered with, and may not change either
/// ([ADR 0193](../../../docs/adr/0193-compliance-history-per-document-at-the-node-render-seams.md)).
pub trait ResponseHook: Send + Sync {
    /// Called with the handled request and the status sent (0 when none was).
    fn after(&self, req: &Request<'_>, status: u16);

    /// A tap that sees every body byte the handler writes for `req`, before
    /// any `filter_path` cuts it; none, and the body is not seen.
    fn tap(&self, _req: &Request<'_>) -> Option<Box<dyn BodyTap>> {
        None
    }
}

/// Sees a response body as the handler writes it; dropped when the response is.
pub trait BodyTap: Send {
    /// The next bytes of the body.
    fn feed(&mut self, data: &[u8]);
}

/// The hooks a router runs around its handlers.
#[derive(Default)]
pub(crate) struct Hooks {
    before: Option<Arc<dyn RequestHook>>,
    after: Option<Arc<dyn ResponseHook>>,
}

/// A shared index map, as a request holds it.
pub type Held = Arc<dyn IndexMap>;

impl crate::router::Router {
    /// Runs `hook` on each authorized request just before its handler.
    #[must_use]
    pub fn with_request_hook(mut self, hook: Arc<dyn RequestHook>) -> Self {
        self.hook.before = Some(hook);
        self
    }

    /// Runs `hook` on each handled request once it is answered.
    #[must_use]
    pub fn with_response_hook(mut self, hook: Arc<dyn ResponseHook>) -> Self {
        self.hook.after = Some(hook);
        self
    }

    /// The response hook's tap for `req`, if it gives one.
    pub(crate) fn tap_for(&self, req: &Request<'_>) -> Option<Box<dyn BodyTap>> {
        self.hook.after.as_ref().and_then(|hook| hook.tap(req))
    }

    /// Runs the response hook, if one is set.
    pub(crate) fn run_after(&self, req: &Request<'_>, status: u16) {
        if let Some(hook) = &self.hook.after {
            hook.after(req, status);
        }
    }

    /// Runs the request hook, if one is set.
    pub(crate) fn run_hook(&self, req: &mut Request<'_>) -> Result<(), RestError> {
        self.hook
            .before
            .as_deref()
            .map_or(Ok(()), |h| h.before(req))
    }
}
