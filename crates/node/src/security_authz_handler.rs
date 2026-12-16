//! The security management API's patterns, whose handlers check for an
//! administrator themselves, split out of `security_authz.rs` to keep it under
//! the size limit.

use oss_rest::Method;

use super::{GET, Rule};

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
    "/_plugins/_security/api/_upgrade_check",
    "/_plugins/_security/api/_upgrade_perform",
];

/// The certificate APIs, open to any authenticated user here: stock lets a non-administrator
/// whose role grants `restapi:admin/ssl/certs/info` read them (`.../reload` reload them) once
/// `plugins.security.restapi.admin.enabled` is set, so the handler decides, and it refuses
/// everyone else with the management API's own answers
/// ([ADR 0145](../../../docs/adr/0145-certificate-info-reload-and-upgrade-check.md)).
pub(super) const SSL: &[(&[Method], &str, Rule)] = &[
    (GET, "/_plugins/_security/api/certificates", Rule::Open),
    (
        GET,
        "/_plugins/_security/api/certificates/{nodeId}",
        Rule::Open,
    ),
    (GET, "/_plugins/_security/api/ssl/certs", Rule::Open),
    // The SAML exchange: its caller is not yet signed in, and the route checks the response
    // itself (docs/adr/0146). Registered only when the SAML domain is on.
    (
        &[Method::Post],
        "/_plugins/_security/api/authtoken",
        Rule::Open,
    ),
    (
        &[Method::Put],
        "/_plugins/_security/api/ssl/{certType}/reloadcerts",
        Rule::Open,
    ),
];
