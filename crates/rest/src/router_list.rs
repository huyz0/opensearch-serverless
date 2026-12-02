//! The listings of a router's routes, for a test or a start-time check.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use super::{Route, Router};
use crate::method::Method;

/// A route's method (none for a prefix route, which takes any) and pattern.
type Listed = (Option<Method>, &'static str);

/// A listed route with its gate, `None` for an ungated route.
pub type GatedRoute = (Option<Method>, &'static str, Option<Arc<AtomicBool>>);

impl Router {
    /// Every route registered, whatever its gate says.
    pub fn routes(&self) -> Vec<Listed> {
        self.listed(|_| true)
    }

    /// [`Self::routes`] served now: a gated route whose gate is off is left out.
    pub fn live_routes(&self) -> Vec<Listed> {
        self.listed(Route::live)
    }

    /// [`Self::routes`] with the gate of each, so a listing kept past start
    /// can tell which are served now.
    pub fn gated_routes(&self) -> Vec<GatedRoute> {
        self.each()
            .map(|(method, r)| (method, r.pattern, r.gate.clone()))
            // ALLOC: a start-time listing, one entry a route.
            .collect()
    }

    fn listed(&self, keep: impl Fn(&Route) -> bool) -> Vec<Listed> {
        self.each()
            .filter(|(_, r)| keep(r))
            .map(|(method, r)| (method, r.pattern))
            // ALLOC: a test or start-time listing, one entry a route.
            .collect()
    }

    fn each(&self) -> impl Iterator<Item = (Option<Method>, &Route)> {
        let routes = self.routes.iter().map(|r| (Some(r.method), r));
        routes.chain(self.prefixes.iter().map(|r| (None, r)))
    }
}
