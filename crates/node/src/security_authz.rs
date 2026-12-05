//! What each route needs of a user, and the authorizer that asks
//! ([ADR 0051](../../../docs/adr/0051-authorization-at-the-route-by-action-table.md)).

use std::sync::Arc;

use oss_coordinator::security::{Config, Who, forbidden};
use oss_rest::{Authorization, Authorizer, Denial, Method};

use crate::security_authz_all_access::ALL_ACCESS;
use crate::security_route::admin_refusal;
use crate::security_state::SecurityState;

#[path = "security_authz_doc_reads.rs"]
mod doc_reads;
#[path = "security_authz_knn.rs"]
mod knn;
#[path = "security_authz_maintenance.rs"]
mod maintenance;
#[path = "security_authz_table.rs"]
mod table;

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
    /// A `_bulk`: cluster `indices:data/write/bulk` and write on every index its items name.
    Bulk,
    /// An action on the indices the body names: the handler checks each name.
    Body(&'static str),
    /// Decided by the handler, which answers the management API's `FORBIDDEN` to non-admins.
    Handler,
    /// What `all_access` holds: no index in the path, several indices, or a proxied call.
    AllAccess,
}

const GET: &[Method] = &[Method::Get];
const GET_POST: &[Method] = &[Method::Get, Method::Post];
const POST: &[Method] = &[Method::Post];
const GET_HEAD: &[Method] = &[Method::Get, Method::Head];
const SQL: Rule = Rule::Body("indices:data/read/search");
const NODES_INFO: Rule = Rule::Cluster("cluster:monitor/nodes/info");
const NODES_STATS: Rule = Rule::Cluster("cluster:monitor/nodes/stats");
const CLUSTER_STATS: Rule = Rule::Cluster("cluster:monitor/stats");
const HEALTH: Rule = Rule::Cluster("cluster:monitor/health");
/// What stock's `_cat/cluster_manager` asks for: the cluster state.
const CLUSTER_STATE: Rule = Rule::Cluster("cluster:monitor/state");
const WRITES: &[Method] = &[Method::Put, Method::Post];

/// The rules: methods, pattern, rule; a pattern in [`ALL_ACCESS`] is `all_access`.
const RULES: &[(&[Method], &str, Rule)] = &[
    (
        POST,
        "/_plugins/_serverless/plugins/{plugin}/topics/{topic}/_changed",
        Rule::Cluster("cluster:admin/plugins/topic_changed"),
    ),
    (GET, "/_plugins/_security/authinfo", Rule::Open),
    (GET_POST, "/_plugins/_security/dashboardsinfo", Rule::Open),
    (GET_POST, "/_plugins/_security/whoami", Rule::Open),
    (GET_POST, "/_plugins/_security/health", Rule::Open),
    (
        &[Method::Get, Method::Put],
        "/_plugins/_security/api/account",
        Rule::Open,
    ),
    (GET, "/_cluster/health", HEALTH),
    (GET, "/_cluster/settings", CLUSTER_STATE),
    (GET_HEAD, "/", Rule::Cluster("cluster:monitor/main")),
    (GET, "/_nodes", NODES_INFO),
    (GET, "/_nodes/{node_id}", NODES_INFO),
    (GET, "/_nodes/{node_id}/{metric}", NODES_INFO),
    (GET, "/_nodes/{node_id}/stats/{metric}", NODES_STATS),
    (GET, "/_cluster/stats", CLUSTER_STATS),
    (GET, "/_cluster/stats/nodes/{node_id}", CLUSTER_STATS),
    (GET, "/_cat/nodes", NODES_INFO),
    (GET, "/_cat/plugins", NODES_INFO),
    (GET, "/_cat/thread_pool", NODES_INFO),
    (GET, "/_cat/thread_pool/{thread_pool_patterns}", NODES_INFO),
    (GET, "/_cat/cluster_manager", CLUSTER_STATE),
    (GET, "/_cat/master", CLUSTER_STATE),
    (
        &[Method::Put],
        "/_cluster/settings",
        Rule::Cluster("cluster:admin/settings/update"),
    ),
    (GET_POST, "/_plugins/_sql", SQL),
    (GET_POST, "/_opendistro/_sql", SQL),
    (POST, "/_plugins/_sql/close", Rule::Open),
    (POST, "/_opendistro/_sql/close", Rule::Open),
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
        GET_POST,
        "/{index}/_search_shards",
        Rule::Index("indices:admin/shards/search_shards"),
    ),
    (
        GET,
        "/_cat/count/{index}",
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
        POST,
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
        POST,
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
    (GET, "/{index}", Rule::Index("indices:admin/get")),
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
        POST,
        "/{index}/_pit",
        Rule::Index("indices:data/read/point_in_time/create"),
    ),
    (
        POST,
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
    "/_plugins/_security/api/tenancy/config",
];

/// The rule for a registered route, or none when the table has no row for
/// it. A prefix route (`method` none) is [`Rule::AllAccess`].
pub fn rule(method: Option<Method>, pattern: &str) -> Option<Rule> {
    let Some(method) = method else {
        return Some(Rule::AllAccess);
    };
    let entry = table::table().get(pattern)?;
    match entry {
        table::Entry::Handler => Some(Rule::Handler),
        table::Entry::AllAccess => Some(Rule::AllAccess),
        table::Entry::Rows(rows) => rows
            .iter()
            .find(|(methods, _)| methods.contains(&method))
            .map(|(_, r)| *r),
    }
}

/// The rule a request is held to: its row, else `all_access` (a prefix route too).
pub fn rule_of(prefix: bool, method: Option<Method>, pattern: &str) -> Rule {
    if prefix {
        return Rule::AllAccess;
    }
    rule(method, pattern).unwrap_or(Rule::AllAccess)
}

/// The most names one index expression may list; a longer one is refused.
const MAX_ELEMENTS: usize = 256;

/// Splits an index expression the way the handler will, refusing what a handler
/// would read differently (an empty element, `-`, `+`). `_all` is `*`.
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
/// missing privileges for a 403 or unsupported tenant, and none for an outage.
fn decision_category(refusal: Option<u16>) -> Option<crate::security_setting::Category> {
    use crate::security_setting::Category;
    match refusal {
        None => Some(Category::GrantedPrivileges),
        Some(403 | 501) => Some(Category::MissingPrivileges),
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
    tenant: crate::security_tenant::Access,
    rule: Rule,
    req: &Authorization<'_>,
) -> Option<String> {
    let held = tenant?;
    let read = matches!(req.method(), Some(Method::Get | Method::Head));
    if held || !crate::security_tenant::read_only_refuses(rule, read) {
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
        // The guard may have admitted an earlier snapshot. Check the selected
        // tenant against this same snapshot before considering any route grant.
        let tenant = match crate::security_tenant::access(&config, user, req.tenant()) {
            Ok(access) => access,
            Err(refusal) => return Some(crate::security_tenant::denial(refusal)),
        };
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
            .or_else(|| read_only(tenant, rule, req))
            .map(|action| refuse(&config, user, &action))
    }
}

#[cfg(test)]
mod tests;
