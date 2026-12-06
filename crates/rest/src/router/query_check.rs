//! Static and body-dependent query parameter rules for registered routes.

use super::{Handler, Method, Route, RouteError, Router, Segment};

impl Route {
    /// The query parameters the route takes, and its path parameters; a
    /// prefix route takes every one, its handler being the judge.
    pub(crate) fn accepts(&self, name: &str) -> bool {
        self.prefix || self.params.contains(&name) || self.path_param_names().any(|p| p == name)
    }

    /// Whether the handler determines the effective parameter allowlist.
    pub(crate) fn defers_query_check(&self) -> bool {
        self.defer_query_check
    }

    /// The declared and path parameter names, the "did you mean" candidates.
    pub(crate) fn candidates(&self) -> impl Iterator<Item = &'static str> + Clone + '_ {
        self.params.iter().copied().chain(self.path_param_names())
    }

    fn path_param_names(&self) -> impl Iterator<Item = &'static str> + Clone + '_ {
        self.segments.iter().filter_map(|s| match s {
            Segment::Param(p) => Some(*p),
            Segment::Literal(_) => None,
        })
    }
}

impl Router {
    /// Registers a route whose accepted query parameters depend on the body.
    /// The handler must call [`Request::check_query_params`](crate::Request::check_query_params) before executing the
    /// request. The router still parses and bounds the query string.
    ///
    /// # Errors
    ///
    /// The route conflicts with a registered route or its pattern is invalid.
    pub fn route_with_deferred_query_params(
        self,
        method: Method,
        pattern: &'static str,
        params: &'static [&'static str],
        handler: impl Handler + 'static,
    ) -> Result<Self, RouteError> {
        self.register(method, pattern, params, handler, true)
    }
}
