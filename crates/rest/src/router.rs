//! Routes: a method, a path pattern and the query parameters a handler takes.
//!
//! Matching follows `RestController#tryAllHandlers` and
//! `PathTrie#retrieveAll` (server/src/main/java/org/opensearch/common/path/PathTrie.java)
//! at huyz0/OpenSearch@49f238ed:
//!
//! - a path splits on `/` like Java's `String#split`: the leading empty
//!   segment and trailing empty ones are dropped, inner empty ones kept;
//! - `{name}` matches any one segment and binds it, percent-decoded, as a
//!   parameter; an explicit segment beats a pattern at the same position, and
//!   an earlier explicit segment beats a later one;
//! - a path that matches routes of other methods only is answered 405 with
//!   `Allow`, `OPTIONS` on it 200 with `Allow`; a path nothing matches, 400.
//!
//! Ordinary routes are indexed in a segment trie, so a lookup costs the path's
//! segments and the few branches that match, not the route count (600 routes:
//! 8.5 us a scan before, see `router_bench`). A node holds its literal children
//! sorted for binary search, one parameter child, and the routes that end
//! there; the walk tries literals before the parameter, which is the
//! "explicit beats pattern, earlier beats later" rule. Walking allocates
//! nothing.

mod query_check;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::admission::SearchAdmission;
use crate::authorizer::Authorizer;
use crate::error::RestError;
use crate::guard::Guard;
use crate::method::{Method, MethodSet};
use crate::request::Request;
use crate::response::Response;

