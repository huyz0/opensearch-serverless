//! The security management API's patterns, whose handlers check for an
//! administrator themselves, split out of `security_authz.rs` to keep it under
//! the size limit.

/// The management API's patterns, for every method: the handler decides.
pub const HANDLER: &[&str] = &[
    "/_plugins/_security/api/actiongroups",
    "/_plugins/_security/api/actiongroups/{name}",
    "/_plugins/_security/api/actiongroup",
    "/_plugins/_security/api/actiongroup/{name}",
    "/_plugins/_security/api/allowlist",
    "/_plugins/_security/api/audit",
    "/_plugins/_security/api/audit/config",
    "/_plugins/_security/api/apitokens",
    "/_plugins/_security/api/apitokens/{id}",
    "/_plugins/_security/api/generateonbehalfoftoken",
    "/_plugins/_security/api/cache",
    "/_plugins/_security/api/cache/user/{username}",
    "/_plugins/_security/api/permissionsinfo",
    "/_plugins/_security/api/securityconfig",
    "/_plugins/_security/api/securityconfig/config",
    "/_plugins/_security/api/ssl/certs",
    "/_plugins/_security/api/internalusers",
    "/_plugins/_security/api/internalusers/{name}",
    "/_plugins/_security/api/user",
    "/_plugins/_security/api/user/{name}",
    "/_plugins/_security/api/roles",
    "/_plugins/_security/api/roles/{name}",
    "/_plugins/_security/api/rolesmapping",
    "/_plugins/_security/api/rolesmapping/{name}",
    "/_plugins/_security/api/tenants",
    "/_plugins/_security/api/tenants/{name}",
    "/_plugins/_security/api/tenancy/config",
];
