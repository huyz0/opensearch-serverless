//! A per-request index namespace: a hook that runs after authorization and
//! before the handler, and the map it may set so every index name the request
//! carries is read through one function
//! ([ADR 0180](../../../docs/adr/0180-dashboards-tenants-are-isolated-by-a-request-namespace.md)).

use std::borrow::Cow;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::error::RestError;
use crate::method::Method;
use crate::request::Request;
use crate::response::Response;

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

/// Says whether a request served here may name an index or alias that one
/// of its items (a bulk action, a multi get doc, a multi search header, a
/// multi term vectors doc) names: a name another serverless cluster holds
/// is refused item by item. Only requests a client sent are placed: a
/// [`crate::Local`] call runs no hook and carries none.
pub trait ItemPlace: Send + Sync + std::fmt::Debug {
    /// `Ok` when `name` may be served here.
    ///
    /// # Errors
    ///
    /// The item's refusal, with the status it is answered with.
    fn place(&self, name: &str) -> Result<(), (u16, crate::error::Exception)>;

    /// The serverless cluster that holds `name` when another one does;
    /// `None` when it is served here, as [`ItemPlace::place`] would allow.
    fn holder(&self, _name: &str) -> Option<String> {
        None
    }

    /// The tag a continuation id made here (a point in time's, and through
    /// it a scroll's) carries after its own characters, naming the
    /// serverless cluster that holds its view; `None` while ids carry none.
    fn tag(&self) -> Option<String> {
        None
    }

    /// Where a continuation id tagged `tag`, named by `req`, is served.
    ///
    /// # Errors
    ///
    /// The placement cannot be told now (`503`).
    fn continued(&self, _req: &Request<'_>, _tag: &str) -> Result<Continued, RestError> {
        Ok(Continued::Here)
    }

    /// Sends `req`, its body already read as `body`, to the serverless
    /// cluster `tag` names, and that cluster's answer back to `resp`.
    ///
    /// # Errors
    ///
    /// The request could not be sent, or its answer not relayed.
    fn send_on(
        &self,
        _req: &mut Request<'_>,
        _resp: &mut Response<'_>,
        _tag: &str,
        _body: Vec<u8>,
    ) -> Result<(), RestError> {
        Err(RestError::illegal_argument(
            "this node sends no request to another serverless cluster",
        ))
    }

    /// The other serverless clusters a request listing every continuation
    /// (`_all`) asks too; none for a request another cluster sent here, or
    /// without a map.
    ///
    /// # Errors
    ///
    /// The map does not read, so who to ask is not known.
    fn others(&self, _req: &Request<'_>) -> Result<Vec<String>, RestError> {
        // ALLOC: empty; no allocation.
        Ok(Vec::new())
    }

    /// Asks the serverless cluster `tag` names `method path` with `body`, on
    /// `req`'s behalf (its credentials), and reads its answer whole.
    ///
    /// # Errors
    ///
    /// The question could not be sent, or its answer not read.
    fn ask(
        &self,
        _req: &mut Request<'_>,
        _tag: &str,
        _question: (Method, &str, &[u8]),
    ) -> Result<Asked, RestError> {
        Err(RestError::illegal_argument(
            "this node sends no request to another serverless cluster",
        ))
    }
}

/// What another serverless cluster answered a question: its status and
/// its body, read whole.
pub type Asked = (u16, Vec<u8>);

/// Where a tagged continuation id is served ([`ItemPlace::continued`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Continued {
    /// Here: the tag is this cluster's, or this node places nothing.
    Here,
    /// Nowhere: the tag names no cluster this node knows, or the request
    /// was already sent here by another cluster. It answers as a missing
    /// view.
    Gone,
    /// At the cluster the tag names ([`ItemPlace::send_on`]).
    Elsewhere,
}

/// A shared item placement, as a request holds it.
pub type Placer = Arc<dyn ItemPlace>;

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

/// Sees how every routed request was answered and how long it took, for a
/// node's own counters. It runs on the worker after the answer is built, so it
/// must take no lock and do no I/O.
pub trait RequestObserver: Send + Sync {
    /// The request's method, the pattern of the route that served it, the
    /// status it was answered with and the time the handler took.
    fn observed(&self, method: Method, pattern: &'static str, status: u16, elapsed: Duration);

    /// Called on the worker just before the handler runs. What it returns is
    /// held on that thread until `observed` has been called, so a scope it
    /// enters is still in place there.
    fn begin(&self, _method: Method, _pattern: &'static str) -> Option<Box<dyn std::any::Any>> {
        None
    }
}

/// A request's start and what the observer holds for it.
pub(crate) struct Began {
    at: Instant,
    _held: Option<Box<dyn std::any::Any>>,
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
    observer: Option<Arc<dyn RequestObserver>>,
    place: Option<Placer>,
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

    /// Places every item name a routed request's handler reads through
    /// `place` ([`Request::place_item`]).
    #[must_use]
    pub fn with_item_place(mut self, place: Placer) -> Self {
        self.hook.place = Some(place);
        self
    }

    /// Reports every routed request to `observer`.
    #[must_use]
    pub fn with_request_observer(mut self, observer: Arc<dyn RequestObserver>) -> Self {
        self.hook.observer = Some(observer);
        self
    }

    /// The clock reading a request starts at, when an observer is set.
    pub(crate) fn observe_start(&self, req: &Request<'_>) -> Option<Began> {
        self.hook.observer.as_ref().map(|o| Began {
            _held: o.begin(req.method, req.route.pattern()),
            at: Instant::now(),
        })
    }

    /// Tells the observer how `req` ended: the error's status, or the one sent.
    pub(crate) fn observe_end(
        &self,
        req: &Request<'_>,
        began: Option<Began>,
        result: &Result<(), RestError>,
        resp: &Response<'_>,
    ) {
        if let (Some(observer), Some(began)) = (&self.hook.observer, began) {
            let status = result
                .as_ref()
                .err()
                .map_or_else(|| resp.status(), RestError::status);
            observer.observed(req.method, req.route.pattern(), status, began.at.elapsed());
        }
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
        req.item_place.clone_from(&self.hook.place);
        self.hook
            .before
            .as_deref()
            .map_or(Ok(()), |h| h.before(req))
    }
}
