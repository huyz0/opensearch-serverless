//! The tenant a request names: resolved to a name, checked against what the
//! caller's roles grant. Nonisolated named/private namespaces are refused, and
//! a shared global tenant held read-only refuses all index writes
//! ([ADR 0100](../../../docs/adr/0100-the-requested-tenant-is-checked-at-the-guard-and-read-only-tenants-refuse-writes.md)).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use oss_coordinator::security::{Config, Who};
use oss_rest::RequestedTenant;

use crate::security_authz::Rule;

/// Why a request's tenant was refused.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The header cannot be read as one tenant.
    Malformed,
    /// The caller may not use the tenant named (resolved).
    Forbidden(String),
    /// The selected namespace is not isolated by this node.
    Unsupported,
}

/// The tenancy switches a node follows, set from the cluster register.
#[derive(Clone, Debug)]
pub struct Tenancy {
    /// Private and named tenants are isolated, not refused.
    pub enabled: Arc<AtomicBool>,
    /// A user may select their own private tenant.
    pub private: Arc<AtomicBool>,
}

impl Default for Tenancy {
    /// Both switches on, the settings' defaults.
    fn default() -> Self {
        Self {
            enabled: Arc::new(AtomicBool::new(true)),
            private: Arc::new(AtomicBool::new(true)),
        }
    }
}

impl Tenancy {
    /// The flags as one request reads them.
    #[must_use]
    pub fn view(&self) -> View {
        View {
            enabled: self.enabled.load(Ordering::Relaxed),
            private: self.private.load(Ordering::Relaxed),
        }
    }
}

/// The tenancy switches as one request reads them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    /// See [`Tenancy::enabled`].
    pub enabled: bool,
    /// See [`Tenancy::private`].
    pub private: bool,
}

impl View {
    /// Tenancy off: private and named tenants are refused.
    pub const OFF: View = View {
        enabled: false,
        private: true,
    };
}

/// What a request's tenant came to: no tenant, or one and whether it writes.
pub type Access = Option<bool>;

/// The same bounded tenant refusal at admission and route authorization.
pub(crate) fn denial(refusal: Refusal) -> oss_rest::Denial {
    match refusal {
        Refusal::Malformed => oss_rest::Denial {
            status: 400,
            content_type: "text/plain; charset=UTF-8",
            body: "Invalid securitytenant header".to_owned(),
            challenge: None,
        },
        Refusal::Forbidden(_) => oss_rest::Denial {
            status: 403,
            content_type: "text/plain; charset=UTF-8",
            body: "Forbidden".to_owned(),
            challenge: None,
        },
        Refusal::Unsupported => {
            let error = oss_rest::RestError::exception(
                501,
                oss_rest::Exception::new(
                    "unsupported_operation_exception",
                    "Named and private tenant namespaces are not isolated",
                ),
            );
            // ALLOC: fixed bounded error body, on refusal only.
            let mut body = Vec::new();
            let _ = error.write_body(&mut body);
            oss_rest::Denial {
                status: 501,
                content_type: oss_rest::JSON,
                body: String::from_utf8_lossy(&body).into_owned(),
                challenge: None,
            }
        }
    }
}

/// The tenant `name` stands for, for a caller called `user`.
pub(crate) fn resolve<'a>(name: &'a str, user: &'a str) -> &'a str {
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
    view: View,
) -> Result<Access, Refusal> {
    let raw = match requested {
        RequestedTenant::Absent => return Ok(None),
        RequestedTenant::Malformed => return Err(Refusal::Malformed),
        RequestedTenant::Named(name) => name,
    };
    let name = resolve(raw, who.name);
    if matches!(raw, "" | "global" | "__global__" | "global_tenant") {
        return config
            .global_tenant_access(who)
            .map(Some)
            // ALLOC: one refusal, fixed global name.
            .ok_or_else(|| Refusal::Forbidden(name.to_owned()));
    }
    // A lookup that failed is a refusal, never a grant.
    let writable = config
        .tenant_held(who, name)
        .ok()
        .flatten()
        // ALLOC: one refusal, bounded by the parsed tenant header.
        .ok_or_else(|| Refusal::Forbidden(name.to_owned()))?;
    if !view.enabled {
        return Err(Refusal::Unsupported);
    }
    if name == who.name && !view.private {
        // ALLOC: one refusal, bounded by the parsed tenant header.
        return Err(Refusal::Forbidden(name.to_owned()));
    }
    Ok(Some(writable))
}

/// Whether `action` changes something.
fn writes(action: &str) -> bool {
    !(action.starts_with("indices:data/read/")
        || action.starts_with("indices:monitor/")
        || action.starts_with("cluster:monitor/")
        || matches!(
            action,
            "indices:admin/get"
                | "indices:admin/exists"
                | "indices:admin/mappings/get"
                | "indices:admin/mappings/fields/get"
                | "indices:admin/shards/search_shards"
                | "indices:admin/validate/query"
                | "indices:admin/analyze"
        ))
}

/// Whether a tenant held read-only refuses a request under `rule`. Every index
/// write is refused, since an arbitrary alias can target saved objects. `read`
/// says whether the method only reads when the action is not known.
pub fn read_only_refuses(rule: Rule, read: bool) -> bool {
    match rule {
        Rule::Bulk => true,
        Rule::Body(action) | Rule::Index(action) if !writes(action) => false,
        Rule::Body(_) | Rule::Index(_) => true,
        Rule::AllAccess => !read,
        Rule::Open | Rule::Cluster(_) | Rule::Filtered(_) | Rule::Handler => false,
    }
}

#[cfg(feature = "coordinator")]
pub mod hook;
pub mod namespace;

#[cfg(test)]
mod tests;
