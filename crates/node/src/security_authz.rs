//! What each route needs of a user, and the authorizer that asks
//! ([ADR 0051](../../../docs/adr/0051-authorization-at-the-route-by-action-table.md)).

use std::sync::Arc;

use oss_coordinator::security::{Config, Who, forbidden};
use oss_rest::{Authorization, Authorizer, Denial, Method};

use crate::security_authz_all_access::ALL_ACCESS;
use crate::security_route::admin_refusal;
use crate::security_state::SecurityState;

#[path = "security_authz_knn.rs"]
mod knn;

const JSON: &str = "application/json; charset=UTF-8";
const TEXT: &str = "text/plain; charset=UTF-8";

/// What a route needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    /// Any authenticated user.
    Open,
    /// A cluster-level action.
    Cluster(&'static str),
    /// An action on the indices named by the path's `{index}`.
    Index(&'static str),
    /// A read the node can narrow by a role's document-level security
    /// query: allowed to a role with one, which is refused every other
    /// route ([ADR 0095](../../../docs/adr/0095-document-level-security-filters-at-the-route-fail-closed.md)).
    Filtered(&'static str),
    /// A `_bulk`: the cluster permission `indices:data/write/bulk` and
    /// write on every index, since its items name their own.
    Bulk,
    /// An action on the indices the body names: the handler checks each name.
    Body(&'static str),
    /// Decided by the handler, which answers the recorded `FORBIDDEN` of the
    /// management API to a user without the administrator role.
    Handler,
    /// What `all_access` holds: the route's indices are not in its path, it
    /// lists or changes more than one index, or it is proxied.
    AllAccess,
}

const GET: &[Method] = &[Method::Get];
const GET_POST: &[Method] = &[Method::Get, Method::Post];
const GET_HEAD: &[Method] = &[Method::Get, Method::Head];
const SQL: Rule = Rule::Body("indices:data/read/search");
const WRITES: &[Method] = &[Method::Put, Method::Post];

/// The rules: methods, pattern, rule. A pattern in [`ALL_ACCESS`] is
/// `all_access` for every method.
const RULES: &[(&[Method], &str, Rule)] = &[
    (GET, "/_plugins/_security/authinfo", Rule::Open),
    (
        &[Method::Get, Method::Put],
        "/_plugins/_security/api/account",
        Rule::Open,
    ),
    (
        &[Method::Get],
        "/_cluster/health",
        Rule::Cluster("cluster:monitor/health"),
    ),
    (
        &[Method::Get],
        "/_cluster/settings",
        Rule::Cluster("cluster:monitor/state"),
    ),
    (
        &[Method::Put],
        "/_cluster/settings",
        Rule::Cluster("cluster:admin/settings/update"),
    ),
    (GET_POST, "/_plugins/_sql", SQL),
    (GET_POST, "/_opendistro/_sql", SQL),
    (GET_POST, "/_plugins/_sql/_explain", SQL),
    (GET_POST, "/_opendistro/_sql/_explain", SQL),
    (GET_POST, "/_plugins/_ppl", SQL),
    (GET_POST, "/_opendistro/_ppl", SQL),
    (GET_POST, "/_plugins/_ppl/_explain", SQL),
    (GET_POST, "/_opendistro/_ppl/_explain", SQL),
    (WRITES, "/_bulk", Rule::Bulk),
    (WRITES, "/{index}/_bulk", Rule::Bulk),
    (
        GET_POST,
        "/{index}/_search",
        Rule::Filtered("indices:data/read/search"),
    ),
    (
        GET_POST,
        "/{index}/_count",
        Rule::Filtered("indices:data/read/search"),
    ),
    (
        GET_HEAD,
        "/{index}/_doc/{id}",
        Rule::Index("indices:data/read/get"),
    ),
    (
        GET_HEAD,
        "/{index}/_source/{id}",
        Rule::Index("indices:data/read/get"),
    ),
    (
        &[Method::Post],
        "/{index}/_doc",
        Rule::Index("indices:data/write/index"),
    ),
    (
        WRITES,
        "/{index}/_doc/{id}",
        Rule::Index("indices:data/write/index"),
    ),
    (
        WRITES,
        "/{index}/_create/{id}",
        Rule::Index("indices:data/write/index"),
    ),
    (
        &[Method::Post],
        "/{index}/_update/{id}",
        Rule::Index("indices:data/write/update"),
    ),
    (
        &[Method::Delete],
        "/{index}/_doc/{id}",
        Rule::Index("indices:data/write/delete"),
    ),
    (
        &[Method::Put],
        "/{index}",
        Rule::Index("indices:admin/create"),
    ),
    (
        &[Method::Delete],
        "/{index}",
        Rule::Index("indices:admin/delete"),
    ),
    (
        &[Method::Head],
        "/{index}",
        Rule::Index("indices:admin/exists"),
    ),
    (
        &[Method::Get],
        "/{index}/_mapping",
        Rule::Index("indices:admin/mappings/get"),
    ),
    (
        &[Method::Get],
        "/{index}/_mappings",
        Rule::Index("indices:admin/mappings/get"),
    ),
    (
        &[Method::Get],
        "/{index}/_mapping/field/{fields}",
        Rule::Index("indices:admin/mappings/fields/get"),
    ),
    (
        &[Method::Get],
        "/{index}/_mappings/field/{fields}",
        Rule::Index("indices:admin/mappings/fields/get"),
    ),
    (
        &[Method::Put, Method::Post],
        "/{index}/_mapping",
        Rule::Index("indices:admin/mapping/put"),
    ),
    (
        &[Method::Put, Method::Post],
        "/{index}/_mappings",
        Rule::Index("indices:admin/mapping/put"),
    ),
    (
        GET_POST,
        "/{index}/_refresh",
        Rule::Index("indices:admin/refresh"),
    ),
    (
        GET_POST,
        "/{index}/_field_caps",
        Rule::Index("indices:data/read/field_caps"),
    ),
    (
        GET_POST,
        "/{index}/_validate/query",
        Rule::Index("indices:admin/validate/query"),
    ),
    (
        GET_POST,
        "/{index}/_analyze",
        Rule::Index("indices:admin/analyze"),
    ),
    (
        GET_POST,
        "/{index}/_rank_eval",
        Rule::Index("indices:data/read/rank_eval"),
    ),
    (
        GET_POST,
        "/{index}/_search/template",
        Rule::Index("indices:data/read/search/template"),
    ),
    (
        &[Method::Post],
        "/{index}/_pit",
        Rule::Index("indices:data/read/point_in_time/create"),
    ),
    (
        &[Method::Post],
        "/{index}/_search/point_in_time",
        Rule::Index("indices:data/read/point_in_time/create"),
    ),
];

/// The management API's patterns, for every method: the handler decides.
pub const HANDLER: &[&str] = &[
    "/_plugins/_security/api/actiongroups",
    "/_plugins/_security/api/actiongroups/{name}",
    "/_plugins/_security/api/allowlist",
    "/_plugins/_security/api/audit",
    "/_plugins/_security/api/audit/config",
    "/_plugins/_security/api/cache",
    "/_plugins/_security/api/permissionsinfo",
    "/_plugins/_security/api/securityconfig",
    "/_plugins/_security/api/securityconfig/config",
    "/_plugins/_security/api/ssl/certs",
    "/_plugins/_security/api/internalusers",
    "/_plugins/_security/api/internalusers/{name}",
    "/_plugins/_security/api/roles",
    "/_plugins/_security/api/roles/{name}",
    "/_plugins/_security/api/rolesmapping",
    "/_plugins/_security/api/rolesmapping/{name}",
    "/_plugins/_security/api/tenants",
    "/_plugins/_security/api/tenants/{name}",
];

/// The rule for a registered route, or none when the table has no row for
/// it. A prefix route (`method` none) is [`Rule::AllAccess`].
pub fn rule(method: Option<Method>, pattern: &str) -> Option<Rule> {
    let Some(method) = method else {
        return Some(Rule::AllAccess);
    };
    let entry = table().get(pattern)?;
    match entry {
        Entry::Handler => Some(Rule::Handler),
        Entry::AllAccess => Some(Rule::AllAccess),
        Entry::Rows(rows) => rows
            .iter()
            .find(|(methods, _)| methods.contains(&method))
            .map(|(_, r)| *r),
    }
}

/// What a pattern resolves to; built once, so a request finds its rule by a
/// hash of its pattern and not by a scan of every row.
enum Entry {
    Handler,
    AllAccess,
    /// The rows for the pattern, in table order: the first whose methods
    /// hold the request's method wins.
    Rows(Vec<(&'static [Method], Rule)>),
}

fn table() -> &'static std::collections::HashMap<&'static str, Entry> {
    static TABLE: std::sync::OnceLock<std::collections::HashMap<&'static str, Entry>> =
        std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        // ALLOC: once per process, one entry a pattern of the tables.
        let mut map = std::collections::HashMap::new();
        for (methods, pattern, rule) in RULES.iter().chain(knn::RULES.iter()) {
            if let Entry::Rows(rows) = map
                .entry(*pattern)
                .or_insert_with(|| Entry::Rows(Vec::new()))
            {
                // ALLOC: as above.
                rows.push((*methods, *rule));
            }
        }
        // The handler and all-access lists decide before any row.
        for pattern in HANDLER {
            map.insert(*pattern, Entry::Handler);
        }
        for pattern in ALL_ACCESS {
            map.entry(*pattern)
                .and_modify(|e| {
                    if !matches!(e, Entry::Handler) {
                        *e = Entry::AllAccess;
                    }
                })
                .or_insert(Entry::AllAccess);
        }
        map
    })
}

/// The scan the table replaced: the oracle of the table test.
#[cfg(test)]
pub(crate) fn rule_scan(method: Option<Method>, pattern: &str) -> Option<Rule> {
    let Some(method) = method else {
        return Some(Rule::AllAccess);
    };
    if HANDLER.contains(&pattern) {
        return Some(Rule::Handler);
    }
    if ALL_ACCESS.contains(&pattern) {
        return Some(Rule::AllAccess);
    }
    RULES
        .iter()
        .chain(knn::RULES.iter())
        .find(|(methods, p, _)| *p == pattern && methods.contains(&method))
        .map(|(_, _, r)| *r)
}

/// The rule a request is held to: its row, and `all_access` for a prefix
/// route or a route with no row.
pub fn rule_of(prefix: bool, method: Option<Method>, pattern: &str) -> Rule {
    if prefix {
        return Rule::AllAccess;
    }
    rule(method, pattern).unwrap_or(Rule::AllAccess)
}

/// The most names one index expression may list; a longer one is refused.
const MAX_ELEMENTS: usize = 256;

/// Splits an index expression the way the handler will, refusing what a
/// handler would read differently: an empty element, an exclusion, an
/// inclusion sign. `_all` is `*`.
pub(crate) fn elements(expression: &str) -> Option<Vec<&str>> {
    // ALLOC: one request's index names, at most the path's length.
    let mut out = Vec::new();
    for e in expression.split(',') {
        if out.len() >= MAX_ELEMENTS || e.is_empty() || e.starts_with(['-', '+']) {
            return None;
        }
        out.push(if e == "_all" { "*" } else { e });
    }
    Some(out)
}

/// The authorizer a node with security on puts on its router.
pub struct RouteAuthorizer {
    state: Arc<SecurityState>,
    audit: Option<Arc<crate::security_audit::Audit>>,
}

impl RouteAuthorizer {
    /// An authorizer over `state`.
    pub fn new(state: Arc<SecurityState>) -> Self {
        Self { state, audit: None }
    }

    /// The same authorizer, recording its decisions in `audit`.
    #[must_use]
    pub fn with_audit(mut self, audit: Arc<crate::security_audit::Audit>) -> Self {
        self.audit = Some(audit);
        self
    }

    fn record(&self, req: &Authorization<'_>, denial: Option<&Denial>) {
        let Some(category) = decision_category(denial.map(|d| d.status)) else {
            return;
        };
        let Some(audit) = self.audit.as_ref().filter(|a| a.enabled(category)) else {
            return;
        };
        audit.record(&crate::security_audit::Event {
            category,
            user: req.principal(),
            roles: req.identity().and_then(|i| i.token_roles()),
            method: req.method().map_or("?", |m| m.as_str()),
            path: req.path(),
            pattern: Some(req.pattern()),
            status: denial.map(|d| d.status),
            source: None,
        });
    }
}

/// The audit category of a decision: granted when none refused it,
/// missing privileges for a 403, and none for an outage (a 5xx is not a
/// privilege decision).
fn decision_category(refusal: Option<u16>) -> Option<crate::security_setting::Category> {
    use crate::security_setting::Category;
    match refusal {
        None => Some(Category::GrantedPrivileges),
        Some(403) => Some(Category::MissingPrivileges),
        Some(_) => None,
    }
}

fn refuse(config: &Config, user: Who<'_>, action: &str) -> Denial {
    Denial {
        status: 403,
        content_type: JSON,
        body: forbidden(config, user, action),
        challenge: None,
    }
}

fn allowed(
    config: &Config,
    user: Who<'_>,
    rule: Rule,
    req: &Authorization<'_>,
) -> Result<(), String> {
    match rule {
        Rule::Open | Rule::Handler | Rule::Body(_) => Ok(()),
        Rule::Cluster(action) => config
            .cluster_allows(user, action)
            .then_some(())
            .ok_or_else(|| action.to_owned()),
        Rule::Bulk => {
            let action = "indices:data/write/bulk";
            if !config.cluster_allows(user, action) {
                return Err(action.to_owned());
            }
            // A bulk body may carry any of these, so each is needed.
            [
                "indices:data/write/index",
                "indices:data/write/create",
                "indices:data/write/update",
                "indices:data/write/delete",
            ]
            .iter()
            .find(|item| !config.indices_allow(user, item, &["*"]))
            .map_or(Ok(()), |item| Err((*item).to_owned()))
        }
        Rule::Index(action) | Rule::Filtered(action) => {
            // A route with no `{index}` or an undecodable one is not allowed by a name.
            let Some(Some(expression)) = req.path_param("index") else {
                return Err(action.to_owned());
            };
            let Some(refs) = elements(&expression) else {
                return Err(action.to_owned());
            };
            let granted = if matches!(rule, Rule::Filtered(_)) {
                config.index_scope(user, action, &refs).is_some()
            } else {
                config.indices_allow(user, action, &refs)
            };
            granted.then_some(()).ok_or_else(|| action.to_owned())
        }
        Rule::AllAccess => config.all_access(user).then_some(()).ok_or_else(|| {
            // ALLOC: one refusal, once.
            format!(
                "rest:{} {}",
                req.method().map_or("?", |m| m.as_str()),
                req.pattern()
            )
        }),
    }
}

/// The action a tenant held read-only refuses the request, if it does.
fn read_only(
    config: &Config,
    user: Who<'_>,
    rule: Rule,
    req: &Authorization<'_>,
) -> Option<String> {
    let held = crate::security_tenant::access(config, user, req.tenant()).ok()??;
    let read = matches!(req.method(), Some(Method::Get | Method::Head));
    let expression = match req.path_param("index") {
        Some(Some(e)) => Some(e),
        _ => None,
    };
    if held || !crate::security_tenant::read_only_refuses(rule, expression.as_deref(), read) {
        return None;
    }
    Some(match rule {
        Rule::Index(action) | Rule::Body(action) | Rule::Filtered(action) => action.to_owned(),
        Rule::Bulk => "indices:data/write/bulk".to_owned(),
        // ALLOC: one refusal, once.
        _ => format!(
            "rest:{} {}",
            req.method().map_or("?", |m| m.as_str()),
            req.pattern()
        ),
    })
}

impl Authorizer for RouteAuthorizer {
    fn authorize(&self, req: &Authorization<'_>) -> Option<Denial> {
        let denial = self.decide(req);
        self.record(req, denial.as_ref());
        denial
    }
}

impl RouteAuthorizer {
    fn decide(&self, req: &Authorization<'_>) -> Option<Denial> {
        let Ok(config) = self.state.config() else {
            return Some(Denial {
                status: 503,
                content_type: TEXT,
                body: "The security configuration is unavailable".to_owned(),
                challenge: None,
            });
        };
        let Some(identity) = req.identity() else {
            return Some(Denial {
                status: 403,
                content_type: JSON,
                body: forbidden(&config, Who::stored(""), "rest:unauthenticated"),
                challenge: None,
            });
        };
        let user = crate::security_who::who(identity);
        let rule = rule_of(req.is_prefix(), req.method(), req.pattern());
        if rule == Rule::Handler {
            // The management API answers the plugin's own refusal body; the
            // handler checks again, so a route never rests on one check.
            return admin_refusal(&config, user).map(|a| Denial {
                status: a.status,
                content_type: JSON,
                body: a.body,
                challenge: None,
            });
        }
        allowed(&config, user, rule, req)
            .err()
            .or_else(|| read_only(&config, user, rule, req))
            .map(|action| refuse(&config, user, &action))
    }
}

#[cfg(test)]
mod tests;