/// Serves one route.
pub trait Handler: Send + Sync {
    /// Handles `req`, writing the answer to `resp`. An error returned before
    /// the response starts is sent as its error body; after, the connection
    /// is closed, since the status line is already out.
    fn handle(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError>;
}

impl<F> Handler for F
where
    F: Fn(&mut Request<'_>, &mut Response<'_>) -> Result<(), RestError> + Send + Sync,
{
    fn handle(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        self(req, resp)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    Literal(&'static str),
    Param(&'static str),
}

/// One trie node: the routes ending here and the ways on.
#[derive(Default)]
struct Node {
    /// Literal children, sorted by segment.
    literals: Vec<(&'static str, usize)>,
    /// The `{name}` child.
    param: Option<usize>,
    /// Indices into `Router::routes` of routes ending at this node.
    ends: Vec<usize>,
}

/// One registered route.
pub(crate) struct Route {
    method: Method,
    pattern: &'static str,
    segments: Vec<Segment>,
    params: &'static [&'static str],
    defer_query_check: bool,
    handler: Arc<dyn Handler>,
    /// A prefix route: any method, any path under its segments, any parameter.
    prefix: bool,
    /// While this reads false the route is absent, as if never registered.
    gate: Option<Arc<AtomicBool>>,
    owner: Option<&'static str>,
}

impl std::fmt::Debug for Route {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Route")
            .field("method", &self.method)
            .field("pattern", &self.pattern)
            .finish_non_exhaustive()
    }
}

impl Route {
    fn live(&self) -> bool {
        self.gate.as_ref().is_none_or(|g| g.load(Ordering::Relaxed))
    }

    pub(crate) fn handler(&self) -> &dyn Handler {
        self.handler.as_ref()
    }

    /// The pattern as registered.
    pub(crate) fn pattern(&self) -> &'static str {
        self.pattern
    }

    /// Whether this is a prefix route.
    pub(crate) fn is_prefix(&self) -> bool {
        self.prefix
    }
}

/// A route that could not be registered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteError {
    /// The same method and path shape is already registered.
    Duplicate {
        /// The method.
        method: Method,
        /// The pattern registered second.
        pattern: &'static str,
    },
    /// A segment holds `{` or `}` without being one whole `{name}`.
    BadPattern(&'static str),
    /// More segments than [`MAX_SEGMENTS`].
    TooManySegments(&'static str),
}

/// The most segments a pattern may have.
pub const MAX_SEGMENTS: usize = 16;

/// The route table, built once at startup and shared by every worker.
#[derive(Default)]
pub struct Router {
    routes: Vec<Route>,
    /// The ordinary routes by segment; node 0 is the root (built on first use).
    trie: Vec<Node>,
    /// Prefix routes, tried only when no ordinary route has the path and method.
    prefixes: Vec<Route>,
    guard: Option<Arc<dyn Guard>>,
    authorizer: Option<Arc<dyn Authorizer>>,
    hook: Option<Arc<dyn crate::namespace::RequestHook>>,
    admission: Option<Arc<dyn SearchAdmission>>,
    cost: Option<Arc<dyn crate::cost::CostScope>>,
    trusted: Option<crate::trusted::TrustedSecret>,
    gate: Option<Arc<AtomicBool>>,
    owner: Option<&'static str>,
}

/// Where a path and method lead.
pub(crate) enum Resolved<'r> {
    /// A route; its path parameters are in the caller's list.
    Found(&'r Route),
    /// Routes match the path with other methods only.
    OtherMethods(MethodSet),
    /// Nothing matches the path.
    NotFound,
}

/// A bound path parameter: the route's name and the raw segment's range in
/// the path.
pub(crate) type PathParam = (&'static str, std::ops::Range<usize>);

impl Router {
    /// An empty table.
    pub fn new() -> Self {
        Self::default()
    }

    /// Gates the routes registered next on `gate` (`None` ends it): absent while false.
    #[must_use]
    pub fn gated(mut self, gate: Option<Arc<AtomicBool>>) -> Self {
        self.gate = gate;
        self
    }

    /// Registers a group of routes under `owner` and restores the previous
    /// owner afterward. Ownership is metadata and does not affect dispatch.
    ///
    /// # Errors
    ///
    /// Returns the registration error from `mount`.
    pub fn mount_for<E>(
        mut self,
        owner: &'static str,
        mount: impl FnOnce(Self) -> Result<Self, E>,
    ) -> Result<Self, E> {
        let previous = self.owner.replace(owner);
        let mut mounted = mount(self)?;
        mounted.owner = previous;
        Ok(mounted)
    }

    /// Puts `guard` in front of every request this router serves.
    #[must_use]
    pub fn with_guard(mut self, guard: Arc<dyn Guard>) -> Self {
        self.guard = Some(guard);
        self
    }

    /// Accepts a client-certificate subject from a front that holds `secret`.
    #[must_use]
    pub fn with_trusted_subject(mut self, secret: crate::trusted::TrustedSecret) -> Self {
        self.trusted = Some(secret);
        self
    }

    /// The secret a front must present, if one is set.
    pub(crate) fn trusted(&self) -> Option<&crate::trusted::TrustedSecret> {
        self.trusted.as_ref()
    }

    /// Puts `authorizer` between finding a route and running it.
    #[must_use]
    pub fn with_authorizer(mut self, authorizer: Arc<dyn Authorizer>) -> Self {
        self.authorizer = Some(authorizer);
        self
    }

    /// Runs `hook` on each authorized request just before its handler.
    #[must_use]
    pub fn with_request_hook(mut self, hook: Arc<dyn crate::namespace::RequestHook>) -> Self {
        self.hook = Some(hook);
        self
    }

    /// The request hook, if one is set.
    pub(crate) fn hook(&self) -> Option<&dyn crate::namespace::RequestHook> {
        self.hook.as_deref()
    }

    /// Lets `admission` park a request until its tenant's turn, when the
    /// server's `search_queue_size` is above 0.
    pub fn with_search_admission(mut self, admission: Arc<dyn SearchAdmission>) -> Self {
        self.admission = Some(admission);
        self
    }

    /// Lets a request that asks for it be told what its store requests cost.
    #[must_use]
    pub fn with_cost_scope(mut self, scope: Arc<dyn crate::cost::CostScope>) -> Self {
        self.cost = Some(scope);
        self
    }

    /// The cost accounting, if one is set.
    pub(crate) fn cost_scope(&self) -> Option<&Arc<dyn crate::cost::CostScope>> {
        self.cost.as_ref()
    }

    /// The search admission hook, if one is set.
    pub(crate) fn search_admission(&self) -> Option<Arc<dyn SearchAdmission>> {
        self.admission.clone()
    }

    /// Whether an authorizer is set.
    pub fn has_authorizer(&self) -> bool {
        self.authorizer.is_some()
    }

    /// The authorizer, if one is set.
    pub(crate) fn authorizer(&self) -> Option<&dyn Authorizer> {
        self.authorizer.as_deref()
    }

    /// Whether a guard is set.
    pub fn has_guard(&self) -> bool {
        self.guard.is_some()
    }

    /// The guard, if one is set.
    pub(crate) fn guard(&self) -> Option<&dyn Guard> {
        self.guard.as_deref()
    }

    /// Registers `handler` for `method` on `pattern` (such as
    /// `/{index}/_search`), taking the query parameters in `params`.
    pub fn route(
        self,
        method: Method,
        pattern: &'static str,
        params: &'static [&'static str],
        handler: impl Handler + 'static,
    ) -> Result<Self, RouteError> {
        self.register(method, pattern, params, handler, false)
    }

    fn register(
        mut self,
        method: Method,
        pattern: &'static str,
        params: &'static [&'static str],
        handler: impl Handler + 'static,
        defer_query_check: bool,
    ) -> Result<Self, RouteError> {
        // ALLOC: startup only; one entry per segment, at most MAX_SEGMENTS.
        let mut segments = Vec::new();
        for s in split(pattern) {
            let s = &pattern[s];
            let seg = match s.strip_prefix('{').and_then(|r| r.strip_suffix('}')) {
                Some(name) if !name.is_empty() && !name.contains(['{', '}']) => {
                    Segment::Param(name)
                }
                _ if s.contains(['{', '}']) => return Err(RouteError::BadPattern(pattern)),
                _ => Segment::Literal(s),
            };
            if segments.len() == MAX_SEGMENTS {
                return Err(RouteError::TooManySegments(pattern));
            }
            segments.push(seg);
        }
        let same_shape = |r: &Route| {
            r.method == method
                && r.segments.len() == segments.len()
                && r.segments.iter().zip(&segments).all(|(a, b)| match (a, b) {
                    (Segment::Literal(x), Segment::Literal(y)) => x == y,
                    (Segment::Param(_), Segment::Param(_)) => true,
                    _ => false,
                })
        };
        if self.routes.iter().any(same_shape) {
            return Err(RouteError::Duplicate { method, pattern });
        }
        if self.trie.is_empty() {
            // ALLOC: startup only; the root.
            self.trie.push(Node::default());
        }
        let mut at = 0usize;
        for seg in &segments {
            at = match seg {
                Segment::Literal(lit) => {
                    match self.trie[at]
                        .literals
                        .binary_search_by(|(l, _)| (*l).cmp(*lit))
                    {
                        Ok(i) => self.trie[at].literals[i].1,
                        Err(i) => {
                            let id = self.trie.len();
                            // ALLOC: startup only; one node per distinct prefix.
                            self.trie.push(Node::default());
                            self.trie[at].literals.insert(i, (lit, id));
                            id
                        }
                    }
                }
                Segment::Param(_) => match self.trie[at].param {
                    Some(id) => id,
                    None => {
                        let id = self.trie.len();
                        // ALLOC: startup only; one node per distinct prefix.
                        self.trie.push(Node::default());
                        self.trie[at].param = Some(id);
                        id
                    }
                },
            };
        }
        self.trie[at].ends.push(self.routes.len());
        self.routes.push(Route {
            method,
            pattern,
            segments,
            params,
            defer_query_check,
            // ALLOC: startup only; one handler per route.
            handler: Arc::new(handler),
            prefix: false,
            gate: self.gate.clone(),
            owner: self.owner,
        });
        Ok(self)
    }

    /// Registers `handler` for every method on `prefix` and every path under
    /// it, matched on whole segments (`/_plugins/_ml` takes `/_plugins/_ml/x`
    /// and not `/_plugins/_mlx`). It is tried only when no ordinary route has
    /// the path and method, so a route registered with [`Router::route`]
    /// always wins; and it takes any query parameter.
    pub fn prefix(
        mut self,
        prefix: &'static str,
        handler: impl Handler + 'static,
    ) -> Result<Self, RouteError> {
        // ALLOC: startup only; one entry per segment, at most MAX_SEGMENTS.
        let mut segments = Vec::new();
        for s in split(prefix) {
            let s = &prefix[s];
            if s.contains(['{', '}']) {
                return Err(RouteError::BadPattern(prefix));
            }
            if segments.len() == MAX_SEGMENTS {
                return Err(RouteError::TooManySegments(prefix));
            }
            segments.push(Segment::Literal(s));
        }
        if segments.is_empty() || self.prefixes.iter().any(|r| r.pattern == prefix) {
            return Err(RouteError::BadPattern(prefix));
        }
        self.prefixes.push(Route {
            method: Method::Get,
            pattern: prefix,
            segments,
            params: &[],
            defer_query_check: false,
            // ALLOC: startup only; one handler per prefix.
            handler: Arc::new(handler),
            prefix: true,
            gate: self.gate.clone(),
            owner: self.owner,
        });
        Ok(self)
    }

    /// Resolves `method` on the raw `path`, binding path parameters into
    /// `bound` (cleared first; it never holds more than [`MAX_SEGMENTS`]).
    pub(crate) fn resolve<'r>(
        &'r self,
        method: Option<Method>,
        path: &str,
        bound: &mut Vec<PathParam>,
    ) -> Resolved<'r> {
        let mut best: Option<&Route> = None;
        let mut methods = MethodSet::EMPTY;
        let mut ranges: [std::ops::Range<usize>; MAX_SEGMENTS] = std::array::from_fn(|_| 0..0);
        let mut n = 0usize;
        let mut fits = true;
        for (slot, r) in ranges.iter_mut().zip(split(path)) {
            *slot = r;
            n = n.saturating_add(1);
        }
        if split(path).nth(MAX_SEGMENTS).is_some() {
            fits = false;
        }
        if fits && !self.trie.is_empty() {
            self.walk(0, path, &ranges[..n], method, &mut best, &mut methods);
        }
        bound.clear();
        if best.is_none()
            && method.is_some()
            && let Some(route) = self.prefixes.iter().find(|r| r.live() && under(r, path))
        {
            return Resolved::Found(route);
        }
        match best {
            Some(route) => {
                for (seg, range) in route.segments.iter().zip(split(path)) {
                    if let Segment::Param(name) = seg {
                        bound.push((name, range));
                    }
                }
                Resolved::Found(route)
            }
            None if methods.is_empty() => Resolved::NotFound,
            None => Resolved::OtherMethods(methods),
        }
    }

