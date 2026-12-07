//! The request hook that puts a tenant's requests in its own saved-object
//! index ([ADR 0180](../../../../docs/adr/0180-dashboards-tenants-are-isolated-by-a-request-namespace.md)).

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_rest::{Exception, IndexMap, Method, Request, RequestHook, RequestedTenant, RestError};

use super::namespace::TenantMap;
use super::{Tenancy, resolve};
use crate::index_route::IndexService;

/// The most tenant indices a node remembers having checked.
const KNOWN_MAX: usize = 8192;

/// How long a checked tenant index is trusted before it is read again.
const KNOWN_FOR: Duration = Duration::from_secs(300);

/// The most Dashboards names one request may name.
const MAX_NAMES: usize = 8;

/// The routes a tenant may use on a Dashboards index: the saved-object API.
/// A `true` allows writes.
const ALLOWED: &[(&str, bool)] = &[
    ("/{index}", false),
    ("/{index}/_doc", true),
    ("/{index}/_doc/{id}", true),
    ("/{index}/_create/{id}", true),
    ("/{index}/_update/{id}", true),
    ("/{index}/_source/{id}", false),
    ("/{index}/_explain/{id}", false),
    ("/{index}/_search", false),
    ("/{index}/_count", false),
    ("/{index}/_mget", false),
    ("/{index}/_msearch", false),
    ("/{index}/_bulk", true),
    ("/{index}/_refresh", true),
    ("/{index}/_delete_by_query", true),
    ("/{index}/_update_by_query", true),
    ("/{index}/_mapping", false),
    ("/{index}/_mappings", false),
    ("/{index}/_field_caps", false),
    ("/{index}/_validate/query", false),
    ("/_bulk", true),
    ("/_mget", false),
    ("/_msearch", false),
];

/// Routes whose ids name no index and that a tenant must not reach.
fn forbidden(pattern: &str) -> bool {
    pattern.contains("scroll") || pattern.contains("point_in_time") || pattern.contains("/_pit")
}

/// Whether a path value names a Dashboards index.
fn names_dashboards(value: &str) -> bool {
    value.split(',').any(|piece| piece.starts_with(".kibana"))
}

fn unsupported(what: &str) -> RestError {
    RestError::exception(
        501,
        Exception::new(
            "unsupported_operation_exception",
            format!("{what} is not available under a tenant"),
        ),
    )
}

/// Reads every index name of a request through one tenant's map.
#[derive(Debug)]
struct Namespace(TenantMap);

impl IndexMap for Namespace {
    fn map<'n>(&self, name: &'n str) -> Result<Cow<'n, str>, RestError> {
        if !name.contains(',') {
            return self
                .0
                .map(name)
                .map_err(|_| unsupported("this Dashboards index name"));
        }
        // ALLOC: one mapped list, at most MAX_NAMES pieces.
        let mut out = Vec::new();
        for piece in name.split(',').take(MAX_NAMES + 1) {
            out.push(
                self.0
                    .map(piece)
                    .map_err(|_| unsupported("this Dashboards index name"))?
                    .into_owned(),
            );
        }
        if out.len() > MAX_NAMES {
            return Err(unsupported("a list of this many names"));
        }
        Ok(Cow::Owned(out.join(",")))
    }
}

/// Maps and checks a tenant's requests; see the module doc.
pub struct TenantHook {
    tenancy: Tenancy,
    indices: Arc<IndexService>,
    /// Checked tenant indices: the exact tenant each was stamped for, and when.
    known: Mutex<HashMap<String, (String, Instant)>>,
}

impl TenantHook {
    /// A hook that follows `tenancy` and makes tenant indices through `indices`.
    #[must_use]
    pub fn new(tenancy: Tenancy, indices: Arc<IndexService>) -> Self {
        Self {
            tenancy,
            indices,
            known: Mutex::new(HashMap::new()),
        }
    }

    /// Whether `index` was checked for exactly `tenant` recently. A tenant
    /// whose name collides with another's finds the other's entry and is
    /// checked again.
    fn trusted(&self, index: &str, tenant: &str) -> bool {
        let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        known
            .get(index)
            .is_some_and(|(held, at)| held == tenant && at.elapsed() < KNOWN_FOR)
    }

    fn remember(&self, index: &str, tenant: &str) {
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if known.len() >= KNOWN_MAX {
            known.retain(|_, (_, at)| at.elapsed() < KNOWN_FOR);
            if known.len() >= KNOWN_MAX {
                known.clear();
            }
        }
        // ALLOC: one entry a checked tenant index, at most KNOWN_MAX.
        known.insert(index.to_owned(), (tenant.to_owned(), Instant::now()));
    }
}

impl RequestHook for TenantHook {
    fn before(&self, req: &mut Request<'_>) -> Result<(), RestError> {
        if !self.tenancy.view().enabled {
            return Ok(());
        }
        let RequestedTenant::Named(raw) = req.tenant() else {
            return Ok(());
        };
        if matches!(raw, "" | "global" | "__global__" | "global_tenant") {
            return Ok(());
        }
        let tenant = resolve(raw, req.principal().unwrap_or("")).to_owned();
        let map = Namespace(TenantMap::new(&tenant));
        let pattern = req.route_pattern();
        let method = req.method();
        let reads = matches!(method, Method::Get | Method::Head);
        let allowed = ALLOWED
            .iter()
            .find(|(p, _)| *p == pattern)
            .filter(|(p, w)| {
                // A route that only reads takes POST (a search body) but never
                // a PUT or DELETE; index and mapping reads take only GET and HEAD.
                *w || reads
                    || (method == Method::Post
                        && !matches!(*p, "/{index}" | "/{index}/_mapping" | "/{index}/_mappings"))
            });
        let writes = allowed.is_some_and(|(_, w)| *w) && !reads;
        let mut mapped: Vec<String> = Vec::new();
        for (name, value) in req.raw_path_params() {
            if !names_dashboards(&value) {
                continue;
            }
            if name != "index" || allowed.is_none() {
                return Err(unsupported("this route on a Dashboards index"));
            }
            mapped.extend(map.map(&value)?.split(',').map(str::to_owned));
        }
        if forbidden(pattern) {
            return Err(unsupported("scroll and point in time"));
        }
        if allowed.is_some() && mapped.is_empty() {
            // `_bulk`, `_mget` and `_msearch` name their indices in the body.
            mapped.push(map.map(".kibana")?.into_owned());
        }
        for index in mapped.iter().filter(|i| i.starts_with(".kibana_")) {
            if self.trusted(index, &tenant) {
                continue;
            }
            if self
                .indices
                .ensure_tenant_index(req, index, &tenant, writes)?
            {
                self.remember(index, &tenant);
            }
        }
        req.set_index_map(Arc::new(map));
        Ok(())
    }
}

#[cfg(feature = "reader")]
/// Puts the tenant hook on `router`, following the node's tenancy settings.
#[must_use]
pub fn install(
    router: oss_rest::Router,
    config: &crate::assemble::Config,
    indices: &Arc<IndexService>,
) -> oss_rest::Router {
    let tenancy = Tenancy {
        enabled: Arc::clone(&config.live.tenancy),
        private: Arc::clone(&config.live.private_tenant),
    };
    router.with_request_hook(Arc::new(TenantHook::new(tenancy, Arc::clone(indices))))
}
