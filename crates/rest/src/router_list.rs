//! The listings of a router's routes, for a test or a start-time check.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::{Route, Router};
use crate::method::Method;

/// A route's method (none for a prefix route, which takes any) and pattern.
type Listed = (Option<Method>, &'static str);

/// A listed route with its gate, `None` for an ungated route.
pub type GatedRoute = (Option<Method>, &'static str, Option<Arc<AtomicBool>>);

/// Registration metadata with the live gate, if the route is gated.
pub struct RouteRegistration {
    /// The method, or `None` for an all-methods prefix.
    pub method: Option<Method>,
    /// The registered path pattern.
    pub pattern: &'static str,
    /// The owner named by the route group, if any.
    pub owner: Option<&'static str>,
    gate: Option<Arc<AtomicBool>>,
}

impl RouteRegistration {
    /// Whether the route's gate currently allows dispatch.
    pub fn live(&self) -> bool {
        self.gate.as_ref().is_none_or(|g| g.load(Ordering::Relaxed))
    }
}

impl Router {
    /// Every route, ordinary and prefix.
    pub(crate) fn all_routes(&self) -> impl Iterator<Item = &Route> {
        self.routes.iter().chain(self.prefixes.iter())
    }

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

    /// Every registration, including disabled routes. The result keeps a
    /// reference to each live gate, so callers may keep it past startup.
    pub fn registrations(&self) -> impl Iterator<Item = RouteRegistration> + '_ {
        self.each().map(|(method, route)| RouteRegistration {
            method,
            pattern: route.pattern,
            owner: route.owner,
            gate: route.gate.clone(),
        })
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