    /// Visits every route matching `segs` below `at`, literals before the
    /// parameter, so the first one for `method` is the most explicit.
    fn walk<'r>(
        &'r self,
        at: usize,
        path: &str,
        segs: &[std::ops::Range<usize>],
        method: Option<Method>,
        best: &mut Option<&'r Route>,
        methods: &mut MethodSet,
    ) {
        let node = &self.trie[at];
        let Some((first, rest)) = segs.split_first() else {
            for &i in &node.ends {
                let route = &self.routes[i];
                if !route.live() {
                    continue;
                }
                methods.insert(route.method);
                if best.is_none() && Some(route.method) == method {
                    *best = Some(route);
                }
            }
            return;
        };
        let seg = &path[first.clone()];
        if let Ok(i) = node.literals.binary_search_by(|(l, _)| (*l).cmp(seg)) {
            self.walk(node.literals[i].1, path, rest, method, best, methods);
        }
        if let Some(p) = node.param {
            self.walk(p, path, rest, method, best, methods);
        }
    }
}

/// Whether `path` is the prefix route's path or under it, on whole segments.
fn under(route: &Route, path: &str) -> bool {
    let mut segs = split(path);
    route.segments.iter().all(|seg| match (seg, segs.next()) {
        (Segment::Literal(lit), Some(r)) => path[r] == **lit,
        _ => false,
    })
}

#[path = "router_list.rs"]
mod router_list;
pub use router_list::{GatedRoute, RouteRegistration};
#[path = "router_split.rs"]
mod router_split;
pub(crate) use router_split::split;

#[cfg(test)]
#[path = "router_tests.rs"]
mod tests;
