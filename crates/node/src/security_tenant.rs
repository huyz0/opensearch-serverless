//! The tenant a request names: resolved to a name, checked against what the
//! caller's roles grant, and refused writes to the Dashboards indices when the
//! caller holds it read-only
//! ([ADR 0100](../../../docs/adr/0100-the-requested-tenant-is-checked-at-the-guard-and-read-only-tenants-refuse-writes.md)).

use oss_coordinator::security::{Config, Who};
use oss_rest::RequestedTenant;

use crate::security_authz::Rule;

/// The prefix of the indices Dashboards keeps its saved objects in.
const DASHBOARDS_PREFIX: &str = ".kibana";

/// Why a request's tenant was refused.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The header cannot be read as one tenant.
    Malformed,
    /// The caller may not use the tenant named (resolved).
    Forbidden(String),
}

/// What a request's tenant came to: no tenant, or one and whether it writes.
pub type Access = Option<bool>;

/// The tenant `name` stands for, for a caller called `user`.
fn resolve<'a>(name: &'a str, user: &'a str) -> &'a str {
    match name {
        "" | "global" | "__global__" => "global_tenant",
        "private" | "__user__" => user,
        other => other,
    }
}

/// Checks `requested` against the tenants `who` holds.
pub fn access(
    config: &Config,
    who: Who<'_>,
    requested: RequestedTenant<'_>,
) -> Result<Access, Refusal> {
    let name = match requested {
        RequestedTenant::Absent => return Ok(None),
        RequestedTenant::Malformed => return Err(Refusal::Malformed),
        RequestedTenant::Named(name) => resolve(name, who.name),
    };
    config
        .tenant_access(who)
        .into_iter()
        .find(|(held, _)| held == name)
        // ALLOC: one refusal, once.
        .map_or_else(
            || Err(Refusal::Forbidden(name.to_owned())),
            |(_, w)| Ok(Some(w)),
        )
}

/// Whether `action` changes something.
fn writes(action: &str) -> bool {
    !(action.starts_with("indices:data/read/")
        || action.starts_with("indices:monitor/")
        || action.starts_with("cluster:monitor/"))
}

/// Whether the index expression `expression` (a comma list) may name an
/// index of Dashboards: a name that starts with its prefix, or a wildcard
/// whose fixed start is compatible with it. An alias is not followed.
fn may_touch(expression: &str) -> bool {
    expression.split(',').any(|item| {
        let item = item.trim().trim_start_matches('-');
        if item.is_empty() || item == "_all" {
            return true;
        }
        let fixed = item.split(['*', '?']).next().unwrap_or_default();
        if item.contains(['*', '?']) {
            DASHBOARDS_PREFIX.starts_with(fixed) || fixed.starts_with(DASHBOARDS_PREFIX)
        } else {
            item.starts_with(DASHBOARDS_PREFIX)
        }
    })
}

/// Whether a tenant held read-only refuses a request under `rule`: a write
/// whose indices may include Dashboards' or are not known before the body is
/// read. `expression` is the request's `{index}` path parameter, and `read`
/// whether the method only reads.
pub fn read_only_refuses(rule: Rule, expression: Option<&str>, read: bool) -> bool {
    match rule {
        Rule::Bulk => true,
        Rule::Body(action) | Rule::Index(action) if !writes(action) => false,
        Rule::Body(_) => true,
        Rule::Index(_) => expression.is_none_or(may_touch),
        Rule::AllAccess => !read,
        Rule::Open | Rule::Cluster(_) | Rule::Filtered(_) | Rule::Handler => false,
    }
}

#[cfg(test)]
mod tests;
